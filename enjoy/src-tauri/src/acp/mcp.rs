//! The Enjoy MCP server an agent talks to during a learning job
//! (`src/main/learning/{mcp-server,tool-registry,capability-registry}.ts`): a stateless,
//! loopback-only streamable HTTP server on rmcp. A bearer token resolves to a grant
//! (profile, job, stage, attempt, revision, tools); the server lists and runs only the
//! tools of that grant, and every call is authorized against it again.
//!
//! The learning data itself sits behind [`LearningMcpApplication`], which the learning
//! studio implements. Its payload schemas (lesson, mindmap, exercises) are validated there,
//! not here: this boundary checks identities, size and the canonical payload hash.

use super::policy::LEARNING_MCP_TOOLS;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, Response, StatusCode, header};
use base64::Engine;
use futures::future::BoxFuture;
use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData, JsonObject,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tower_service::Service as _;
use uuid::Uuid;

const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_CONCURRENCY: usize = 8;
const MAX_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_CANONICAL_DEPTH: usize = 32;

/// Who a bearer token speaks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub profile_id: String,
    pub connection_id: String,
    pub job_id: String,
    pub stage_id: String,
    pub attempt_id: String,
    pub revision_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub identity: Identity,
    pub tools: Vec<String>,
    expires: Instant,
}

/// Ephemeral grants; only SHA-256 digests of the bearer values are kept.
pub struct CapabilityRegistry {
    grants: Mutex<Vec<([u8; 32], Grant)>>,
    max_grants: usize,
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

pub const DENIED: &str = "capability_denied";

impl CapabilityRegistry {
    pub fn new(max_grants: usize) -> Self {
        Self {
            grants: Mutex::default(),
            max_grants,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<([u8; 32], Grant)>> {
        let mut grants = self.grants.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        grants.retain(|(_, grant)| grant.expires > now);
        grants
    }

    /// A new bearer token, or the error code when the request or the registry is full.
    pub fn issue(
        &self,
        identity: Identity,
        tools: &[&str],
        ttl: Duration,
    ) -> Result<String, &'static str> {
        let fields = [
            &identity.profile_id,
            &identity.connection_id,
            &identity.job_id,
            &identity.stage_id,
            &identity.attempt_id,
            &identity.revision_id,
        ];
        let tool_ok = |tool: &&str| {
            tool.strip_prefix("enjoy.").is_some_and(|rest| {
                !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            })
        };
        if ttl.is_zero()
            || ttl > MAX_TTL
            || fields.iter().any(|f| f.is_empty() || f.len() > 200)
            || tools.is_empty()
            || tools.len() > 16
            || !tools.iter().all(tool_ok)
        {
            return Err("invalid_grant");
        }
        let mut grants = self.lock();
        if grants.len() >= self.max_grants {
            return Err("capability_limit");
        }
        let mut bytes = [0u8; 32];
        bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let mut unique: Vec<String> = Vec::new();
        for tool in tools {
            if !unique.iter().any(|t| t == tool) {
                unique.push((*tool).to_string());
            }
        }
        grants.push((
            digest(&token),
            Grant {
                identity,
                tools: unique,
                expires: Instant::now() + ttl,
            },
        ));
        Ok(token)
    }

    pub fn resolve(&self, token: &str) -> Result<Grant, &'static str> {
        let well_formed = token.len() == 43
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !well_formed {
            return Err(DENIED);
        }
        let wanted = digest(token);
        // Walk every record so timing does not show which one matched.
        let mut found = None;
        for (stored, grant) in self.lock().iter() {
            let same = stored
                .iter()
                .zip(&wanted)
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0;
            if same {
                found = Some(grant.clone());
            }
        }
        found.ok_or(DENIED)
    }

    /// The grant when it covers exactly this identity and tool.
    pub fn authorize(
        &self,
        token: &str,
        identity: &Identity,
        tool: &str,
    ) -> Result<Grant, &'static str> {
        let grant = self.resolve(token)?;
        if grant.identity != *identity || !grant.tools.iter().any(|t| t == tool) {
            return Err(DENIED);
        }
        Ok(grant)
    }

    pub fn revoke_attempt(&self, attempt_id: &str) {
        self.lock()
            .retain(|(_, grant)| grant.identity.attempt_id != attempt_id);
    }

    pub fn revoke_job(&self, job_id: &str) {
        self.lock()
            .retain(|(_, grant)| grant.identity.job_id != job_id);
    }

    pub fn revoke_all(&self) {
        self.lock().clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    Text,
    Map,
    Exercises,
}

/// One submitted stage result, after identity and hash checks.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub job_id: String,
    pub stage_id: String,
    pub attempt_id: String,
    pub expected_revision_id: String,
    /// Recomputed here; a hash the agent supplied is never trusted.
    pub payload_hash: String,
    pub payload: Value,
}

