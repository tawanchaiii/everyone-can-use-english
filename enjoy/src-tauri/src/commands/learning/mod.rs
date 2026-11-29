//! `learning` namespace: the learning studio (`src/main/learning/`). `learning-context` and
//! `learning-request` are `src/main/learning/ipc.ts`; the request parsing and dispatch are
//! `LearningController` (`controller.ts`). Errors reach the renderer only as the codes in
//! [`SAFE_ERRORS`], everything else as `learning_request_failed`, as `safeError` does.
//!
//! Electron also pins the sender to the app's main frame (`ipc-guard.ts`); a Tauri command
//! only ever comes from the app's own webview, so that check has no counterpart here.

mod application;
mod assets;
mod azure;
mod canonical;
mod contract;
mod generation;
#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
pub(crate) mod generation_tests;
mod grading;
mod jobs;
mod narration;
mod runtime;
mod storage;

pub use assets::serve as serve_asset;
pub use generation::AcpGeneration;
pub use runtime::{LearningRuntime, open};

use crate::backend::{Backend, Connected};
use crate::ipc::IpcResult;
use base64::Engine;
use contract::{is_content_id, is_resource_id, js_trim, utf16_len};
use serde_json::{Value, json};
use std::sync::Arc;
use storage::{Row, fail, new_id, to_row};

const SAFE_ERRORS: &[&str] = &[
    "learning_ipc_sender_denied",
    "learning_context_denied",
    "learning_not_ready",
    "learning_request_invalid",
    "learning_not_found",
    "learning_revision_conflict",
    "learning_asset_cleanup_failed",
    "learning_request_failed",
    "learning_cleanup_failed",
    "learning_service_closed",
    "profile_changed",
    "profile_closed",
    "profile_quiesce_failed",
    "resource_busy",
    "invalid_id",
    "invalid_content",
    "invalid_reference",
    "invalid_layout",
    "invalid_answer",
    "invalid_exercise",
    "invalid_audio",
    "asset_too_large",
    "asset_conflict",
    "learning_revision_busy",
    "learning_job_not_retryable",
    "native_auth_required",
    "native_unsupported_version",
    "native_missing",
    "native_probe_failed",
    "native_text_unavailable",
    "native_capability_unavailable",
    "native_generation_failed",
    "native_provider_unavailable",
    "native_auth_unconfirmed",
    "native_version_unsupported",
    "native_binary_missing",
    "native_unavailable",
    "native_workspace_failed",
    "native_cleanup_failed",
    "speech_not_configured",
    "learning_stage_busy",
    "learning_resource_busy",
    "learning_request_conflict",
    "learning_job_invalid",
    "learning_attempt_stale",
    "acp_node_unavailable",
    "acp_node_unsupported",
    "acp_adapter_unavailable",
    "acp_adapter_changed",
    "acp_adapter_missing",
    "native_model_unavailable",
    "azure_text_not_configured",
    "azure_text_auth",
    "azure_text_quota",
    "azure_text_timeout",
    "azure_text_cancelled",
    "azure_text_failed",
    "azure_text_invalid",
    "learning_validation_exhausted",
];
const GENERATION_ACTIONS: [&str; 4] = [
    "generate",
    "retryGeneration",
    "generateAsset",
    "narrateMapNode",
];
const MAX_RECORDING_BYTES: usize = 16 * 1024 * 1024;

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let result = match channel {
        "learning-context" => context(backend, args.first()).await,
        "learning-request" => {
            let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
            request(backend, arg(0), arg(1), arg(2)).await
        }
        _ => return None,
    };
    Some(result.map_err(safe_error))
}

/// `safeError`; a `not_ported:` answer passes through so the missing port stays visible.
fn safe_error(code: String) -> String {
    if SAFE_ERRORS.contains(&code.as_str()) || code.starts_with("not_ported:") {
        code
    } else {
        "learning_request_failed".into()
    }
}

/// `current()`: the open runtime of the connected profile.
async fn current(backend: &Backend) -> Result<Arc<Connected>, String> {
    let connected = backend
        .connected()
        .await
        .map_err(|_| "learning_not_ready".to_string())?;
    connected.learning.assert_open()?;
    Ok(connected)
}

