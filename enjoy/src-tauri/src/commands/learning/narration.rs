//! One image or narration stage (`src/main/learning/native-assets.ts`): re-read the slot's
//! source under the attempt's lease, produce the asset, import it into the asset store and
//! publish it in the commit transaction. Narration goes through `crate::tts` with the saved
//! `tts_config` (`speech-configuration.ts`). Image generation ran on the Codex app server
//! (`codex-native.ts`), which has no Rust port, so an image stage fails with
//! `native_image_unavailable`, as Electron does when Codex reports no image support.

use super::application::{self, AttemptIds};
use super::storage::{
    ASSET_SLOT, GENERATION_JOB, GENERATION_STAGE, LESSON, LESSON_REVISION, MAP, MAP_REVISION, Row,
    STAGE_ATTEMPT, fail, find_one, map_group_asset_source, str_of,
};
use super::{assets, canonical, contract, jobs};
use crate::backend::Connected;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

/// `splitNarrationText`'s chunk size; the local server takes at most 4096 characters.
const MAX_NARRATION_CHARACTERS: usize = 3_800;

struct Source {
    slot: Row,
    narration: Option<String>,
}

fn check(cancel: &CancellationToken) -> Result<(), String> {
    if cancel.is_cancelled() {
        fail("native_cancelled")
    } else {
        Ok(())
    }
}

fn find<'a>(list: &'a Value, id: &Value) -> Option<&'a Value> {
    list.as_array()?.iter().find(|item| item["id"] == *id)
}

/// `readSource`: the attempt still owns the stage and the slot still matches its source.
async fn read_source(
    c: &Connected,
    ids: &AttemptIds,
    cancel: &CancellationToken,
) -> Result<Source, String> {
    check(cancel)?;
    c.learning
        .write(&c.db, async |conn| {
            let job = find_one(conn, c, &GENERATION_JOB, &[("id", json!(ids.job_id))]).await?;
            let filters = [("id", json!(ids.stage_id)), ("jobId", json!(ids.job_id))];
            let stage = find_one(conn, c, &GENERATION_STAGE, &filters).await?;
            let filters = [
                ("id", json!(ids.attempt_id)),
                ("stageId", json!(ids.stage_id)),
            ];
            let attempt = find_one(conn, c, &STAGE_ATTEMPT, &filters).await?;
            check(cancel)?;
            let (Some(job), Some(stage), Some(attempt)) = (job, stage, attempt) else {
                return fail("learning_not_found");
            };
            if job["revisionId"] != ids.revision_id.as_str() {
                return fail("learning_candidate_scope_mismatch");
            }
            if str_of(&job, "state") == Some("cancelled") {
                return fail("learning_job_cancelled");
            }
            if stage["expectedRevisionId"] != job["revisionId"] || stage["slotId"].is_null() {
                return fail("learning_candidate_scope_mismatch");
            }
            if stage["activeAttemptId"] != attempt["id"]
                || str_of(&stage, "state") != Some("running")
                || str_of(&attempt, "state") != Some("running")
            {
                return fail("learning_attempt_stale");
            }
            if !jobs::lease_live(c, &attempt) {
                return fail("learning_lease_expired");
            }
            let kind = str_of(&stage, "kind").unwrap_or_default();
            if kind != "image" && kind != "audio" {
                return fail("learning_native_asset_required");
            }
            let map = job["resourceType"] == "map";
            let (model, revision_model, owner, slot_owner) = if map {
                (&MAP, &MAP_REVISION, "mapId", "mapRevisionId")
            } else {
                (&LESSON, &LESSON_REVISION, "lessonId", "lessonRevisionId")
            };
            let resource = find_one(conn, c, model, &[("id", job["resourceId"].clone())]).await?;
            if resource.is_none_or(|resource| resource["activeRevisionId"] != job["revisionId"]) {
                return fail("learning_revision_conflict");
            }
            let filters = [
                ("id", job["revisionId"].clone()),
                (owner, job["resourceId"].clone()),
            ];
            let revision = find_one(conn, c, revision_model, &filters).await?;
            let Some(revision) = revision.filter(|revision| revision["status"] == "ready") else {
                return fail("learning_revision_conflict");
            };
            let content = &revision["content"];
            let shaped = if map {
                contract::mindmap_graph(content)
            } else {
                contract::lesson_draft(content)
            };
            if !shaped {
                return fail("learning_slot_mismatch");
            }
            let filters = [
                ("id", stage["slotId"].clone()),
                (slot_owner, job["revisionId"].clone()),
            ];
            let other_owner = if map {
                "lessonRevisionId"
            } else {
                "mapRevisionId"
            };
            let slot = find_one(conn, c, &ASSET_SLOT, &filters).await?;
            let Some(slot) = slot.filter(|slot| {
                slot["kind"] == kind && slot["kind"] == stage["kind"] && slot[other_owner].is_null()
            }) else {
                return fail("learning_slot_mismatch");
            };
            let hash_matches = |source: &Value| {
                canonical::payload_hash(source).is_ok_and(|hash| slot["sourceHash"] == hash)
            };
            let source_id = &slot["sourceId"];
            let narration = match (map, kind, str_of(&slot, "sourceType").unwrap_or_default()) {
                (true, "audio", "node") => {
                    let node = find(&content["nodes"], source_id).filter(|node| hash_matches(node));
                    let Some(node) = node else {
                        return fail("learning_slot_mismatch");
                    };
                    let (term, example) = (node["term"].as_str(), node["example"].as_str());
                    Some(format!(
                        "{}. {}",
                        term.unwrap_or_default(),
                        example.unwrap_or_default()
                    ))
                }
                (true, "image", "group") => {
                    let group = find(&content["studyGroups"], source_id);
                    let fits = group.is_some_and(|group| {
                        !group["illustration"].is_null()
                            && hash_matches(&map_group_asset_source(content, group))
                    });
                    if !fits {
                        return fail("learning_slot_mismatch");
                    }
                    None
                }
                (false, "image", "scene") => {
                    if find(&content["scenes"], source_id).is_none_or(|scene| !hash_matches(scene))
                    {
                        return fail("learning_slot_mismatch");
                    }
                    None
                }
                (false, "audio", "section") => {
                    let section = find(&content["sections"], source_id)
                        .filter(|section| hash_matches(section));
                    let Some(section) = section else {
                        return fail("learning_slot_mismatch");
                    };
                    Some(section["text"].as_str().unwrap_or_default().to_string())
                }
                _ => return fail("learning_slot_mismatch"),
            };
            Ok(Source { slot, narration })
        })
        .await
}