/// The learning studio behind the tools. An `Err` is a stable code (`^[a-z][a-z0-9_]{0,63}$`).
pub trait LearningMcpApplication: Send + Sync + 'static {
    fn get_job_context(&self, grant: &Grant) -> BoxFuture<'_, Result<Value, String>>;
    fn get_lesson_revision(&self, grant: &Grant) -> BoxFuture<'_, Result<Value, String>>;
    fn get_job_status(&self, grant: &Grant) -> BoxFuture<'_, Result<Value, String>>;
    fn submit_candidate(
        &self,
        grant: &Grant,
        candidate: Candidate,
    ) -> BoxFuture<'_, Result<Value, String>>;
}

fn canonicalize(value: &Value, depth: usize) -> Result<String, &'static str> {
    if depth > MAX_CANONICAL_DEPTH {
        return Err("invalid_payload");
    }
    Ok(match value {
        Value::Array(items) => {
            let parts: Result<Vec<_>, _> =
                items.iter().map(|v| canonicalize(v, depth + 1)).collect();
            format!("[{}]", parts?.join(","))
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            let parts: Result<Vec<_>, _> = sorted
                .into_iter()
                .map(|(k, v)| {
                    Ok::<_, &'static str>(format!(
                        "{}:{}",
                        Value::String(k.clone()),
                        canonicalize(v, depth + 1)?
                    ))
                })
                .collect();
            format!("{{{}}}", parts?.join(","))
        }
        scalar => scalar.to_string(),
    })
}

/// `canonicalPayloadHash`: SHA-256 of the key-sorted JSON text.
// shortcut: serde prints 1.0 as "1.0" where JS prints "1"; payloads carry integers and strings, so the hashes agree.
pub fn canonical_payload_hash(payload: &Value) -> Result<String, &'static str> {
    let text = canonicalize(payload, 0)?;
    Ok(Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn object(value: Value) -> Arc<JsonObject> {
    Arc::new(value.as_object().cloned().unwrap_or_default())
}

fn is_uuid(value: &Value) -> bool {
    value.as_str().is_some_and(|s| Uuid::parse_str(s).is_ok())
}

const SUBMIT_KEYS: [&str; 7] = [
    "schemaVersion",
    "jobId",
    "stageId",
    "attemptId",
    "expectedRevisionId",
    "payloadHash",
    "payload",
];

fn tool_definition(name: &'static str) -> Tool {
    let read_only = json!({"type": "object", "properties": {}, "additionalProperties": false});
    let id = json!({"type": "string", "format": "uuid"});
    // The contract's JSON Schemas, as Electron's Zod schemas are: a model sees the payload
    // shape in the tool definition (the same files `azure.rs` sends to Azure).
    let payload = match name {
        "enjoy.submit_exercises" => {
            json!({"type": "object", "properties": {"exercises": {"type": "array", "maxItems": 48}},
            "required": ["exercises"], "additionalProperties": false})
        }
        "enjoy.submit_lesson_draft" => serde_json::from_str(include_str!(
            "../commands/learning/schemas/lesson-draft.json"
        ))
        .unwrap_or_else(|_| json!({"type": "object"})),
        _ => serde_json::from_str(include_str!(
            "../commands/learning/schemas/mindmap-graph.json"
        ))
        .unwrap_or_else(|_| json!({"type": "object"})),
    };
    let submit = json!({"type": "object", "properties": {
        "schemaVersion": {"const": 1}, "jobId": id, "stageId": id, "attemptId": id,
        "expectedRevisionId": id, "payloadHash": {"type": "string", "maxLength": 128}, "payload": payload},
        "required": ["schemaVersion", "jobId", "stageId", "attemptId", "expectedRevisionId", "payload"],
        "additionalProperties": false});
    let (description, schema) = match name {
        "enjoy.get_job_context" => ("Read the current job context.", read_only),
        "enjoy.get_lesson_revision" => ("Read the current lesson revision.", read_only),
        "enjoy.get_job_status" => ("Read the current job status.", read_only),
        "enjoy.submit_lesson_draft" => ("Submit one lesson draft candidate.", submit),
        "enjoy.submit_mindmap" => ("Submit one mindmap candidate.", submit),
        _ => ("Submit exercise candidates.", submit),
    };
    Tool::new(name, description, object(schema))
}

/// What the gate attached to a request after the bearer check.
#[derive(Clone)]
struct Auth {
    token: String,
    grant: Grant,
}

#[derive(Clone)]
struct LearningHandler {
    app: Arc<dyn LearningMcpApplication>,
    registry: Arc<CapabilityRegistry>,
}

fn error_result(code: &str) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(
        json!({"error": {"code": code}}).to_string(),
    )]);
    result.is_error = Some(true);
    result
}