/// `learning-context`. The Tauri bridge sends a missing argument as `null`, so null is no options.
async fn context(backend: &Backend, options: Option<&Value>) -> IpcResult {
    let c = current(backend).await?;
    let refresh = match options {
        None | Some(Value::Null) => false,
        Some(Value::Object(map))
            if map.keys().all(|key| key == "refreshCapabilities")
                && map.get("refreshCapabilities").is_none_or(Value::is_boolean) =>
        {
            map.get("refreshCapabilities") == Some(&Value::Bool(true))
        }
        Some(_) => return fail("learning_request_invalid"),
    };
    let capabilities = if refresh {
        c.learning.generation.capabilities(&c).await
    } else {
        c.learning.cached_capabilities().unwrap_or_else(|| {
            runtime::PROVIDERS
                .iter()
                .map(|provider| json!({"provider": provider, "text": false, "image": false, "reason": "native_not_checked"}))
                .collect()
        })
    };
    c.learning.assert_open()?;
    if !Arc::ptr_eq(&current(backend).await?, &c) {
        return fail("profile_changed");
    }
    if refresh {
        c.learning.cache_capabilities(capabilities.clone());
    }
    Ok(json!({
        "profileId": c.profile_id,
        "connectionId": c.connection_id,
        "capabilities": capabilities,
        "healthError": c.learning.health_error(),
    }))
}

/// `assertLearningContext`: the request names this exact profile and connection.
fn assert_context(c: &Connected, context: &Value) -> Result<(), String> {
    let id = |key: &str| {
        context
            .get(key)
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && utf16_len(id) <= 200)
    };
    if context.is_object()
        && id("profileId") == Some(c.profile_id.as_str())
        && id("connectionId") == Some(c.connection_id.as_str())
    {
        Ok(())
    } else {
        fail("learning_context_denied")
    }
}

async fn request(backend: &Backend, context: &Value, action: &Value, input: &Value) -> IpcResult {
    let c = current(backend).await?;
    assert_context(&c, context)?;
    c.learning.assert_open()?;
    let action = action.as_str().unwrap_or_default();
    let input = parse_input(action, input).ok_or("learning_request_invalid")?;
    dispatch(&c, action, &input).await
}

type Check = fn(&Value) -> bool;

/// A zod `.strict()` object: known keys only, required ones present, every value passing its check.
fn strict(input: &Value, required: &[(&str, Check)], optional: &[(&str, Check)]) -> Option<Row> {
    let map = input.as_object()?;
    let known = |key: &String| required.iter().chain(optional).any(|(name, _)| name == key);
    let required_ok = required
        .iter()
        .all(|(name, check)| map.get(*name).is_some_and(check));
    let optional_ok = optional
        .iter()
        .all(|(name, check)| map.get(*name).is_none_or(check));
    (map.keys().all(known) && required_ok && optional_ok).then(|| map.clone())
}

fn bounded(value: &Value, min: usize, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|text| (min..=max).contains(&utf16_len(text)))
}

fn request_key(value: &Value) -> bool {
    value.as_str().is_some_and(|key| {
        (1..=128).contains(&key.len())
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}

fn resource_type(value: &Value) -> bool {
    value == "lesson" || value == "map"
}

fn provider(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|name| runtime::PROVIDERS.contains(&name))
}

/// `z.string().trim().min(1).max(200)`, checked on the trimmed text.
fn model(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| (1..=200).contains(&utf16_len(js_trim(text))))
}

/// `titleSchema`: at most 200 UTF-16 units, not blank.
fn title(value: &Value) -> bool {
    bounded(value, 0, 200) && value.as_str().is_some_and(|text| !js_trim(text).is_empty())
}

fn position(value: &Value) -> bool {
    strict(
        value,
        &[
            ("id", is_content_id),
            ("x", Value::is_number),
            ("y", Value::is_number),
        ],
        &[],
    )
    .is_some()
}

fn positions(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.len() <= 40 && items.iter().all(position))
}

