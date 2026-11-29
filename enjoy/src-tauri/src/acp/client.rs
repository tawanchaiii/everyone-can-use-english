//! One isolated ACP session over an agent child process (`runAcpSession` of
//! `src/main/agents/acp-client.ts`): initialize, session/new, optional model switch,
//! one prompt, text accumulation, cancel with a 1 s grace before the group kill, a
//! violation kill, and a bounded session close.

use super::agents::opencode_config_env;
use super::error::AcpError;
use super::policy::{permission_option, tool_identity};
use super::process::{AgentProcess, Launch};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, CloseSessionRequest, ContentBlock, HttpHeader,
    InitializeRequest, McpServer, McpServerHttp, NewSessionRequest, PermissionOptionId,
    PromptRequest, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionNotification, SetSessionConfigOptionRequest, StopReason,
    TextContent,
};
use agent_client_protocol::{Agent, ByteStreams, Client};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
const CANCEL_GRACE: Duration = Duration::from_secs(1);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

const SAFETY_SYSTEM_PROMPT: &str = "Answer only the supplied request. Do not access files, terminals, browsers, accounts, or services. Use only the Enjoy MCP tools supplied for this session when present.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
}

/// What a caller can watch: the `started` / `text` / `completed` of `acp-update`, plus
/// the allowed Enjoy tool calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Started,
    Text(String),
    Tool(Option<String>),
    Completed,
}

pub type EventFn = Arc<dyn Fn(Event) + Send + Sync>;

/// The Enjoy MCP server handed to the agent: URL plus a bearer token.
#[derive(Clone)]
pub struct McpEndpoint {
    pub url: String,
    pub token: String,
}

pub struct SessionInput {
    pub launch: Launch,
    pub workspace: PathBuf,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
    pub mcp: Option<McpEndpoint>,
    /// `None` stops after session setup (status discovery).
    pub prompt: Option<String>,
    pub timeout: Duration,
    pub cancel: CancellationToken,
    pub on_event: Option<EventFn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionResult {
    pub text: String,
    pub model: Option<String>,
    pub models: Vec<ModelOption>,
}

#[derive(Default)]
struct Mutable {
    session_id: Option<String>,
    text: String,
    allowed_calls: HashSet<String>,
    violation: Option<&'static str>,
}

struct Shared {
    state: Mutex<Mutable>,
    violated: CancellationToken,
    server_name: String,
    has_mcp: bool,
    on_event: Option<EventFn>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Mutable> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn emit(&self, event: Event) {
        if let Some(callback) = &self.on_event {
            // UI callbacks do not take part in protocol or process ownership.
            let callback = callback.clone();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(event)));
        }
    }

    fn violate(&self, code: &'static str) {
        let mut state = self.lock();
        if state.violation.is_none() {
            state.violation = Some(code);
            self.violated.cancel();
        }
    }

    fn on_update(&self, notification: &SessionNotification) {
        let Ok(value) = serde_json::to_value(notification) else {
            return;
        };
        let mut state = self.lock();
        if state.violation.is_some()
            || state.session_id.as_deref() != value.get("sessionId").and_then(Value::as_str)
        {
            return;
        }
        let update = &value["update"];
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                if update.pointer("/content/type").and_then(Value::as_str) != Some("text") {
                    return;
                }
                let chunk = update
                    .pointer("/content/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if state.text.len() + chunk.len() > MAX_TEXT_BYTES {
                    drop(state);
                    self.violate("native_output_limit");
                    return;
                }
                state.text.push_str(chunk);
                drop(state);
                self.emit(Event::Text(chunk.to_string()));
            }
            Some(kind @ ("tool_call" | "tool_call_update")) => {
                let id = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let identity = tool_identity(&self.server_name, update);
                let allowed = self.has_mcp
                    && if kind == "tool_call" {
                        identity.is_allowed(&self.server_name)
                    } else {
                        state.allowed_calls.contains(&id)
                    };
                if !allowed {
                    drop(state);
                    self.violate("native_foreign_tools");
                    return;
                }
                if kind == "tool_call" {
                    state.allowed_calls.insert(id);
                }
                drop(state);
                self.emit(Event::Tool(identity.tool()));
            }
            _ => {}
        }
    }

    fn on_permission(&self, request: &RequestPermissionRequest) -> RequestPermissionResponse {
        let outcome = serde_json::to_value(request)
            .ok()
            .and_then(|value| {
                let allowed = self.lock().allowed_calls.clone();
                permission_option(&value, &self.server_name, self.has_mcp, &allowed)
            })
            .map_or(RequestPermissionOutcome::Cancelled, |id| {
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                    PermissionOptionId::new(id),
                ))
            });
        RequestPermissionResponse::new(outcome)
    }
}

