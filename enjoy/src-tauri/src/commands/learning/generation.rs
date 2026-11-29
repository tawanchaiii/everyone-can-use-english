//! `NativeLearningGeneration` (`src/main/learning/native-generation.ts`) on the ACP unit:
//! `generate`, `retryGeneration`, `generateAsset`, `narrateMapNode`, the provider attempts
//! they own and the queued asset stages a committed lesson or map leaves behind.
//!
//! Text and map stages run one ACP session (`codex`, `claude`, `opencode`) that may use only
//! the Enjoy MCP tools of its grant, or the Azure OpenAI HTTP provider. Asset stages run
//! `narration.rs`. Every attempt is tracked from before it starts until its provider work
//! has stopped and its workspace is gone; `cancel_attempt` is that stop.
//!
//! Differences from Electron: an agent is only resolved before a job starts, not probed
//! with a full handshake (the capability refresh does that); an agent session gets a
//! private workspace but keeps the user's own home, because host agents (ADR-004) need
//! their own login.

use super::application::{self, AttemptIds, McpApplication};
use super::jobs::{self, NewStage};
use super::runtime::{BoxFuture, Generation};
use super::storage::{
    ASSET_SLOT, GENERATED_ASSET, GENERATION_STAGE, LESSON, LESSON_REVISION, MAP, MAP_REVISION, Row,
    fail, find_all, find_one, map_group_asset_source, new_id, str_of, to_row,
};
use super::{azure, canonical, contract, narration};
use crate::acp::client::{McpEndpoint, SessionInput, run_session};
use crate::acp::mcp::{CapabilityRegistry, Identity, McpServer};
use crate::acp::process::Launch;
use crate::backend::Connected;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const LEASE_MS: i64 = 900_000;
const AGENT_TIMEOUT: Duration = Duration::from_secs(600);
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const GRANT_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_GRANTS: usize = 64;
pub const AGENT_PROVIDERS: [&str; 3] = ["codex", "claude", "opencode"];
const LANGUAGES: &str = include_str!("../../../../src/constants/languages.json");
const PUBLIC_ERROR_CODES: &[&str] = &[
    "acp_adapter_missing",
    "acp_adapter_unavailable",
    "invalid_audio",
    "learning_attempt_stale",
    "learning_candidate_scope_mismatch",
    "learning_cleanup_failed",
    "learning_job_cancelled",
    "learning_lease_expired",
    "learning_native_asset_required",
    "learning_not_found",
    "learning_revision_conflict",
    "learning_slot_mismatch",
    "learning_stage_busy",
    "native_auth",
    "native_auth_required",
    "native_cancelled",
    "native_cleanup_failed",
    "native_error",
    "native_foreign_tools",
    "native_image_unavailable",
    "native_invalid_request",
    "native_launch",
    "native_mcp",
    "native_mcp_unavailable",
    "native_model_unavailable",
    "native_output_limit",
    "native_probe_failed",
    "native_process_failed",
    "native_protocol",
    "native_protocol_error",
    "native_protocol_timeout",
    "native_submission_missing",
    "native_timeout",
    "native_turn_failed",
    "native_unavailable",
    "native_workspace_failed",
    "profile_changed",
    "profile_closed",
    "speech_cancelled",
    "speech_auth",
    "speech_network",
    "speech_local_server_unavailable",
    "speech_failed",
    "speech_not_configured",
    "speech_quota",
    "speech_timeout",
    "azure_text_not_configured",
    "azure_text_auth",
    "azure_text_quota",
    "azure_text_timeout",
    "azure_text_cancelled",
    "azure_text_failed",
    "azure_text_invalid",
    "learning_validation_exhausted",
];

/// Finds the launch for an agent id, or the reason it cannot run (`TextService::resolver`).
pub use crate::acp::text::Resolver;

fn stable_error_code(code: &str) -> &str {
    if PUBLIC_ERROR_CODES.contains(&code) {
        code
    } else {
        "native_error"
    }
}

fn outcome_may_be_unknown(code: &str) -> bool {
    matches!(
        code,
        "native_timeout"
            | "native_cleanup"
            | "native_cleanup_failed"
            | "native_mcp"
            | "native_protocol"
            | "native_protocol_timeout"
            | "native_process_failed"
    )
}

/// `translationLanguageInstruction` of `src/lib/learner-language.ts`.
pub fn translation_rule(native_language: Option<&str>) -> String {
    let languages: Vec<Value> = serde_json::from_str(LANGUAGES).unwrap_or_default();
    let name_of = |code: &str| {
        languages
            .iter()
            .find(|language| language["code"] == code)
            .and_then(|language| language["name"].as_str())
            .map(str::to_string)
    };
    let (code, name) = native_language
        .and_then(|code| name_of(code).map(|name| (code.to_string(), name)))
        .unwrap_or_else(|| ("th-TH".into(), name_of("th-TH").unwrap_or_default()));
    format!(
        "Write every translationVi and exampleTranslationVi value in the learner's native language: {name} ({code}). Despite the field names, do not write Vietnamese unless that is the native language."
    )
}

async fn learner_translation_rule(c: &Connected) -> String {
    let language = crate::commands::user_settings::get(c, "native_language")
        .await
        .unwrap_or(Value::Null);
    translation_rule(language.as_str())
}