/// The bytes the Tauri bridge sends for a `Uint8Array`, as `{"$base64": ...}`.
fn recording_bytes(value: &Value) -> Option<Vec<u8>> {
    let encoded = value
        .as_object()
        .filter(|map| map.len() == 1)?
        .get("$base64")?
        .as_str()?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()
        .filter(|bytes| !bytes.is_empty() && bytes.len() <= MAX_RECORDING_BYTES)
}

/// `normalizeRecordingMimeType` accepts it.
fn recording_mime(value: &Value) -> bool {
    let Some(mime) = value.as_str() else {
        return false;
    };
    let token = |text: &str| {
        let bytes = text.as_bytes();
        (1..=32).contains(&bytes.len())
            && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(b))
    };
    let ogg_codecs = mime
        .strip_prefix("audio/ogg;codecs=")
        .is_some_and(|codecs| {
            let list: Vec<&str> = codecs.split(',').collect();
            list.len() <= 4 && list.iter().all(|codec| token(codec))
        });
    matches!(
        mime,
        "audio/wav" | "audio/webm" | "audio/webm;codecs=opus" | "audio/ogg"
    ) || ogg_codecs
}

fn recording(value: &Value) -> bool {
    strict(
        value,
        &[
            ("bytes", |v| recording_bytes(v).is_some()),
            ("mimeType", recording_mime),
        ],
        &[],
    )
    .is_some()
}

/// `parseInput`: the action's schema, or `None` for `learning_request_invalid`.
fn parse_input(action: &str, input: &Value) -> Option<Row> {
    let uuid: Check = is_resource_id;
    let id = [("id", uuid)];
    let mut parsed = match action {
        "narrateMapNode" => strict(
            input,
            &[
                ("mapId", uuid),
                ("revisionId", uuid),
                ("nodeId", is_content_id),
                ("requestKey", request_key),
            ],
            &[],
        ),
        "listJobs" => strict(
            input,
            &[("resourceType", resource_type), ("resourceId", uuid)],
            &[],
        ),
        "retryGeneration" => strict(
            input,
            &[("jobId", uuid), ("stageId", uuid), ("provider", provider)],
            &[("model", model)],
        ),
        "generateAsset" => strict(
            input,
            &[
                ("resourceType", resource_type),
                ("resourceId", uuid),
                ("revisionId", uuid),
                ("slotId", uuid),
                ("requestKey", request_key),
            ],
            &[],
        ),
        "generate" => strict(
            input,
            &[
                ("provider", provider),
                ("resourceType", resource_type),
                ("resourceId", uuid),
                ("revisionId", uuid),
                ("requestKey", |v| bounded(v, 1, 200)),
            ],
            &[("model", model)],
        ),
        "list" => strict(input, &[], &[]),
        "getLesson" | "getMap" | "deleteLesson" | "deleteMap" | "job" | "cancelJob" => {
            strict(input, &id, &[])
        }
        "createLesson" => strict(
            input,
            &[("brief", contract::lesson_brief)],
            &[("title", title)],
        ),
        "createMap" => strict(
            input,
            &[("title", title)],
            &[
                ("lessonRevisionId", uuid),
                ("level", contract::is_cefr_level),
                ("illustrations", Value::is_boolean),
            ],
        ),
        "reviseLesson" => strict(
            input,
            &[
                ("lessonId", uuid),
                ("expectedRevisionId", uuid),
                ("brief", contract::lesson_brief),
                ("content", contract::lesson_draft),
            ],
            &[],
        ),
        "reviseMap" => strict(
            input,
            &[
                ("mapId", uuid),
                ("expectedRevisionId", uuid),
                ("content", contract::mindmap_graph),
            ],
            &[],
        ),
        "saveMapLayout" => strict(
            input,
            &[("mapRevisionId", uuid), ("positions", positions)],
            &[],
        ),
        "selectAsset" => strict(input, &[("slotId", uuid), ("assetId", uuid)], &[]),
        "practice" => strict(
            input,
            &[
                ("lessonRevisionId", uuid),
                ("questionId", is_content_id),
                ("answer", |_| true),
            ],
            &[("recording", recording)],
        ),
        _ => None,
    }?;
    if let Some(Value::String(text)) = parsed.get("model") {
        let trimmed = js_trim(text).to_string();
        parsed.insert("model".into(), Value::String(trimmed));
    }
    Some(parsed)
}

