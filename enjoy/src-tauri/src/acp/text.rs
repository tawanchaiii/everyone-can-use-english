//! Bounded text requests to an installed ACP agent (`src/main/agents/acp-text-service.ts`):
//! strict validation, at most four at a time, one private workspace per request, cancel
//! by request id, and a status that lists each agent with its models.
//!
//! This is the plain Rust API other code (the learning studio's native generation) builds
//! on: [`TextService::invoke`], [`TextService::status`], [`TextService::cancel`].

use super::agents::{self, AGENTS};
use super::client::{Event, EventFn, SessionInput, SessionResult, run_session};
use super::error::AcpError;
use super::process::Launch;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_CONCURRENT: usize = 4;
const MAX_CONTENT: usize = 120_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const STATUS_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

/// `AcpTextRequest` of `src/types/acp-api.ts`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TextRequest {
    pub request_id: String,
    pub provider: String,
    pub model: Option<String>,
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextResult {
    pub text: String,
    pub model: Option<String>,
}

/// `AcpConnectionStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatus {
    pub provider: String,
    pub available: bool,
    pub reason: Option<String>,
    pub models: Vec<Value>,
    pub current_model: Option<String>,
}

/// Starts one session; replaced in tests.
pub type Runner =
    Arc<dyn Fn(SessionInput) -> BoxFuture<'static, Result<SessionResult, AcpError>> + Send + Sync>;
/// Finds the launch for an agent id, or the reason it cannot run.
pub type Resolver = Arc<dyn Fn(&str) -> Result<Launch, String> + Send + Sync>;
/// Receives `acp-update` payloads.
pub type UpdateFn = Arc<dyn Fn(Value) + Send + Sync>;

struct Task {
    cancel: CancellationToken,
    done: CancellationToken,
}

pub struct TextService {
    tasks: Mutex<HashMap<String, Task>>,
    shutdown: Mutex<CancellationToken>,
    runner: Runner,
    resolver: Resolver,
    proxy: Arc<Mutex<Vec<(String, String)>>>,
}

fn workspace() -> Result<PathBuf, AcpError> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = std::env::temp_dir().join(format!("enjoy-acp-text-{}", Uuid::new_v4()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|_| AcpError::new("native_process_failed"))?;
    Ok(dir)
}

fn validate(request: &TextRequest, known: &[&str]) -> Result<(), AcpError> {
    let invalid = || AcpError::new("acp_request_invalid");
    let size: usize = request
        .messages
        .iter()
        .map(|m| m.content.chars().count())
        .sum();
    let model_ok = request
        .model
        .as_deref()
        .is_none_or(|model| (1..=200).contains(&model.trim().chars().count()));
    let ok = Uuid::parse_str(&request.request_id).is_ok()
        && known.contains(&request.provider.as_str())
        && model_ok
        && (1..=100).contains(&request.messages.len())
        && request
            .messages
            .iter()
            .all(|m| (1..=MAX_CONTENT).contains(&m.content.chars().count()))
        && size <= MAX_CONTENT;
    if ok { Ok(()) } else { Err(invalid()) }
}

impl TextService {
    /// Uses the agents installed on this machine.
    pub fn new() -> Self {
        let dirs = agents::search_path();
        let proxy: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let current = proxy.clone();
        let mut service = Self::with(
            Arc::new(|input| Box::pin(run_session(input))),
            Arc::new(move |id| {
                let spec = agents::spec(id).ok_or_else(|| "native_unavailable".to_string())?;
                let proxy = current.lock().unwrap_or_else(|p| p.into_inner()).clone();
                agents::resolve(spec, &dirs, &proxy).map_err(str::to_string)
            }),
        );
        service.proxy = proxy;
        service
    }

    pub fn with(runner: Runner, resolver: Resolver) -> Self {
        Self {
            tasks: Mutex::default(),
            shutdown: Mutex::new(CancellationToken::new()),
            runner,
            resolver,
            proxy: Arc::default(),
        }
    }

    /// How this service finds an agent, for other ACP users (the learning studio's
    /// generation); it sees later [`TextService::set_proxy`] calls.
    pub fn resolver(&self) -> Resolver {
        self.resolver.clone()
    }

    /// The proxy environment children get, from the saved `proxy` setting (see
    /// [`agents::proxy_environment`]). Takes effect for the next launch.
    pub fn set_proxy(&self, env: Vec<(String, String)>) {
        *self.proxy.lock().unwrap_or_else(|p| p.into_inner()) = env;
    }