/// `generationPrompt`.
pub fn generation_prompt(resource_type: &str, translation_rule: &str) -> String {
    let lesson = resource_type == "lesson";
    let (submit_tool, payload_name) = if lesson {
        ("enjoy.submit_lesson_draft", "lesson draft")
    } else {
        ("enjoy.submit_mindmap", "mindmap graph")
    };
    let validator_rules: &[&str] = if lesson {
        &[
            "Use every finalized brief target in at least one section and exactly one glossary entry.",
            "Keep all IDs unique and all section, scene, entity, exercise, and target references valid.",
            "Respect the brief level, length, imageCount, and the exact schema exposed by the submit tool.",
            "Make the story English, use each target naturally, and include valid practice exposure for every target.",
            "Each fill acceptedAnswer must fit the blank verbatim as a grammatical sentence. Keep articles already written before the blank out of acceptedAnswers, and use exactly one word when the prompt asks for one word.",
            "For each fill exercise, use the relevant finalized target term as its single accepted answer, and phrase the sentence so that this exact term fits grammatically.",
            "Write natural vocabulary practice at the requested level, with scrambled order tokens and clear, unambiguous correct answers.",
            "Build each order exercise from a complete grammatical sentence or complete quoted utterance already present in the story. Keep its subject, finite verb, articles, and other required words when making the scrambled tokens.",
            "Keep exercises about named characters or events consistent with the story, including the exact item, quantity, action, and destination. Reconstruct each accepted order before submission and compare it with its source sentence.",
            "Check each story sentence against context.rubric.maxSentenceWords before submission, and split sentences that exceed the requested level guidance into shorter complete sentences.",
        ]
    } else {
        &[
            "Use unique node and edge IDs, one existing rootNodeId, and only valid edge endpoints.",
            "Keep the graph connected, avoid self edges and duplicate semantic edges, and use only allowed edge kinds.",
            "Create about three studyGroups with three to four ordered nonroot words per group when the topic supports that size. Never put more than six words in one group or more than eight groups in the graph.",
            "Make studyGroups an exact partition of all nonroot nodes: every nonroot node appears once, with no root, duplicate, or missing node.",
            "Give every nonroot node an IPA value. Use the exact study group fields id, title, translationVi, nodeIds, example, and exampleTranslationVi.",
            "When context.brief.illustrations is true, give every study group an illustration object with exactly prompt and alt. Keep all learning text out of the image prompt.",
            "Match vocabulary and examples to context.brief.level, and use context.rubric.maxSentenceWords as the sentence-length guide.",
            "Set model-supplied evidence to status unverified and follow the exact schema exposed by the submit tool.",
        ]
    };
    let mut lines = vec![
        "You are generating one bounded learning artifact for Enjoy.".to_string(),
        "First call enjoy.get_job_context and treat its identity and content as authoritative."
            .into(),
        "Use context.rubric explicitly for the required word range and maximum sentence length."
            .into(),
        format!(
            "Create one {payload_name} that satisfies the MCP tool schema and all application validators."
        ),
    ];
    lines.extend(validator_rules.iter().map(|rule| rule.to_string()));
    lines.push(translation_rule.into());
    lines.extend([
        format!("Call {submit_tool} with schemaVersion 1, the exact jobId, stageId, and attemptId from context, and set expectedRevisionId to context.revisionId."),
        "If the tool returns accepted false, correct the reported validation issues and resubmit within the allowed limit.".into(),
        "The task is complete only when the submit tool returns accepted true.".into(),
        "Do not claim completion in prose, write files, invoke shell commands, or use tools outside the Enjoy MCP server.".into(),
        "After accepted true, return only a short confirmation. Prose and local files never commit the artifact.".into(),
    ]);
    lines.join("\n")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Accepted,
    Failed,
    Cancelled,
    CleanupPending,
}

/// What one attempt runs once it is tracked.
enum Work {
    Agent {
        launch: Launch,
        model: Option<String>,
        resource_type: String,
    },
    Azure {
        config: azure::Config,
        resource_type: String,
    },
    Asset,
}

struct Tracked {
    cancel: CancellationToken,
    finished: CancellationToken,
    root: Option<PathBuf>,
}

#[derive(Default)]
struct State {
    attempts: HashMap<String, Tracked>,
    pending_stops: HashSet<String>,
    claimed: HashSet<String>,
    released: HashSet<String>,
    connections: HashSet<String>,
    drains: HashSet<String>,
}

struct Inner {
    resolve: Resolver,
    registry: Arc<CapabilityRegistry>,
    server: tokio::sync::Mutex<Option<McpServer>>,
    state: Mutex<State>,
    tasks: AtomicUsize,
}

pub struct AcpGeneration {
    inner: Arc<Inner>,
}

impl AcpGeneration {
    pub fn new(resolve: Resolver) -> Self {
        Self {
            inner: Arc::new(Inner {
                resolve,
                registry: Arc::new(CapabilityRegistry::new(MAX_GRANTS)),
                server: tokio::sync::Mutex::new(None),
                state: Mutex::default(),
                tasks: AtomicUsize::new(0),
            }),
        }
    }
}

struct TaskGuard(Arc<Inner>);
impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.tasks.fetch_sub(1, Ordering::SeqCst);
    }
}