/// Model choices of a `session/new` or `session/set_config_option` answer: the `model`
/// select option, else the `models` block some agents (OpenCode) send instead.
pub fn parse_models(response: &Value) -> (Vec<ModelOption>, Option<String>) {
    let mut models: Vec<ModelOption> = Vec::new();
    let mut push = |id: Option<&Value>, name: Option<&Value>| {
        if let Some(id) = id.and_then(Value::as_str) {
            if !models.iter().any(|m| m.id == id) {
                let name = name.and_then(Value::as_str).unwrap_or(id);
                models.push(ModelOption {
                    id: id.to_string(),
                    name: name.to_string(),
                });
            }
        }
    };
    let select = response
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find(|option| {
                option["id"] == "model"
                    && option.get("type").and_then(Value::as_str) == Some("select")
            })
        });
    if let Some(select) = select {
        for candidate in select["options"].as_array().into_iter().flatten() {
            if candidate.get("value").is_some() {
                push(candidate.get("value"), candidate.get("name"));
            } else {
                for nested in candidate["options"].as_array().into_iter().flatten() {
                    push(nested.get("value"), nested.get("name"));
                }
            }
        }
        return (models, text(select.get("currentValue")));
    }
    let block = &response["models"];
    for model in block["availableModels"].as_array().into_iter().flatten() {
        push(model.get("modelId"), model.get("name"));
    }
    (models, text(block.get("currentModelId")))
}

fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

fn system_prompt(input: &SessionInput) -> String {
    match input.system_prompt.as_deref().map(str::trim) {
        Some(supplied) if !supplied.is_empty() => format!("{SAFETY_SYSTEM_PROMPT}\n\n{supplied}"),
        _ => SAFETY_SYSTEM_PROMPT.to_string(),
    }
}

/// Waits for `operation`, but gives up on cancellation or a policy violation.
async fn guarded<T>(
    operation: impl Future<Output = Result<T, agent_client_protocol::Error>>,
    shared: &Shared,
    cancel: &CancellationToken,
) -> Result<T, AcpError> {
    tokio::select! {
        result = operation => result.map_err(|_| AcpError::new("native_process_failed")),
        () = cancel.cancelled() => Err(AcpError::cancelled()),
        () = shared.violated.cancelled() => Err(violation_error(shared)),
    }
}

fn violation_error(shared: &Shared) -> AcpError {
    AcpError::new(shared.lock().violation.unwrap_or("native_foreign_tools"))
}

/// Runs one isolated ACP session. The agent's process group is dead when this returns.
pub async fn run_session(input: SessionInput) -> Result<SessionResult, AcpError> {
    if input.cancel.is_cancelled() {
        return Err(AcpError::cancelled());
    }
    let server_name = format!("enjoy_learning_{}", Uuid::new_v4().simple());
    let mut launch = input.launch.clone();
    if let (true, Some(mcp)) = (launch.mcp_via_config, &input.mcp) {
        launch
            .env
            .push(opencode_config_env(&server_name, &mcp.url, &mcp.token));
    }
    let mut process = AgentProcess::spawn(&launch, &input.workspace)?;
    let (Some(stdin), Some(stdout)) = (process.stdin.take(), process.stdout.take()) else {
        return Err(AcpError::new("native_process_failed"));
    };
    let output_limit = process.output_limit.clone();
    let shared = Arc::new(Shared {
        state: Mutex::default(),
        violated: CancellationToken::new(),
        server_name,
        has_mcp: input.mcp.is_some(),
        on_event: input.on_event.clone(),
    });
    let transport = ByteStreams::new(stdin.compat_write(), stdout.compat());
    let outcome =
        tokio::time::timeout(input.timeout, drive(&input, shared.clone(), transport)).await;
    process.kill().await;
    match outcome {
        Err(_) => Err(AcpError::new("native_timeout")),
        Ok(result) => match result {
            Err(_) if output_limit.load(Ordering::Relaxed) => {
                Err(AcpError::new("native_output_limit"))
            }
            other => other,
        },
    }
}

async fn drive(
    input: &SessionInput,
    shared: Arc<Shared>,
    transport: ByteStreams<
        tokio_util::compat::Compat<tokio::process::ChildStdin>,
        tokio_util::compat::Compat<super::process::CappedReader<tokio::process::ChildStdout>>,
    >,
) -> Result<SessionResult, AcpError> {
    let notify_state = shared.clone();
    let permission_state = shared.clone();
    let main_state = shared.clone();
    let connected = Client
        .v1()
        .name("enjoy")
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                notify_state.on_update(&notification);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                responder.respond(permission_state.on_permission(&request))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(transport, async |cx: ConnectionTo<Agent>| {
            Ok(session(input, &main_state, &cx).await)
        })
        .await;
    match connected {
        Ok(result) => result,
        Err(_) => Err(violation_or_failure(&shared, input)),
    }
}

fn violation_or_failure(shared: &Shared, input: &SessionInput) -> AcpError {
    if let Some(code) = shared.lock().violation {
        AcpError::new(code)
    } else if input.cancel.is_cancelled() {
        AcpError::cancelled()
    } else {
        AcpError::new("native_process_failed")
    }
}