    fn lock_tasks(&self) -> std::sync::MutexGuard<'_, HashMap<String, Task>> {
        self.tasks.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Every known agent with its models, found by a prompt-free handshake. A failure
    /// shows as an unavailable agent with a stable reason, never the raw error.
    pub async fn status(&self) -> Vec<AgentStatus> {
        let cancel = self
            .shutdown
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .child_token();
        let probes = AGENTS.iter().map(|agent| async {
            let unavailable = |reason: String| AgentStatus {
                provider: agent.id.to_string(),
                available: false,
                reason: Some(reason),
                models: vec![],
                current_model: None,
            };
            let launch = match (self.resolver)(agent.id) {
                Ok(launch) => launch,
                Err(reason) => return unavailable(reason),
            };
            let Ok(dir) = workspace() else {
                return unavailable("native_probe_failed".into());
            };
            let result = (self.runner)(SessionInput {
                launch,
                workspace: dir.clone(),
                model: None,
                system_prompt: None,
                mcp: None,
                prompt: None,
                timeout: STATUS_TIMEOUT,
                cancel: cancel.clone(),
                on_event: None,
            })
            .await;
            let _ = std::fs::remove_dir_all(dir);
            match result {
                Ok(session) => AgentStatus {
                    provider: agent.id.to_string(),
                    available: true,
                    reason: None,
                    models: session
                        .models
                        .iter()
                        .map(|m| json!({"id": m.id, "name": m.name}))
                        .collect(),
                    current_model: session.model,
                },
                Err(error) => unavailable(error.safe_code().to_string()),
            }
        });
        futures::future::join_all(probes).await
    }

    pub async fn invoke(
        &self,
        request: TextRequest,
        on_update: UpdateFn,
    ) -> Result<TextResult, AcpError> {
        validate(&request, &agents::agent_ids())?;
        let cancel = CancellationToken::new();
        let done = CancellationToken::new();
        {
            let mut tasks = self.lock_tasks();
            if tasks.contains_key(&request.request_id) {
                return Err(AcpError::new("acp_request_busy"));
            }
            if tasks.len() >= MAX_CONCURRENT {
                return Err(AcpError::new("acp_concurrency_limit"));
            }
            tasks.insert(
                request.request_id.clone(),
                Task {
                    cancel: cancel.clone(),
                    done: done.clone(),
                },
            );
        }
        let result = self.run(&request, &cancel, on_update.clone()).await;
        self.lock_tasks().remove(&request.request_id);
        done.cancel();
        result
    }

    async fn run(
        &self,
        request: &TextRequest,
        cancel: &CancellationToken,
        on_update: UpdateFn,
    ) -> Result<TextResult, AcpError> {
        let launch = (self.resolver)(&request.provider).map_err(AcpError::new)?;
        let dir = workspace()?;
        let system: Vec<&str> = request
            .messages
            .iter()
            .filter(|m| m.role == Role::System)
            .map(|m| m.content.as_str())
            .collect();
        let conversation: Vec<Value> = request
            .messages
            .iter()
            .filter(|m| m.role != Role::System)
            .map(|m| json!({"role": if m.role == Role::User { "user" } else { "assistant" }, "content": m.content}))
            .collect();
        let mut prompt = vec![
            "You are the text assistant inside Enjoy, a personal English learning app.".to_string(),
            "Answer using the supplied conversation only. Do not use files, terminals, external tools, or MCP servers.".to_string(),
        ];
        // ACP has no system role; agents that ignore the session `_meta` still see it here.
        if !system.is_empty() {
            prompt.push(format!("System instructions:\n{}", system.join("\n\n")));
        }
        prompt.push("The following JSON is the local user and assistant conversation in chronological order.".into());
        prompt.push(Value::Array(conversation).to_string());

        let id = request.request_id.clone();
        let stopped = cancel.clone();
        let on_event: EventFn = Arc::new(move |event| {
            // Nothing reaches the renderer after a cancel.
            if stopped.is_cancelled() {
                return;
            }
            let update = match event {
                Event::Started => json!({"requestId": id, "type": "started"}),
                Event::Text(text) => json!({"requestId": id, "type": "text", "text": text}),
                Event::Tool(_) | Event::Completed => return,
            };
            on_update(update);
        });
        let result = (self.runner)(SessionInput {
            launch,
            workspace: dir.clone(),
            model: request.model.as_deref().map(|m| m.trim().to_string()),
            system_prompt: Some(system.join("\n\n")),
            mcp: None,
            prompt: Some(prompt.join("\n")),
            timeout: REQUEST_TIMEOUT,
            cancel: cancel.clone(),
            on_event: Some(on_event),
        })
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        let session = result?;
        if cancel.is_cancelled() {
            return Err(AcpError::cancelled());
        }
        if session.text.trim().is_empty() {
            return Err(AcpError::new("acp_empty_response"));
        }
        Ok(TextResult {
            text: session.text,
            model: session.model,
        })
    }

    /// Stops one request and waits until it is gone. An unknown id is not an error.
    pub async fn cancel(&self, request_id: &str) {
        let waiting = self
            .lock_tasks()
            .get(request_id)
            .map(|task| (task.cancel.clone(), task.done.clone()));
        if let Some((cancel, done)) = waiting {
            cancel.cancel();
            done.cancelled().await;
        }
    }

    /// Cancels every request and status probe, as a profile change or a reload does.
    pub async fn close(&self) {
        let fresh = CancellationToken::new();
        std::mem::replace(
            &mut *self.shutdown.lock().unwrap_or_else(|p| p.into_inner()),
            fresh,
        )
        .cancel();
        let ids: Vec<String> = self.lock_tasks().keys().cloned().collect();
        for id in ids {
            self.cancel(&id).await;
        }
    }
}

impl Default for TextService {
    fn default() -> Self {
        Self::new()
    }
}