fn text(input: &Map<String, Value>, key: &str) -> String {
    input
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn ids_of(job: &Row, stage: &Row, attempt: &Row) -> AttemptIds {
    let id = |row: &Row, key: &str| str_of(row, key).unwrap_or_default().to_string();
    AttemptIds {
        job_id: id(job, "id"),
        stage_id: id(stage, "id"),
        attempt_id: id(attempt, "id"),
        revision_id: id(job, "revisionId"),
    }
}

fn job_id(job: &Row) -> Value {
    json!({ "jobId": job["id"] })
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Background work the runtime still owns; [`Generation::busy`] reports it.
    fn spawn<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl std::future::Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        self.tasks.fetch_add(1, Ordering::SeqCst);
        let guard = TaskGuard(self.clone());
        tokio::spawn(async move {
            let _guard = guard;
            work.await
        })
    }

    /// `capabilities({ fresh: true })`: a prompt-free ACP handshake per agent, then Azure.
    async fn capabilities(&self, c: &Connected) -> Vec<Value> {
        let agents = AGENT_PROVIDERS.iter().map(|provider| async move {
            let unavailable = |reason: &str| {
                let reason = if PUBLIC_ERROR_CODES.contains(&reason) {
                    reason
                } else {
                    "native_probe_failed"
                };
                json!({"provider": provider, "text": false, "image": false, "reason": reason})
            };
            let launch = match (self.resolve)(provider) {
                Ok(launch) => launch,
                Err(reason) => return unavailable(&reason),
            };
            use std::os::unix::fs::DirBuilderExt;
            let dir =
                std::env::temp_dir().join(format!("enjoy-acp-inspect-{}", uuid::Uuid::new_v4()));
            if std::fs::DirBuilder::new().mode(0o700).create(&dir).is_err() {
                return unavailable("native_probe_failed");
            }
            let probed = run_session(SessionInput {
                launch,
                workspace: dir.clone(),
                model: None,
                system_prompt: None,
                mcp: None,
                prompt: None,
                timeout: PROBE_TIMEOUT,
                cancel: CancellationToken::new(),
                on_event: None,
            })
            .await;
            let _ = std::fs::remove_dir_all(&dir);
            match probed {
                Ok(_) => {
                    json!({"provider": provider, "text": true, "image": false, "reason": null})
                }
                Err(error) => unavailable(&error.code),
            }
        });
        let mut capabilities = futures::future::join_all(agents).await;
        let configured = azure::configured(c).await.is_some();
        capabilities.push(json!({
            "provider": "azure-openai", "text": configured, "image": false,
            "reason": if configured { Value::Null } else { json!("azure_text_not_configured") },
        }));
        capabilities
    }

    /// The agent launch or Azure configuration a text stage needs, checked before a job starts.
    async fn text_work(
        c: &Connected,
        resolve: &Resolver,
        provider: &str,
        model: Option<String>,
        resource_type: &str,
    ) -> Result<Work, String> {
        let resource_type = resource_type.to_string();
        if provider == "azure-openai" {
            let mut config = azure::configured(c)
                .await
                .ok_or_else(|| "azure_text_not_configured".to_string())?;
            if let Some(model) = model {
                config.model = model;
            }
            return Ok(Work::Azure {
                config,
                resource_type,
            });
        }
        let launch = resolve(provider).map_err(|reason| {
            if PUBLIC_ERROR_CODES.contains(&reason.as_str()) {
                reason
            } else {
                "native_unavailable".into()
            }
        })?;
        Ok(Work::Agent {
            launch,
            model,
            resource_type,
        })
    }

    async fn generate(
        self: &Arc<Self>,
        c: &Arc<Connected>,
        input: &Map<String, Value>,
    ) -> Result<Value, String> {
        c.learning.assert_open()?;
        let provider = text(input, "provider");
        let resource_type = text(input, "resourceType");
        let model = input
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string);
        let work = Self::text_work(c, &self.resolve, &provider, model, &resource_type).await?;
        let kind = if resource_type == "lesson" {
            "text"
        } else {
            "map"
        };
        let requested = [NewStage {
            key: kind.into(),
            kind,
            slot_id: Value::Null,
        }];
        let (job, stages) = jobs::create(c, input, &text(input, "requestKey"), &requested).await?;
        let Some(stage) = stages
            .into_iter()
            .find(|stage| stage["kind"] == kind && stage["key"] == kind)
        else {
            return fail("learning_request_conflict");
        };
        if stage["state"] != "queued" {
            if stage["state"] == "completed" {
                self.schedule_drain_after_cleanup(c, &job, &stage);
            }
            return Ok(job_id(&job));
        }
        let attempt = match jobs::begin_attempt(c, &stage["id"], &provider, false, LEASE_MS).await {
            Ok(attempt) => attempt,
            Err(error) => {
                if Self::claimed_after_start_failure(c, &job, &stage).await? {
                    return Ok(job_id(&job));
                }
                return Err(error);
            }
        };
        let completion = self.launch(c, &job, &stage, &attempt, work).await?;
        let (inner, connected, id) = (self.clone(), c.clone(), job["id"].clone());
        self.spawn(async move {
            if matches!(completion.await, Ok(Outcome::Accepted)) {
                inner.schedule_drain(&connected, &id);
            }
        });
        Ok(job_id(&job))
    }

    async fn retry(
        self: &Arc<Self>,
        c: &Arc<Connected>,
        input: &Map<String, Value>,
    ) -> Result<Value, String> {
        c.learning.assert_open()?;
        let state = jobs::get(c, &input["jobId"]).await?;
        let job = state["job"].as_object().cloned().unwrap_or_default();
        let Some(stage) = state["stages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|stage| stage["id"] == input["stageId"])
            .and_then(Value::as_object)
            .cloned()
        else {
            return fail("learning_not_found");
        };
        let stage_state = str_of(&stage, "state").unwrap_or_default();
        if !["failed", "interrupted", "awaiting_retry", "cancelled"].contains(&stage_state) {
            return fail("learning_stage_busy");
        }
        if let Some(previous) = str_of(&stage, "activeAttemptId") {
            let running = state["attempts"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|attempt| attempt["id"] == previous && attempt["state"] == "running");
            if running {
                return fail("learning_stage_busy");
            }
            if self.cancel_attempt(previous).await.is_err() {
                return fail("learning_cleanup_failed");
            }
        }
        let kind = str_of(&stage, "kind").unwrap_or_default().to_string();
        let text_stage = kind == "text" || kind == "map";
        let provider = text(input, "provider");
        let work = if text_stage {
            let model = input
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string);
            let resource_type = str_of(&job, "resourceType").unwrap_or_default();
            Self::text_work(c, &self.resolve, &provider, model, resource_type).await?
        } else {
            Work::Asset
        };
        let attempt_provider = match kind.as_str() {
            "image" => "codex",
            "audio" => "speech",
            _ => provider.as_str(),
        };
        let attempt =
            jobs::begin_attempt(c, &stage["id"], attempt_provider, true, LEASE_MS).await?;
        let completion = self.launch(c, &job, &stage, &attempt, work).await?;
        let (inner, connected, id) = (self.clone(), c.clone(), job["id"].clone());
        self.spawn(async move {
            let outcome = completion.await.unwrap_or(Outcome::Cancelled);
            let drains = if text_stage {
                outcome == Outcome::Accepted
            } else {
                matches!(outcome, Outcome::Accepted | Outcome::Failed)
            };
            if drains {
                inner.schedule_drain(&connected, &id);
            }
        });
        Ok(job_id(&job))
    }

    /// `generateAsset`: a slot of the active, ready revision whose source is unchanged.
    async fn generate_asset(
        self: &Arc<Self>,
        c: &Arc<Connected>,
        input: &Map<String, Value>,
    ) -> Result<Value, String> {
        c.learning.assert_open()?;
        let lesson = input["resourceType"] == "lesson";
        let slot = c
            .learning
            .write(&c.db, async |conn| {
                let Some(slot) =
                    find_one(conn, c, &ASSET_SLOT, &[("id", input["slotId"].clone())]).await?
                else {
                    return fail("learning_not_found");
                };
                let (model, revision_model, owner) = if lesson {
                    (&LESSON, &LESSON_REVISION, "lessonId")
                } else {
                    (&MAP, &MAP_REVISION, "mapId")
                };
                let Some(resource) =
                    find_one(conn, c, model, &[("id", input["resourceId"].clone())]).await?
                else {
                    return fail("learning_not_found");
                };
                if resource["activeRevisionId"] != input["revisionId"] {
                    return fail("learning_revision_conflict");
                }
                let filters = [
                    ("id", input["revisionId"].clone()),
                    (owner, input["resourceId"].clone()),
                ];
                let Some(revision) = find_one(conn, c, revision_model, &filters).await? else {
                    return fail("learning_not_found");
                };
                if revision["status"] != "ready" {
                    return fail("learning_revision_conflict");
                }
                let content = &revision["content"];
                let hash_matches = |source: &Value| {
                    canonical::payload_hash(source).is_ok_and(|hash| slot["sourceHash"] == hash)
                };
                let find = |list: &str| {
                    content[list]
                        .as_array()
                        .and_then(|items| items.iter().find(|item| item["id"] == slot["sourceId"]))
                };
                let kind = (str_of(&slot, "kind"), str_of(&slot, "sourceType"));
                let fits = if lesson {
                    let source = match kind {
                        (Some("image"), Some("scene")) => find("scenes"),
                        (Some("audio"), Some("section")) => find("sections"),
                        _ => None,
                    };
                    slot["lessonRevisionId"] == input["revisionId"]
                        && slot["mapRevisionId"].is_null()
                        && contract::lesson_draft(content)
                        && source.is_some_and(hash_matches)
                } else {
                    let source = match kind {
                        (Some("audio"), Some("node")) => find("nodes").cloned(),
                        (Some("image"), Some("group")) => find("studyGroups")
                            .filter(|group| !group["illustration"].is_null())
                            .map(|group| map_group_asset_source(content, group)),
                        _ => None,
                    };
                    slot["lessonRevisionId"].is_null()
                        && slot["mapRevisionId"] == input["revisionId"]
                        && contract::mindmap_graph(content)
                        && source.as_ref().is_some_and(hash_matches)
                };
                if !fits {
                    return fail("learning_slot_mismatch");
                }
                Ok(slot)
            })
            .await?;
        let kind = if slot["kind"] == "image" {
            "image"
        } else {
            "audio"
        };
        let requested = [NewStage {
            key: format!("{kind}.{}", str_of(&slot, "sourceId").unwrap_or_default()),
            kind,
            slot_id: slot["id"].clone(),
        }];
        let (job, stages) = jobs::create(c, input, &text(input, "requestKey"), &requested).await?;
        let Some(stage) = stages
            .into_iter()
            .find(|stage| stage["slotId"] == slot["id"] && stage["kind"] == kind)
        else {
            return fail("learning_request_conflict");
        };
        if stage["state"] != "queued" {
            return Ok(job_id(&job));
        }
        self.start_asset(c, &job, &stage).await?;
        Ok(job_id(&job))
    }

    /// Starts a queued asset stage; its completion only ends the attempt.
    async fn start_asset(
        self: &Arc<Self>,
        c: &Arc<Connected>,
        job: &Row,
        stage: &Row,
    ) -> Result<(), String> {
        let provider = if stage["kind"] == "image" {
            "codex"
        } else {
            "speech"
        };
        let attempt = match jobs::begin_attempt(c, &stage["id"], provider, false, LEASE_MS).await {
            Ok(attempt) => attempt,
            Err(error) => {
                if Self::claimed_after_start_failure(c, job, stage).await? {
                    return Ok(());
                }
                return Err(error);
            }
        };
        self.launch(c, job, stage, &attempt, Work::Asset)
            .await
            .map(drop)
    }

    /// `narrateMapNode`: the node's selected narration, or a job that makes one.
    async fn narrate(
        self: &Arc<Self>,
        c: &Arc<Connected>,
        input: &Map<String, Value>,
    ) -> Result<Value, String> {
        c.learning.assert_open()?;
        let (map_id, revision_id) = (input["mapId"].clone(), input["revisionId"].clone());
        let (slot_id, selected, created_slot) = c
            .learning
            .write(&c.db, async |conn| {
                let Some(map) = find_one(conn, c, &MAP, &[("id", map_id.clone())]).await? else {
                    return fail("learning_not_found");
                };
                if map["activeRevisionId"] != revision_id {
                    return fail("learning_revision_conflict");
                }
                let filters = [("id", revision_id.clone()), ("mapId", map_id.clone())];
                let Some(revision) = find_one(conn, c, &MAP_REVISION, &filters).await? else {
                    return fail("learning_not_found");
                };
                if revision["status"] != "ready" || !contract::mindmap_graph(&revision["content"]) {
                    return fail("learning_revision_conflict");
                }
                let Some(node) = revision["content"]["nodes"]
                    .as_array()
                    .and_then(|nodes| nodes.iter().find(|node| node["id"] == input["nodeId"]))
                else {
                    return fail("learning_not_found");
                };
                let node_id = node["id"].as_str().unwrap_or_default();
                let slot_key = format!(
                    "{}:audio:{node_id}",
                    revision_id.as_str().unwrap_or_default()
                );
                let source_hash = canonical::payload_hash(node)?;
                if let Some(slot) =
                    find_one(conn, c, &ASSET_SLOT, &[("slotKey", json!(slot_key))]).await?
                {
                    let belongs = slot["lessonRevisionId"].is_null()
                        && slot["mapRevisionId"] == revision_id
                        && slot["sourceType"] == "node"
                        && slot["sourceId"] == node["id"]
                        && slot["kind"] == "audio"
                        && slot["sourceHash"] == source_hash;
                    if !belongs {
                        return fail("learning_slot_mismatch");
                    }
                    return Ok((slot["id"].clone(), slot["selectedAssetId"].clone(), false));
                }
                let slot_id = new_id();
                let slot = json!({
                    "id": slot_id, "profileId": c.profile_id, "lessonRevisionId": null,
                    "mapRevisionId": revision_id, "sourceType": "node", "sourceId": node_id,
                    "kind": "audio", "sourceHash": source_hash, "slotKey": slot_key,
                });
                super::storage::create(conn, &ASSET_SLOT, to_row(slot)).await?;
                Ok((slot_id, Value::Null, true))
            })
            .await?;
        if !selected.is_null() {
            return Ok(json!({ "jobId": null, "assetId": selected }));
        }
        let target = to_row(
            json!({ "resourceType": "map", "resourceId": map_id, "revisionId": revision_id }),
        );
        let requested = [NewStage {
            key: "audio".into(),
            kind: "audio",
            slot_id: slot_id.clone(),
        }];
        let created = jobs::create(c, &target, &text(input, "requestKey"), &requested).await;
        let (job, stages) = match created {
            Ok(created) => created,
            Err(error) => {
                if created_slot {
                    Self::remove_unused_narration_slot(c, &slot_id).await?;
                }
                return Err(error);
            }
        };
        let Some(stage) = stages
            .into_iter()
            .find(|stage| stage["kind"] == "audio" && stage["key"] == "audio")
        else {
            return fail("learning_request_conflict");
        };
        if stage["state"] == "queued" {
            self.start_asset(c, &job, &stage).await?;
        }
        Ok(json!({ "jobId": job["id"], "assetId": null }))
    }

    async fn remove_unused_narration_slot(c: &Connected, slot_id: &Value) -> Result<(), String> {
        c.learning
            .write(&c.db, async |conn| {
                let filters = [("id", slot_id.clone()), ("selectedAssetId", Value::Null)];
                let Some(slot) = find_one(conn, c, &ASSET_SLOT, &filters).await? else {
                    return Ok(());
                };
                let ours = slot["lessonRevisionId"].is_null()
                    && !slot["mapRevisionId"].is_null()
                    && slot["sourceType"] == "node"
                    && slot["kind"] == "audio";
                let by_slot = [("slotId", slot_id.clone())];
                let referenced = !find_all(conn, c, &GENERATION_STAGE, &by_slot, &[])
                    .await?
                    .is_empty()
                    || !find_all(conn, c, &GENERATED_ASSET, &by_slot, &[])
                        .await?
                        .is_empty();
                if ours && !referenced {
                    let find = super::storage::scoped(c, &ASSET_SLOT, &[("id", slot_id.clone())])?;
                    super::storage::destroy(conn, &ASSET_SLOT, find).await?;
                }
                Ok(())
            })
            .await
    }

    /// `stageClaimedAfterStartFailure`.
    async fn claimed_after_start_failure(
        c: &Connected,
        job: &Row,
        stage: &Row,
    ) -> Result<bool, String> {
        if jobs::fail_unstarted_stage(c, &stage["id"]).await? {
            return Ok(false);
        }
        let current = jobs::get(c, &job["id"]).await?;
        Ok(current["stages"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|candidate| candidate["id"] == stage["id"] && candidate["state"] != "queued"))
    }

    /// `trackAttempt` plus the attempt's workspace, then the provider work in the background.
    async fn launch(
        self: &Arc<Self>,
        c: &Arc<Connected>,
        job: &Row,
        stage: &Row,
        attempt: &Row,
        work: Work,
    ) -> Result<JoinHandle<Outcome>, String> {
        let ids = ids_of(job, stage, attempt);
        let (cancel, finished) = (CancellationToken::new(), CancellationToken::new());
        let tracked = c.learning.assert_open().and_then(|()| {
            let mut state = self.lock();
            if state.attempts.contains_key(&ids.attempt_id) {
                return fail("learning_attempt_already_tracked");
            }
            let record = Tracked {
                cancel: cancel.clone(),
                finished: finished.clone(),
                root: None,
            };
            state.attempts.insert(ids.attempt_id.clone(), record);
            Ok(())
        });
        if let Err(error) = tracked {
            let _ = jobs::fail_attempt(c, &ids.attempt_id, stable_error_code(&error), true).await;
            return Err(error);
        }
        let workspace = match &work {
            Work::Agent { .. } => match attempt_workspace(c, &ids.attempt_id) {
                Ok(root) => {
                    if let Some(record) = self.lock().attempts.get_mut(&ids.attempt_id) {
                        record.root = Some(root.clone());
                    }
                    Some(root.join("workspace"))
                }
                Err(_) => {
                    finished.cancel();
                    let _ = self.cancel_attempt(&ids.attempt_id).await;
                    let _ =
                        jobs::fail_attempt(c, &ids.attempt_id, "native_workspace_failed", false)
                            .await;
                    return fail("native_workspace_failed");
                }
            },
            _ => None,
        };
        let (inner, connected) = (self.clone(), c.clone());
        Ok(self.spawn(async move {
            let result = inner.run(&connected, &ids, work, workspace, &cancel).await;
            inner.settle(&connected, &ids, result, &finished).await
        }))
    }

    async fn run(
        self: &Arc<Self>,
        c: &Arc<Connected>,
        ids: &AttemptIds,
        work: Work,
        workspace: Option<PathBuf>,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        match work {
            Work::Agent {
                launch,
                model,
                resource_type,
            } => {
                let mcp = self.connect_attempt(c, ids).await?;
                let prompt = generation_prompt(&resource_type, &learner_translation_rule(c).await);
                run_session(SessionInput {
                    launch,
                    workspace: workspace.unwrap_or_default(),
                    model,
                    system_prompt: None,
                    mcp: Some(mcp),
                    prompt: Some(prompt),
                    timeout: AGENT_TIMEOUT,
                    cancel: cancel.clone(),
                    on_event: None,
                })
                .await
                .map(drop)
                .map_err(|error| error.code)
            }
            Work::Azure {
                config,
                resource_type,
            } => {
                let rule = learner_translation_rule(c).await;
                azure::run(
                    c,
                    ids,
                    &resource_type,
                    &config,
                    &rule,
                    cancel,
                    azure::TIMEOUT,
                )
                .await
            }
            Work::Asset => narration::run(c, ids, cancel).await,
        }
    }

    /// `executeTrackedAttempt` after the provider work: stop and clean up, then the stage's
    /// terminal state decides the outcome; a stage still running is failed here.
    async fn settle(
        self: &Arc<Self>,
        c: &Connected,
        ids: &AttemptIds,
        result: Result<(), String>,
        finished: &CancellationToken,
    ) -> Outcome {
        let mut failure = result
            .err()
            .map(|code| stable_error_code(&code).to_string());
        finished.cancel();
        let cleaned = self.cancel_attempt(&ids.attempt_id).await.is_ok();
        if !cleaned {
            failure = Some("native_cleanup_failed".into());
        }
        let pending_or = |outcome| {
            if cleaned {
                outcome
            } else {
                Outcome::CleanupPending
            }
        };
        let Ok(state) = jobs::get(c, &json!(ids.job_id)).await else {
            // Cancellation, profile shutdown, or a committed late result owns the terminal state.
            return pending_or(Outcome::Cancelled);
        };
        let find = |list: &str, id: &str| {
            state[list]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["id"] == id))
                .map(|item| item["state"].as_str().unwrap_or_default().to_string())
        };
        let (stage, attempt) = (
            find("stages", &ids.stage_id),
            find("attempts", &ids.attempt_id),
        );
        if stage.as_deref() == Some("completed") && attempt.as_deref() == Some("completed") {
            return pending_or(Outcome::Accepted);
        }
        if state["job"]["state"] == "cancelled"
            || stage.as_deref() == Some("cancelled")
            || attempt.as_deref() == Some("cancelled")
        {
            return Outcome::Cancelled;
        }
        let code = failure.as_deref().unwrap_or("native_submission_missing");
        let unknown = failure.as_deref().is_some_and(outcome_may_be_unknown);
        match jobs::fail_attempt(c, &ids.attempt_id, code, unknown).await {
            Ok(_) => pending_or(Outcome::Failed),
            Err(_) => pending_or(Outcome::Cancelled),
        }
    }

    /// `connectAttempt`: a bearer grant for this attempt's tools on the shared MCP server.
    async fn connect_attempt(
        self: &Arc<Self>,
        c: &Arc<Connected>,
        ids: &AttemptIds,
    ) -> Result<McpEndpoint, String> {
        c.learning.assert_open()?;
        {
            let mut state = self.lock();
            if state.released.contains(&ids.attempt_id) {
                return fail("learning_attempt_released");
            }
            if !state.claimed.insert(ids.attempt_id.clone()) {
                return fail("learning_attempt_connection_exists");
            }
        }
        let (job, stage, _) = c
            .learning
            .write(&c.db, async |conn| {
                application::read_active_attempt(conn, c, ids).await
            })
            .await?;
        let mut tools = vec!["enjoy.get_job_context", "enjoy.get_job_status"];
        if job["resourceType"] == "lesson" {
            tools.push("enjoy.get_lesson_revision");
        }
        match str_of(&stage, "kind") {
            Some("text") => tools.push("enjoy.submit_lesson_draft"),
            Some("map") => tools.push("enjoy.submit_mindmap"),
            Some("exercises") => tools.push("enjoy.submit_exercises"),
            _ => {}
        }
        let identity = Identity {
            profile_id: c.profile_id.clone(),
            connection_id: c.connection_id.clone(),
            job_id: ids.job_id.clone(),
            stage_id: ids.stage_id.clone(),
            attempt_id: ids.attempt_id.clone(),
            revision_id: ids.revision_id.clone(),
        };
        self.registry.revoke_attempt(&ids.attempt_id);
        let token = self.registry.issue(identity, &tools, GRANT_TTL)?;
        self.lock().connections.insert(ids.attempt_id.clone());
        let mut server = self.server.lock().await;
        let running_url = server.as_ref().map(|running| running.url.clone());
        let started = match running_url {
            Some(url) => Ok(url),
            None => {
                let app = Arc::new(McpApplication {
                    connected: Arc::downgrade(c),
                    registry: self.registry.clone(),
                });
                McpServer::start(self.registry.clone(), app)
                    .await
                    .map(|running| server.insert(running).url.clone())
                    .map_err(|_| "native_mcp".to_string())
            }
        };
        drop(server);
        let released = self.lock().released.contains(&ids.attempt_id);
        match started {
            Ok(url) if c.learning.assert_open().is_ok() && !released => {
                Ok(McpEndpoint { url, token })
            }
            other => {
                self.registry.revoke_attempt(&ids.attempt_id);
                self.lock().connections.remove(&ids.attempt_id);
                match other {
                    Err(error) => Err(error),
                    Ok(_) if released => fail("learning_attempt_released"),
                    Ok(_) => fail("profile_closed"),
                }
            }
        }
    }

    /// `releaseAttempt`: no new connection for the attempt; the server closes with the last one.
    async fn release_attempt(&self, attempt_id: &str) {
        let last = {
            let mut state = self.lock();
            state.released.insert(attempt_id.to_string());
            state.connections.remove(attempt_id);
            state.connections.is_empty()
        };
        self.registry.revoke_attempt(attempt_id);
        if last && let Some(server) = self.server.lock().await.take() {
            server.close().await;
        }
    }

    /// `runtime.cancelAttempt`: stop the provider work, wait for it, remove its workspace.
    async fn cancel_attempt(&self, attempt_id: &str) -> Result<(), String> {
        let owned = self.lock().attempts.get(attempt_id).map(|record| {
            (
                record.cancel.clone(),
                record.finished.clone(),
                record.root.clone(),
            )
        });
        let stopped = async {
            if let Some((cancel, finished, root)) = owned {
                cancel.cancel();
                finished.cancelled().await;
                if let Some(root) = root
                    && root.exists()
                {
                    std::fs::remove_dir_all(&root)
                        .map_err(|_| "learning_cleanup_failed".to_string())?;
                }
            }
            Ok::<(), String>(())
        }
        .await;
        self.release_attempt(attempt_id).await;
        let mut state = self.lock();
        match stopped {
            Ok(()) => {
                state.attempts.remove(attempt_id);
                state.pending_stops.remove(attempt_id);
                Ok(())
            }
            Err(error) => {
                state.pending_stops.insert(attempt_id.to_string());
                Err(error)
            }
        }
    }

    fn schedule_drain(self: &Arc<Self>, c: &Arc<Connected>, job_id: &Value) {
        let id = job_id.as_str().unwrap_or_default().to_string();
        if !self.lock().drains.insert(id.clone()) {
            return;
        }
        let (inner, connected) = (self.clone(), c.clone());
        self.spawn(async move {
            let _ = inner.drain(&connected, &id).await;
            inner.lock().drains.remove(&id);
        });
    }

    fn schedule_drain_after_cleanup(self: &Arc<Self>, c: &Arc<Connected>, job: &Row, stage: &Row) {
        let Some(attempt_id) = str_of(stage, "activeAttemptId").map(str::to_string) else {
            return self.schedule_drain(c, &job["id"]);
        };
        let (inner, connected, id) = (self.clone(), c.clone(), job["id"].clone());
        self.spawn(async move {
            if inner.cancel_attempt(&attempt_id).await.is_ok() {
                inner.schedule_drain(&connected, &id);
            }
        });
    }

    /// `drainQueuedAssets`: one queued image or narration stage after another.
    async fn drain(self: &Arc<Self>, c: &Arc<Connected>, job_id: &str) -> Result<(), String> {
        while c.learning.assert_open().is_ok() {
            let state = jobs::get(c, &json!(job_id)).await?;
            let stages: Vec<Row> = state["stages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|stage| stage.as_object().cloned())
                .collect();
            if state["job"]["state"] == "cancelled"
                || stages.iter().any(|stage| stage["state"] == "running")
            {
                return Ok(());
            }
            let Some(stage) = stages.into_iter().find(|stage| {
                matches!(str_of(stage, "kind"), Some("image" | "audio"))
                    && stage["state"] == "queued"
            }) else {
                return Ok(());
            };
            let job = state["job"].as_object().cloned().unwrap_or_default();
            let provider = if stage["kind"] == "image" {
                "codex"
            } else {
                "speech"
            };
            let started =
                match jobs::begin_attempt(c, &stage["id"], provider, false, LEASE_MS).await {
                    Ok(attempt) => self.launch(c, &job, &stage, &attempt, Work::Asset).await,
                    Err(error) => Err(error),
                };
            let completion = match started {
                Ok(completion) => completion,
                Err(_) => {
                    c.learning.assert_open()?;
                    jobs::fail_unstarted_stage(c, &stage["id"]).await?;
                    let refreshed = jobs::get(c, &json!(job_id)).await?;
                    let stages = refreshed["stages"].as_array().cloned().unwrap_or_default();
                    let failed = stages.iter().any(|candidate| {
                        candidate["id"] == stage["id"] && candidate["state"] == "failed"
                    });
                    if !failed
                        || stages
                            .iter()
                            .any(|candidate| candidate["state"] == "running")
                    {
                        return Ok(());
                    }
                    continue;
                }
            };
            let outcome = completion.await.unwrap_or(Outcome::Cancelled);
            if !matches!(outcome, Outcome::Accepted | Outcome::Failed) {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Profile shutdown: stop every attempt, then the MCP server.
    async fn close(&self) {
        self.registry.revoke_all();
        let ids: Vec<String> = self.lock().attempts.keys().cloned().collect();
        for id in ids {
            let _ = self.cancel_attempt(&id).await;
        }
        if let Some(server) = self.server.lock().await.take() {
            server.close().await;
        }
    }
}

/// `createAttemptDirectories`: `<userData>/native-jobs/<connectionId>/<attemptId>/workspace`,
/// owner-only, never through a symlink.
fn attempt_workspace(c: &Connected, attempt_id: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let safe = |segment: &str| {
        (1..=128).contains(&segment.len())
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    let Some(user_data) = c.learning.asset_root.parent() else {
        return fail("native_workspace_failed");
    };
    if !safe(&c.connection_id) || !safe(attempt_id) {
        return fail("native_workspace_failed");
    }
    let secure = |path: &PathBuf, recursive: bool| {
        let created = std::fs::DirBuilder::new()
            .recursive(recursive)
            .mode(0o700)
            .create(path);
        if let Err(error) = created
            && !(recursive && error.kind() == std::io::ErrorKind::AlreadyExists)
        {
            return false;
        }
        std::fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
    };
    let connection = user_data.join("native-jobs").join(&c.connection_id);
    let root = connection.join(attempt_id);
    if !secure(&connection, true) || !secure(&root, false) {
        return fail("native_workspace_failed");
    }
    if !secure(&root.join("workspace"), false) {
        let _ = std::fs::remove_dir_all(&root);
        return fail("native_workspace_failed");
    }
    Ok(root)
}

impl Generation for AcpGeneration {
    fn capabilities<'a>(&'a self, c: &'a Connected) -> BoxFuture<'a, Vec<Value>> {
        Box::pin(self.inner.capabilities(c))
    }

    fn request<'a>(
        &'a self,
        c: &'a Arc<Connected>,
        action: &'a str,
        input: &'a Map<String, Value>,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            match action {
                "generate" => self.inner.generate(c, input).await,
                "retryGeneration" => self.inner.retry(c, input).await,
                "generateAsset" => self.inner.generate_asset(c, input).await,
                "narrateMapNode" => self.inner.narrate(c, input).await,
                _ => fail("learning_request_invalid"),
            }
        })
    }

    fn cancel_attempt<'a>(&'a self, attempt_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(self.inner.cancel_attempt(attempt_id))
    }

    fn is_attempt_tracked(&self, attempt_id: &str) -> bool {
        let state = self.inner.lock();
        state.attempts.contains_key(attempt_id) || state.pending_stops.contains(attempt_id)
    }

    fn pending_stops(&self) -> Vec<String> {
        self.inner.lock().pending_stops.iter().cloned().collect()
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.inner.close())
    }

    fn busy(&self) -> bool {
        self.inner.tasks.load(Ordering::SeqCst) > 0
    }
}