async fn session(
    input: &SessionInput,
    shared: &Arc<Shared>,
    cx: &ConnectionTo<Agent>,
) -> Result<SessionResult, AcpError> {
    let cancel = &input.cancel;
    let initialized = guarded(
        cx.send_request(
            InitializeRequest::new(ProtocolVersion::V1)
                .client_capabilities(ClientCapabilities::new())
                .client_info(agent_client_protocol::v1::schema::Implementation::new(
                    "enjoy", "1",
                )),
        )
        .block_task(),
        shared,
        cancel,
    )
    .await?;
    let initialized = serde_json::to_value(initialized).unwrap_or(Value::Null);
    let over_acp = input.mcp.is_some() && !input.launch.mcp_via_config;
    if over_acp
        && initialized.pointer("/agentCapabilities/mcpCapabilities/http") != Some(&json!(true))
    {
        return Err(AcpError::new("native_mcp_unavailable"));
    }

    let mut request = NewSessionRequest::new(&input.workspace);
    if let (true, Some(mcp)) = (over_acp, &input.mcp) {
        request = request.mcp_servers(vec![McpServer::Http(
            McpServerHttp::new(shared.server_name.clone(), mcp.url.clone()).headers(vec![
                HttpHeader::new("Authorization", format!("Bearer {}", mcp.token)),
            ]),
        )]);
    }
    let meta = json!({ "disableBuiltInTools": true, "systemPrompt": system_prompt(input) });
    if let Value::Object(meta) = meta {
        request = request.meta(meta);
    }
    let created = guarded(cx.send_request(request).block_task(), shared, cancel).await?;
    let created = serde_json::to_value(created).unwrap_or(Value::Null);
    let session_id =
        text(created.get("sessionId")).ok_or_else(|| AcpError::new("native_protocol_error"))?;
    shared.lock().session_id = Some(session_id.clone());
    let (mut models, mut current) = parse_models(&created);

    if let Some(wanted) = &input.model {
        if !models.iter().any(|model| &model.id == wanted) {
            return Err(AcpError::new("native_model_unavailable"));
        }
        let changed = guarded(
            cx.send_request(SetSessionConfigOptionRequest::new(
                session_id.clone(),
                "model",
                wanted.as_str(),
            ))
            .block_task(),
            shared,
            cancel,
        )
        .await?;
        let changed = serde_json::to_value(changed).unwrap_or(Value::Null);
        (models, current) = parse_models(&changed);
        if current.as_ref() != Some(wanted) {
            return Err(AcpError::new("native_model_unavailable"));
        }
    }

    let Some(prompt) = &input.prompt else {
        close_bounded(cx, &session_id).await;
        return Ok(SessionResult {
            text: String::new(),
            model: current,
            models,
        });
    };

    shared.emit(Event::Started);
    let prompting = cx
        .send_request(PromptRequest::new(
            session_id.clone(),
            vec![ContentBlock::Text(TextContent::new(prompt.clone()))],
        ))
        .block_task();
    tokio::pin!(prompting);
    let response = tokio::select! {
        result = &mut prompting => result.map_err(|_| AcpError::new("native_process_failed")),
        () = cancel.cancelled() => Err(stop_agent(cx, &session_id, &mut prompting, AcpError::cancelled()).await),
        () = shared.violated.cancelled() => Err(stop_agent(cx, &session_id, &mut prompting, violation_error(shared)).await),
    }?;
    if shared.lock().violation.is_some() {
        return Err(violation_error(shared));
    }
    if cancel.is_cancelled() || response.stop_reason == StopReason::Cancelled {
        return Err(AcpError::cancelled());
    }
    if response.stop_reason != StopReason::EndTurn {
        return Err(AcpError::new("native_turn_failed"));
    }
    shared.emit(Event::Completed);
    close_bounded(cx, &session_id).await;
    let text = std::mem::take(&mut shared.lock().text);
    Ok(SessionResult {
        text,
        model: current,
        models,
    })
}

/// Ask the agent to stop, give it one second, then the caller's group kill ends it.
async fn stop_agent<F: Future + Unpin>(
    cx: &ConnectionTo<Agent>,
    session_id: &str,
    prompting: &mut F,
    error: AcpError,
) -> AcpError {
    let _ = cx.send_notification(CancelNotification::new(session_id.to_string()));
    let _ = tokio::time::timeout(CANCEL_GRACE, prompting).await;
    error
}

/// An agent that never answers `session/close` costs two seconds, not the request.
async fn close_bounded(cx: &ConnectionTo<Agent>, session_id: &str) {
    let _ = tokio::time::timeout(
        CLOSE_TIMEOUT,
        cx.send_request(CloseSessionRequest::new(session_id.to_string()))
            .block_task(),
    )
    .await;
}