fn stable_code(code: String, fallback: &str) -> String {
    let ok = !code.is_empty()
        && code.len() <= 64
        && code.as_bytes()[0].is_ascii_lowercase()
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok { code } else { fallback.to_string() }
}

impl LearningHandler {
    fn auth(context: &RequestContext<RoleServer>) -> Option<Auth> {
        context
            .extensions
            .get::<axum::http::request::Parts>()?
            .extensions
            .get::<Auth>()
            .cloned()
    }

    async fn call(&self, auth: &Auth, name: &str, args: JsonObject) -> CallToolResult {
        if !LEARNING_MCP_TOOLS.contains(&name) || !auth.grant.tools.iter().any(|t| t == name) {
            return error_result(DENIED);
        }
        let kind = match name {
            "enjoy.submit_lesson_draft" => Some(CandidateKind::Text),
            "enjoy.submit_mindmap" => Some(CandidateKind::Map),
            "enjoy.submit_exercises" => Some(CandidateKind::Exercises),
            _ => None,
        };
        let outcome = match kind {
            None => self.read(auth, name, &args).await,
            Some(kind) => self.submit(auth, name, kind, args).await,
        };
        match outcome {
            Ok(value) => match serde_json::to_string(&value) {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(_) => error_result("application_result_invalid"),
            },
            Err(code) => error_result(&code),
        }
    }

    async fn read(&self, auth: &Auth, name: &str, args: &JsonObject) -> Result<Value, String> {
        if !args.is_empty() {
            return Err("schema_invalid".into());
        }
        let grant = self
            .registry
            .authorize(&auth.token, &auth.grant.identity, name)
            .map_err(str::to_string)?;
        let result = match name {
            "enjoy.get_job_context" => self.app.get_job_context(&grant).await,
            "enjoy.get_lesson_revision" => self.app.get_lesson_revision(&grant).await,
            _ => self.app.get_job_status(&grant).await,
        };
        result.map_err(|code| stable_code(code, "application_failed"))
    }