async fn dispatch(c: &Arc<Connected>, action: &str, input: &Row) -> IpcResult {
    let id = input.get("id").cloned().unwrap_or(Value::Null);
    match action {
        "list" => Ok(json!({
            "lessons": storage::list_lessons(c).await?,
            "maps": storage::list_maps(c).await?,
        })),
        action if GENERATION_ACTIONS.contains(&action) => {
            c.learning.generation.request(c, action, input).await
        }
        "listJobs" => {
            let conn = c.db.conn()?;
            let filters = [
                ("resourceType", input["resourceType"].clone()),
                ("resourceId", input["resourceId"].clone()),
            ];
            let mut find = storage::ordered(
                storage::scoped(c, &storage::GENERATION_JOB, &filters)?,
                &storage::GENERATION_JOB,
                &[("createdAt", "DESC")],
            )?;
            find.limit = Some(20);
            let rows = find.all(&conn, &storage::GENERATION_JOB).await?;
            Ok(Value::Array(
                rows.iter()
                    .map(|row| Value::Object(storage::GENERATION_JOB.to_json(row)))
                    .collect(),
            ))
        }
        "getLesson" => storage::get_lesson(c, &id).await,
        "getMap" => storage::get_map(c, &id).await,
        "createLesson" => storage::create_lesson(c, input).await,
        "createMap" => storage::create_map(c, input).await,
        "reviseLesson" => storage::revise_lesson(c, input).await,
        "reviseMap" => storage::revise_map(c, input).await,
        "saveMapLayout" => storage::save_map_layout(c, input).await,
        "selectAsset" => storage::select_asset(c, input).await,
        "deleteLesson" | "deleteMap" => {
            let removed = if action == "deleteLesson" {
                storage::delete_lesson(c, &id).await?
            } else {
                storage::delete_map(c, &id).await?
            };
            for relative_path in removed {
                assets::remove(&c.learning.asset_root, &relative_path)
                    .map_err(|_| "learning_asset_cleanup_failed".to_string())?;
            }
            Ok(json!({ "deleted": true }))
        }
        "practice" => practice(c, input).await,
        "job" => jobs::get(c, &id).await,
        "cancelJob" => cancel_job(c, &id).await,
        _ => fail("learning_request_invalid"),
    }
}

/// `cancelJob`: cancels in one transaction, then stops the provider work this connection owns.
async fn cancel_job(c: &Connected, id: &Value) -> IpcResult {
    for attempt in jobs::cancel(c, id).await? {
        let owner = attempt["metadata"]["ownerConnectionId"].as_str();
        if owner == Some(c.connection_id.as_str()) {
            let attempt_id = attempt["id"].as_str().unwrap_or_default();
            if let Err(error) = c.learning.generation.cancel_attempt(attempt_id).await {
                c.learning.set_health_error(Some("learning_cleanup_failed"));
                return Err(error);
            }
        }
    }
    Ok(json!({ "cancelled": true }))
}

/// `gradeAnswer`: an empty retell answer with a recording is left for self review.
fn grade_answer(exercise: &Value, answer: &Value, has_recording: bool) -> Result<Value, String> {
    if has_recording
        && exercise["kind"] == "retell"
        && answer.as_str().is_some_and(|text| js_trim(text).is_empty())
    {
        return Ok(json!({
            "kind": "retell", "correct": null, "normalizedAnswer": "", "expectedAnswer": null,
            "feedbackCode": "self_review", "targetIds": exercise["targetIds"],
        }));
    }
    grading::grade_practice(exercise, answer).map_err(str::to_string)
}