/// The learning speech provider of `createConfiguredLearningSpeechProvider`: the saved
/// `tts_config` on the local server. Azure is dropped (ADR-004) and the OpenAI engine is
/// not ported, so both read as not configured.
async fn speech(c: &Connected) -> Result<(String, String, String), String> {
    let config = crate::commands::user_settings::get(c, "tts_config")
        .await
        .unwrap_or(Value::Null);
    let text = |field: &str| {
        config[field]
            .as_str()
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    let (model, voice) = (text("model"), text("voice"));
    if text("engine").to_lowercase() != "local_server" || model.is_empty() || voice.is_empty() {
        return fail("speech_not_configured");
    }
    let base_url = Some(text("baseUrl"))
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| crate::tts::DEFAULT_BASE_URL.to_string());
    Ok((base_url, model, voice))
}

/// `runNativeAssetStage`.
pub async fn run(
    c: &Connected,
    ids: &AttemptIds,
    cancel: &CancellationToken,
) -> Result<(), String> {
    c.learning.assert_open()?;
    let source = read_source(c, ids, cancel).await?;
    let Some(text) = source.narration else {
        return fail("native_image_unavailable");
    };
    let (base_url, model, voice) = speech(c).await?;
    // shortcut: Electron splits longer narration and merges the parts with ffmpeg
    // (`narration-chunks.ts`); port that when a section this long shows up.
    if text.chars().count() > MAX_NARRATION_CHARACTERS {
        return fail("speech_failed");
    }
    check(cancel)?;
    let synthesis = tokio::select! {
        result = crate::tts::synthesize_local(&base_url, &model, &voice, &text, None) => {
            result.map_err(|error| error.code.to_string())?
        }
        () = cancel.cancelled() => return fail("native_cancelled"),
    };
    let root = c.learning.asset_root.clone();
    let asset_id = uuid::Uuid::new_v4().to_string();
    let id = asset_id.clone();
    let bytes = synthesis.bytes;
    let imported = tokio::task::spawn_blocking(move || assets::import_audio(&root, &id, &bytes))
        .await
        .map_err(|error| error.to_string())??;
    let published = publish(
        c,
        ids,
        &source.slot,
        &imported,
        synthesis.engine,
        &model,
        &voice,
        cancel,
    )
    .await;
    if published.is_err()
        && assets::remove(&c.learning.asset_root, &imported.relative_path).is_err()
    {
        return fail("learning_asset_cleanup_failed");
    }
    published
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site; the provenance fields"
)]
async fn publish(
    c: &Connected,
    ids: &AttemptIds,
    slot: &Row,
    imported: &assets::AssetMetadata,
    engine: &str,
    model: &str,
    voice: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    check(cancel)?;
    if imported.mime_type != "audio/mpeg" {
        return fail("invalid_audio");
    }
    let payload = json!({
        "assetId": imported.id, "slotId": slot["id"], "sourceId": slot["sourceId"],
        "sourceHash": slot["sourceHash"], "relativePath": imported.relative_path,
        "sha256": imported.sha256, "sizeBytes": imported.size_bytes,
        "mimeType": imported.mime_type, "durationMs": imported.duration_ms,
        "sourceType": slot["sourceType"],
    });
    let candidate = json!({
        "schemaVersion": 1, "kind": "audio", "jobId": ids.job_id, "stageId": ids.stage_id,
        "attemptId": ids.attempt_id, "expectedRevisionId": ids.revision_id,
        "payloadHash": canonical::payload_hash(&payload)?, "payload": payload,
    });
    let asset = json!({
        "id": imported.id, "profileId": c.profile_id, "slotId": slot["id"],
        "relativePath": imported.relative_path, "kind": "audio", "mimeType": imported.mime_type,
        "sha256": imported.sha256, "sizeBytes": imported.size_bytes, "width": null,
        "height": null, "durationMs": imported.duration_ms,
        "provenance": {
            "provider": engine, "channel": "speech", "engine": engine, "model": model,
            "voice": voice, "jobId": ids.job_id, "stageId": ids.stage_id,
            "attemptId": ids.attempt_id,
        },
    });
    jobs::commit(c, &candidate, async |conn| {
        check(cancel)?;
        application::publish_asset(
            conn,
            c,
            &slot["id"],
            &slot["sourceId"],
            &slot["sourceHash"],
            asset,
        )
        .await
    })
    .await
    .map(drop)
}