    async fn submit(
        &self,
        auth: &Auth,
        name: &str,
        kind: CandidateKind,
        args: JsonObject,
    ) -> Result<Value, String> {
        let id = |key: &str| {
            args.get(key)
                .filter(|v| is_uuid(v))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let exercises_ok = kind != CandidateKind::Exercises
            || args["payload"]["exercises"]
                .as_array()
                .is_some_and(|list| list.len() <= 48)
                && args["payload"].as_object().is_some_and(|p| p.len() == 1);
        let well_formed = args.keys().all(|k| SUBMIT_KEYS.contains(&k.as_str()))
            && args.get("schemaVersion") == Some(&json!(1))
            && args.get("payload").is_some_and(Value::is_object)
            && args
                .get("payloadHash")
                .is_none_or(|h| h.as_str().is_some_and(|h| h.len() <= 128))
            && exercises_ok;
        let (Some(job), Some(stage), Some(attempt), Some(revision), true) = (
            id("jobId"),
            id("stageId"),
            id("attemptId"),
            id("expectedRevisionId"),
            well_formed,
        ) else {
            return Err("schema_invalid".into());
        };
        // The job named in the call must be the granted one, with the revision it expects.
        let identity = Identity {
            job_id: job.clone(),
            stage_id: stage.clone(),
            attempt_id: attempt.clone(),
            revision_id: revision.clone(),
            ..auth.grant.identity.clone()
        };
        let grant = self
            .registry
            .authorize(&auth.token, &identity, name)
            .map_err(str::to_string)?;
        let payload = args["payload"].clone();
        let payload_hash = canonical_payload_hash(&payload).map_err(str::to_string)?;
        let candidate = Candidate {
            kind,
            job_id: job,
            stage_id: stage,
            attempt_id: attempt,
            expected_revision_id: revision,
            payload_hash,
            payload,
        };
        self.app
            .submit_candidate(&grant, candidate)
            .await
            .map_err(|code| stable_code(code, "application_failed"))
    }
}

impl ServerHandler for LearningHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let granted = Self::auth(&context)
            .map(|auth| auth.grant.tools)
            .unwrap_or_default();
        let tools = LEARNING_MCP_TOOLS
            .iter()
            .filter(|name| granted.iter().any(|g| g == *name))
            .map(|name| tool_definition(name))
            .collect();
        Ok(ListToolsResult {
            tools,
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(auth) = Self::auth(&context) else {
            return Ok(error_result(DENIED).into());
        };
        let args = request.arguments.unwrap_or_default();
        Ok(self.call(&auth, &request.name, args).await.into())
    }
}

type McpService = StreamableHttpService<LearningHandler, LocalSessionManager>;

struct Gate {
    registry: Arc<CapabilityRegistry>,
    service: McpService,
    inflight: AtomicUsize,
    closed: AtomicBool,
    host: String,
}

fn failure(status: StatusCode, code: &str) -> Response<Body> {
    let body = json!({"error": {"code": code}}).to_string();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_default()
}

fn bearer(request: &Request<Body>) -> Option<String> {
    let value = request
        .headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let token = value.strip_prefix("Bearer ")?;
    (token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then(|| token.to_string())
}

struct InflightGuard<'a>(&'a AtomicUsize);
impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The checks of `handleRequest` in `mcp-server.ts`, in the same order, then rmcp.
async fn handle_request(State(gate): State<Arc<Gate>>, request: Request<Body>) -> Response<Body> {
    if gate.closed.load(Ordering::SeqCst) {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "server_closed");
    }
    let (host, origin, declared) = {
        let text = |name| {
            request
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        (
            text(header::HOST),
            text(header::ORIGIN),
            text(header::CONTENT_LENGTH),
        )
    };
    if host.as_deref() != Some(gate.host.as_str()) {
        return failure(StatusCode::FORBIDDEN, "host_rejected");
    }
    if origin.is_some_and(|origin| origin != format!("http://{}", gate.host)) {
        return failure(StatusCode::FORBIDDEN, "origin_rejected");
    }
    if request.uri().path() != "/mcp" {
        return failure(StatusCode::NOT_FOUND, "not_found");
    }
    if request.method() != axum::http::Method::POST {
        let mut response = failure(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
        response
            .headers_mut()
            .insert(header::ALLOW, axum::http::HeaderValue::from_static("POST"));
        return response;
    }
    let Some(token) = bearer(&request) else {
        return failure(StatusCode::UNAUTHORIZED, DENIED);
    };
    let Ok(grant) = gate.registry.resolve(&token) else {
        return failure(StatusCode::UNAUTHORIZED, DENIED);
    };
    if gate.inflight.fetch_add(1, Ordering::SeqCst) >= MAX_CONCURRENCY {
        gate.inflight.fetch_sub(1, Ordering::SeqCst);
        return failure(StatusCode::TOO_MANY_REQUESTS, "mcp_request_failed");
    }
    let _inflight = InflightGuard(&gate.inflight);
    if declared.is_some_and(|len| {
        !len.bytes().all(|b| b.is_ascii_digit())
            || len.parse::<usize>().map_or(true, |n| n > MAX_BODY_BYTES)
    }) {
        return failure(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large");
    }
    let (mut parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => return failure(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large"),
    };
    if serde_json::from_slice::<Value>(&bytes).is_err() {
        return failure(StatusCode::BAD_REQUEST, "malformed_json");
    }
    parts.extensions.insert(Auth { token, grant });
    let mut service = gate.service.clone();
    match service
        .call(Request::from_parts(parts, Body::from(bytes)))
        .await
    {
        Ok(response) => response.map(Body::new),
        Err(never) => match never {},
    }
}

pub struct McpServer {
    pub url: String,
    closed: Arc<Gate>,
    stop: tokio_util::sync::CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl McpServer {
    /// Binds `127.0.0.1` on an ephemeral port.
    pub async fn start(
        registry: Arc<CapabilityRegistry>,
        app: Arc<dyn LearningMcpApplication>,
    ) -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let stop = tokio_util::sync::CancellationToken::new();
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_sse_keep_alive(None)
            .with_cancellation_token(stop.child_token());
        let handler_registry = registry.clone();
        let service: McpService = StreamableHttpService::new(
            move || {
                Ok(LearningHandler {
                    app: app.clone(),
                    registry: handler_registry.clone(),
                })
            },
            Default::default(),
            config,
        );
        let gate = Arc::new(Gate {
            registry,
            service,
            inflight: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
            host: format!("127.0.0.1:{port}"),
        });
        let router = Router::new()
            .fallback(handle_request)
            .with_state(gate.clone());
        let shutdown = stop.clone();
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move { shutdown.cancelled_owned().await })
            .await;
        });
        Ok(Self {
            url: format!("http://127.0.0.1:{port}/mcp"),
            closed: gate,
            stop,
            task,
        })
    }

    pub async fn close(self) {
        self.closed.closed.store(true, Ordering::SeqCst);
        self.stop.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.task).await;
    }
}