/// `practice`: grade one answer against a ready revision; a retell recording becomes a
/// practice asset in the same transaction, and its file is removed again if that fails.
async fn practice(c: &Connected, input: &Row) -> IpcResult {
    let mut imported: Option<String> = None;
    let result = c
        .learning
        .write(&c.db, async |conn| {
            let revision_id = input["lessonRevisionId"].clone();
            let question_id = input["questionId"].clone();
            let Some(revision) =
                storage::find_one(conn, c, &storage::LESSON_REVISION, &[("id", revision_id.clone())])
                    .await?
            else {
                return fail("learning_not_found");
            };
            let (brief, content) = (&revision["brief"], &revision["content"]);
            let ready = revision["status"] == "ready"
                && !content.is_null()
                && contract::lesson_brief(brief)
                && contract::lesson_draft(content)
                && contract::validate_lesson_draft(content, brief).is_empty();
            if !ready {
                return fail("invalid_reference");
            }
            let Some(exercise) = content["exercises"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["id"] == question_id))
            else {
                return fail("invalid_reference");
            };
            if !contract::exercise(exercise) {
                return fail("invalid_exercise");
            }
            let recording = input.get("recording");
            if recording.is_some() && exercise["kind"] != "retell" {
                return fail("invalid_audio");
            }
            let grade = grade_answer(exercise, &input["answer"], recording.is_some())?;
            let mut recording_asset_id = Value::Null;
            if let Some(recording) = recording {
                let bytes = recording_bytes(&recording["bytes"]).unwrap_or_default();
                let (root, asset_id) = (c.learning.asset_root.clone(), new_id());
                let id = asset_id.as_str().unwrap_or_default().to_string();
                let metadata = tauri::async_runtime::spawn_blocking(move || {
                    assets::import_audio(&root, &id, &bytes)
                })
                .await
                .map_err(|error| error.to_string())??;
                imported = Some(metadata.relative_path.clone());
                c.learning.assert_open()?;
                recording_asset_id = json!(metadata.id);
                let source_hash = canonical::payload_hash(exercise)?;
                let rid = revision_id.as_str().unwrap_or_default();
                let qid = question_id.as_str().unwrap_or_default();
                let slot_key = format!("lesson-revision:{rid}:practice:{qid}");
                let existing =
                    storage::find_one(conn, c, &storage::ASSET_SLOT, &[("slotKey", json!(slot_key))])
                        .await?;
                let slot_id = match existing {
                    Some(mut slot) => {
                        let belongs = slot["lessonRevisionId"] == revision_id
                            && slot["mapRevisionId"].is_null()
                            && slot["sourceType"] == "practice"
                            && slot["sourceId"] == question_id
                            && slot["kind"] == "audio";
                        if !belongs {
                            return fail("invalid_reference");
                        }
                        let changes = to_row(json!({ "sourceHash": source_hash }));
                        storage::update(conn, &storage::ASSET_SLOT, &mut slot, changes).await?;
                        slot["id"].clone()
                    }
                    None => {
                        let slot_id = new_id();
                        let values = json!({
                            "id": slot_id, "profileId": c.profile_id, "lessonRevisionId": revision_id,
                            "mapRevisionId": null, "sourceType": "practice", "sourceId": question_id,
                            "kind": "audio", "sourceHash": source_hash, "slotKey": slot_key,
                        });
                        storage::create(conn, &storage::ASSET_SLOT, to_row(values)).await?;
                        slot_id
                    }
                };
                let asset = json!({
                    "id": metadata.id, "profileId": c.profile_id, "slotId": slot_id,
                    "relativePath": metadata.relative_path, "kind": "audio",
                    "mimeType": metadata.mime_type, "sha256": metadata.sha256,
                    "sizeBytes": metadata.size_bytes, "width": null, "height": null,
                    "durationMs": metadata.duration_ms, "provenance": {"source": "practice_recording"},
                });
                storage::create(conn, &storage::GENERATED_ASSET, to_row(asset)).await?;
            }
            c.learning.assert_open()?;
            let attempt = json!({
                "id": new_id(), "profileId": c.profile_id, "lessonRevisionId": revision_id,
                "questionId": question_id, "targetIds": exercise["targetIds"], "kind": exercise["kind"],
                "answer": grade["normalizedAnswer"], "result": grade,
                "recordingAssetId": recording_asset_id,
            });
            let attempt = storage::create(conn, &storage::PRACTICE_ATTEMPT, to_row(attempt)).await?;
            Ok(json!({ "attempt": attempt, "grade": grade }))
        })
        .await;
    if result.is_err()
        && let Some(relative_path) = imported
        && assets::remove(&c.learning.asset_root, &relative_path).is_err()
    {
        return fail("learning_asset_cleanup_failed");
    }
    result
}
