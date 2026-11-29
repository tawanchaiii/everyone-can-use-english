//! `LearningApplication` (`src/main/learning/service.ts`): the read and submit boundary shared
//! by the scoped `enjoy.*` MCP tools and the trusted in-process providers (Azure). A
//! candidate passes the same contract validator either way and commits through
//! [`jobs::commit`]; an invalid one is stored on the draft revision and counted.

use super::storage::{
    ASSET_SLOT, GENERATED_ASSET, GENERATION_JOB, GENERATION_STAGE, LESSON, LESSON_REVISION, MAP,
    MAP_REVISION, Row, STAGE_ATTEMPT, fail, find_one, new_id, str_of, to_row, update,
};
use super::{canonical, contract, jobs};
use crate::acp::mcp::{
    Candidate, CandidateKind, CapabilityRegistry, Grant, LearningMcpApplication,
};
use crate::backend::Connected;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::{Arc, Weak};
use turso::Connection;

const MAX_INVALID_SUBMISSIONS: i64 = 3;

/// The attempt a caller speaks for: a grant's identity, or a trusted provider's.
#[derive(Clone, Debug)]
pub struct AttemptIds {
    pub job_id: String,
    pub stage_id: String,
    pub attempt_id: String,
    pub revision_id: String,
}

impl AttemptIds {
    fn of(grant: &Grant) -> Self {
        let id = &grant.identity;
        Self {
            job_id: id.job_id.clone(),
            stage_id: id.stage_id.clone(),
            attempt_id: id.attempt_id.clone(),
            revision_id: id.revision_id.clone(),
        }
    }
}

fn assert_grant(c: &Connected, grant: &Grant) -> Result<(), String> {
    c.learning.assert_open()?;
    if grant.identity.profile_id != c.profile_id || grant.identity.connection_id != c.connection_id
    {
        return fail("capability_denied");
    }
    Ok(())
}

/// `readActiveAttempt`: job, stage and attempt while the attempt is the running one with a
/// live lease of this connection and the revision is still the resource's active one.
pub async fn read_active_attempt(
    conn: &Connection,
    c: &Connected,
    ids: &AttemptIds,
) -> Result<(Row, Row, Row), String> {
    c.learning.assert_open()?;
    let job = find_one(
        conn,
        c,
        &GENERATION_JOB,
        &[
            ("id", json!(ids.job_id)),
            ("revisionId", json!(ids.revision_id)),
        ],
    )
    .await?;
    let stage = find_one(
        conn,
        c,
        &GENERATION_STAGE,
        &[
            ("id", json!(ids.stage_id)),
            ("jobId", json!(ids.job_id)),
            ("expectedRevisionId", json!(ids.revision_id)),
            ("activeAttemptId", json!(ids.attempt_id)),
        ],
    )
    .await?;
    let attempt = find_one(
        conn,
        c,
        &STAGE_ATTEMPT,
        &[
            ("id", json!(ids.attempt_id)),
            ("stageId", json!(ids.stage_id)),
        ],
    )
    .await?;
    let (Some(job), Some(stage), Some(attempt)) = (job, stage, attempt) else {
        return fail("learning_not_found");
    };
    if str_of(&job, "state") == Some("cancelled") {
        return fail("learning_job_cancelled");
    }
    if str_of(&stage, "state") != Some("running") || str_of(&attempt, "state") != Some("running") {
        return fail("learning_attempt_stale");
    }
    if !jobs::lease_live(c, &attempt) {
        return fail("learning_lease_expired");
    }
    let model = if job["resourceType"] == "lesson" {
        &LESSON
    } else {
        &MAP
    };
    let resource = find_one(conn, c, model, &[("id", job["resourceId"].clone())]).await?;
    if resource.is_none_or(|resource| resource["activeRevisionId"] != json!(ids.revision_id)) {
        return fail("learning_revision_conflict");
    }
    Ok((job, stage, attempt))
}

/// `getJobContext`.
pub async fn job_context(c: &Connected, ids: &AttemptIds) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let (job, stage, _) = read_active_attempt(conn, c, ids).await?;
            let mut context = json!({
                "jobId": job["id"], "stageId": stage["id"], "attemptId": ids.attempt_id,
                "revisionId": job["revisionId"], "kind": stage["kind"],
            });
            let revision_filter = |owner: &'static str| {
                [
                    ("id", job["revisionId"].clone()),
                    (owner, job["resourceId"].clone()),
                ]
            };
            if job["resourceType"] == "lesson" {
                let Some(revision) =
                    find_one(conn, c, &LESSON_REVISION, &revision_filter("lessonId")).await?
                else {
                    return fail("learning_not_found");
                };
                let brief = &revision["brief"];
                let mut source = Value::Null;
                if !stage["slotId"].is_null() {
                    let filters = [
                        ("id", stage["slotId"].clone()),
                        ("lessonRevisionId", job["revisionId"].clone()),
                    ];
                    let Some(slot) = find_one(conn, c, &ASSET_SLOT, &filters).await? else {
                        return fail("learning_slot_mismatch");
                    };
                    let list = if slot["sourceType"] == "scene" {
                        "scenes"
                    } else {
                        "sections"
                    };
                    source = revision["content"][list]
                        .as_array()
                        .and_then(|items| items.iter().find(|item| item["id"] == slot["sourceId"]))
                        .cloned()
                        .unwrap_or(Value::Null);
                }
                context["brief"] = brief.clone();
                context["source"] = source;
                context["rubric"] = contract::rubric_json(
                    brief["level"].as_str().unwrap_or_default(),
                    brief["length"].as_str().unwrap_or_default(),
                );
                return Ok(context);
            }
            let Some(map) = find_one(conn, c, &MAP, &[("id", job["resourceId"].clone())]).await?
            else {
                return fail("learning_not_found");
            };
            let Some(revision) =
                find_one(conn, c, &MAP_REVISION, &revision_filter("mapId")).await?
            else {
                return fail("learning_not_found");
            };
            let linked = if map["lessonRevisionId"].is_null() {
                None
            } else {
                let filters = [("id", map["lessonRevisionId"].clone())];
                find_one(conn, c, &LESSON_REVISION, &filters).await?
            };
            let brief = &revision["brief"];
            context["title"] = map["title"].clone();
            context["brief"] = brief.clone();
            context["graph"] = revision["content"].clone();
            context["rubric"] =
                contract::rubric_json(brief["level"].as_str().unwrap_or_default(), "short");
            context["lesson"] = linked.map_or(Value::Null, |lesson| {
                json!({"revisionId": lesson["id"], "brief": lesson["brief"], "content": lesson["content"]})
            });
            Ok(context)
        })
        .await
}

/// `getLessonRevision`.
pub async fn lesson_revision(c: &Connected, ids: &AttemptIds) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let (job, _, _) = read_active_attempt(conn, c, ids).await?;
            if job["resourceType"] != "lesson" {
                return fail("learning_not_found");
            }
            let filters = [
                ("id", job["revisionId"].clone()),
                ("lessonId", job["resourceId"].clone()),
            ];
            let Some(revision) = find_one(conn, c, &LESSON_REVISION, &filters).await? else {
                return fail("learning_not_found");
            };
            Ok(json!({
                "id": revision["id"], "number": revision["number"], "brief": revision["brief"],
                "content": revision["content"], "status": revision["status"],
            }))
        })
        .await
}

/// `getJobStatus`.
pub async fn job_status(c: &Connected, ids: &AttemptIds) -> Result<Value, String> {
    let state = jobs::get(c, &json!(ids.job_id)).await?;
    let stages = state["stages"].as_array().cloned().unwrap_or_default();
    let current = stages.iter().any(|stage| {
        stage["id"] == ids.stage_id.as_str() && stage["activeAttemptId"] == ids.attempt_id.as_str()
    });
    if state["job"]["revisionId"] != ids.revision_id.as_str() || !current {
        return fail("learning_attempt_stale");
    }
    let stages: Vec<Value> = stages
        .iter()
        .map(|stage| json!({"id": stage["id"], "kind": stage["kind"], "state": stage["state"]}))
        .collect();
    Ok(json!({"jobId": state["job"]["id"], "state": state["job"]["state"], "stages": stages}))
}

fn kind_name(kind: CandidateKind) -> &'static str {
    match kind {
        CandidateKind::Text => "text",
        CandidateKind::Map => "map",
        CandidateKind::Exercises => "exercises",
    }
}

fn issues_json(issues: &[contract::Issue]) -> Value {
    serde_json::to_value(issues).unwrap_or_else(|_| json!([]))
}

enum Checked {
    Rejected(Value),
    Valid(Value, Vec<contract::Issue>),
}

/// `submitCandidate`: `{ accepted: false, issues }` for a candidate the validator rejects,
/// `{ accepted: true, revisionId, warnings }` once it is committed.
pub async fn submit(
    c: &Connected,
    ids: &AttemptIds,
    candidate: Candidate,
) -> Result<Value, String> {
    c.learning.assert_open()?;
    if candidate.job_id != ids.job_id
        || candidate.stage_id != ids.stage_id
        || candidate.attempt_id != ids.attempt_id
        || candidate.expected_revision_id != ids.revision_id
    {
        return fail("learning_candidate_scope_mismatch");
    }
    let kind = kind_name(candidate.kind);
    // Validation may persist a rejected draft, but cannot advance a stage or publish assets.
    let checked = c
        .learning
        .write(&c.db, async |conn| {
            let (job, stage, mut attempt) = read_active_attempt(conn, c, ids).await?;
            if stage["kind"] != kind {
                return fail("learning_candidate_scope_mismatch");
            }
            let mut metadata = attempt["metadata"].clone();
            let invalid = metadata["invalidSubmissions"].as_i64().unwrap_or(0);
            if invalid >= MAX_INVALID_SUBMISSIONS {
                return fail("learning_validation_exhausted");
            }
            let owner = if kind == "map" { "mapId" } else { "lessonId" };
            if (kind == "map") != (job["resourceType"] == "map") {
                return fail("learning_candidate_scope_mismatch");
            }
            let model = if kind == "map" {
                &MAP_REVISION
            } else {
                &LESSON_REVISION
            };
            let filters = [
                ("id", job["revisionId"].clone()),
                (owner, job["resourceId"].clone()),
            ];
            let Some(mut revision) = find_one(conn, c, model, &filters).await? else {
                return fail("learning_not_found");
            };
            if revision["status"] == "ready" {
                return fail("learning_revision_immutable");
            }
            let payload = if kind == "exercises" {
                let mut content = revision["content"].clone();
                if let Value::Object(map) = &mut content {
                    map.insert("exercises".into(), candidate.payload["exercises"].clone());
                }
                content
            } else {
                candidate.payload.clone()
            };
            let (issues, warnings) = if kind == "map" {
                let issues = contract::validate_generated_mindmap_graph(&payload, &revision["brief"]);
                (issues, Vec::new())
            } else {
                let evaluation = contract::evaluate_lesson_draft(&payload, &revision["brief"]);
                (evaluation.issues, evaluation.warnings)
            };
            if !issues.is_empty() {
                metadata["invalidSubmissions"] = json!(invalid + 1);
                let changes = to_row(json!({ "metadata": metadata }));
                update(conn, &STAGE_ATTEMPT, &mut attempt, changes).await?;
                let provenance = json!({
                    "provider": attempt["provider"], "attemptId": attempt["id"], "outcome": "invalid",
                });
                let changes = if kind == "map" {
                    let mut provenance = provenance;
                    provenance["issues"] = issues_json(&issues);
                    json!({ "content": payload, "provenance": provenance })
                } else {
                    json!({ "content": payload, "validation": issues_json(&issues), "provenance": provenance })
                };
                update(conn, model, &mut revision, to_row(changes)).await?;
                return Ok(Checked::Rejected(issues_json(&issues)));
            }
            Ok(Checked::Valid(payload, warnings))
        })
        .await?;
    let (content, warnings) = match checked {
        Checked::Rejected(issues) => return Ok(json!({"accepted": false, "issues": issues})),
        Checked::Valid(content, warnings) => (content, issues_json(&warnings)),
    };
    let payload_hash = canonical::payload_hash(&candidate.payload)?;
    let envelope = json!({
        "kind": kind, "schemaVersion": 1, "jobId": ids.job_id, "stageId": ids.stage_id,
        "attemptId": ids.attempt_id, "expectedRevisionId": ids.revision_id,
        "payloadHash": payload_hash, "payload": candidate.payload,
    });
    jobs::commit(c, &envelope, async |conn| {
        let (job, _, attempt) = read_active_attempt(conn, c, ids).await?;
        let provenance = json!({
            "provider": attempt["provider"], "jobId": job["id"], "attemptId": attempt["id"],
            "payloadHash": payload_hash, "createdAt": crate::commands::sequelize::now_iso(),
        });
        let (model, owner) = if kind == "map" {
            (&MAP_REVISION, "mapId")
        } else {
            (&LESSON_REVISION, "lessonId")
        };
        let filters = [
            ("id", job["revisionId"].clone()),
            (owner, job["resourceId"].clone()),
        ];
        let Some(mut revision) = find_one(conn, c, model, &filters).await? else {
            return fail("learning_revision_immutable");
        };
        if revision["status"] == "ready" {
            return fail("learning_revision_immutable");
        }
        let brief = revision["brief"].clone();
        if kind == "map" {
            // Model assertions do not become independent dictionary verification.
            let mut graph = content.clone();
            for list in ["nodes", "edges"] {
                for item in graph[list].as_array_mut().into_iter().flatten() {
                    item["evidence"] = json!({"status": "unverified"});
                }
            }
            let changes = json!({ "content": graph, "status": "ready", "provenance": provenance });
            update(conn, model, &mut revision, to_row(changes)).await?;
            return create_map_asset_stages(conn, c, &job["id"], &revision["id"], &brief, &graph)
                .await;
        }
        let changes = json!({
            "content": content, "status": "ready", "validation": warnings,
            "provenance": provenance, "sourceHash": canonical::payload_hash(&content)?,
        });
        update(conn, model, &mut revision, to_row(changes)).await?;
        if let Some(mut lesson) =
            find_one(conn, c, &LESSON, &[("id", job["resourceId"].clone())]).await?
        {
            let changes = to_row(json!({ "title": content["title"] }));
            update(conn, &LESSON, &mut lesson, changes).await?;
        }
        create_lesson_asset_stages(conn, c, &job["id"], &revision["id"], &brief, &content).await
    })
    .await?;
    Ok(json!({"accepted": true, "revisionId": ids.revision_id, "warnings": warnings}))
}

/// `submitTrustedCandidate`: an in-process provider's answer through the same validator.
pub async fn submit_trusted(
    c: &Connected,
    ids: &AttemptIds,
    kind: CandidateKind,
    payload: Value,
) -> Result<Value, String> {
    let candidate = Candidate {
        kind,
        job_id: ids.job_id.clone(),
        stage_id: ids.stage_id.clone(),
        attempt_id: ids.attempt_id.clone(),
        expected_revision_id: ids.revision_id.clone(),
        payload_hash: canonical::payload_hash(&payload)?,
        payload,
    };
    submit(c, ids, candidate).await
}

/// `createLessonAssetStages`: one image slot per scene and, with `brief.audio`, one narration
/// slot per section, each with its queued stage.
async fn create_lesson_asset_stages(
    conn: &Connection,
    c: &Connected,
    job_id: &Value,
    revision_id: &Value,
    brief: &Value,
    content: &Value,
) -> Result<(), String> {
    let mut sources: Vec<(&str, &str, &Value)> = Vec::new();
    for scene in content["scenes"].as_array().into_iter().flatten() {
        sources.push(("scene", "image", scene));
    }
    if brief["audio"] == true {
        for section in content["sections"].as_array().into_iter().flatten() {
            sources.push(("section", "audio", section));
        }
    }
    for (source_type, kind, source) in sources {
        let source_hash = canonical::payload_hash(source)?;
        let source_id = source["id"].as_str().unwrap_or_default();
        let slot_key = format!(
            "{}:{kind}:{source_id}",
            revision_id.as_str().unwrap_or_default()
        );
        create_slot_stage(
            conn,
            c,
            job_id,
            json!({
                "lessonRevisionId": revision_id, "mapRevisionId": null, "sourceType": source_type,
                "sourceId": source_id, "kind": kind, "sourceHash": source_hash, "slotKey": slot_key,
            }),
        )
        .await?;
    }
    Ok(())
}

/// `createMapAssetStages`: with `brief.illustrations`, one image slot per illustrated group.
async fn create_map_asset_stages(
    conn: &Connection,
    c: &Connected,
    job_id: &Value,
    revision_id: &Value,
    brief: &Value,
    graph: &Value,
) -> Result<(), String> {
    if brief["illustrations"] != true {
        return Ok(());
    }
    for group in graph["studyGroups"].as_array().into_iter().flatten() {
        if group.get("illustration").is_none_or(Value::is_null) {
            continue;
        }
        let source = super::storage::map_group_asset_source(graph, group);
        let source_id = group["id"].as_str().unwrap_or_default();
        let slot_key = format!(
            "{}:image:{source_id}",
            revision_id.as_str().unwrap_or_default()
        );
        create_slot_stage(
            conn,
            c,
            job_id,
            json!({
                "lessonRevisionId": null, "mapRevisionId": revision_id, "sourceType": "group",
                "sourceId": source_id, "kind": "image",
                "sourceHash": canonical::payload_hash(&source)?, "slotKey": slot_key,
            }),
        )
        .await?;
    }
    Ok(())
}

async fn create_slot_stage(
    conn: &Connection,
    c: &Connected,
    job_id: &Value,
    mut slot: Value,
) -> Result<(), String> {
    let slot_id = new_id();
    slot["id"] = slot_id.clone();
    slot["profileId"] = json!(c.profile_id);
    let revision_id = if slot["lessonRevisionId"].is_null() {
        slot["mapRevisionId"].clone()
    } else {
        slot["lessonRevisionId"].clone()
    };
    let key = format!(
        "{}.{}",
        slot["kind"].as_str().unwrap_or_default(),
        slot["sourceId"].as_str().unwrap_or_default()
    );
    let kind = slot["kind"].clone();
    super::storage::create(conn, &ASSET_SLOT, to_row(slot)).await?;
    let stage = json!({
        "id": new_id(), "profileId": c.profile_id, "jobId": job_id, "key": key, "kind": kind,
        "slotId": slot_id, "state": "queued", "activeAttemptId": null,
        "expectedRevisionId": revision_id,
    });
    super::storage::create(conn, &GENERATION_STAGE, to_row(stage)).await?;
    Ok(())
}

/// Publishes one generated asset in the commit transaction: the slot still describes the
/// same source, the asset row exists, and the slot selects it.
pub async fn publish_asset(
    conn: &Connection,
    c: &Connected,
    slot_id: &Value,
    source_id: &Value,
    source_hash: &Value,
    asset: Value,
) -> Result<(), String> {
    let Some(mut slot) = find_one(conn, c, &ASSET_SLOT, &[("id", slot_id.clone())]).await? else {
        return fail("learning_slot_mismatch");
    };
    if slot["sourceId"] != *source_id
        || slot["sourceHash"] != *source_hash
        || slot["kind"] != asset["kind"]
    {
        return fail("learning_slot_mismatch");
    }
    let asset_id = asset["id"].clone();
    super::storage::create(conn, &GENERATED_ASSET, to_row(asset)).await?;
    let changes = to_row(json!({ "selectedAssetId": asset_id }));
    update(conn, &ASSET_SLOT, &mut slot, changes).await
}

/// The MCP tools' view of the application. It holds the connection weakly: the runtime owns
/// the server, and a closed profile answers `learning_service_closed`.
pub struct McpApplication {
    pub connected: Weak<Connected>,
    pub registry: Arc<CapabilityRegistry>,
}

impl McpApplication {
    fn run<'a, F>(
        &'a self,
        grant: &Grant,
        action: impl FnOnce(Arc<Connected>, AttemptIds) -> F + Send + 'a,
    ) -> BoxFuture<'a, Result<Value, String>>
    where
        F: std::future::Future<Output = Result<Value, String>> + Send + 'a,
    {
        let grant = grant.clone();
        let connected = self.connected.upgrade();
        Box::pin(async move {
            let c = connected.ok_or_else(|| "learning_service_closed".to_string())?;
            assert_grant(&c, &grant)?;
            action(c, AttemptIds::of(&grant)).await
        })
    }
}

impl LearningMcpApplication for McpApplication {
    fn get_job_context(&self, grant: &Grant) -> BoxFuture<'_, Result<Value, String>> {
        self.run(grant, async |c, ids| job_context(&c, &ids).await)
    }

    fn get_lesson_revision(&self, grant: &Grant) -> BoxFuture<'_, Result<Value, String>> {
        self.run(grant, async |c, ids| lesson_revision(&c, &ids).await)
    }

    fn get_job_status(&self, grant: &Grant) -> BoxFuture<'_, Result<Value, String>> {
        self.run(grant, async |c, ids| job_status(&c, &ids).await)
    }

    fn submit_candidate(
        &self,
        grant: &Grant,
        candidate: Candidate,
    ) -> BoxFuture<'_, Result<Value, String>> {
        let registry = self.registry.clone();
        self.run(grant, async move |c, ids| {
            let answer = submit(&c, &ids, candidate).await?;
            // The host releases the socket only after this tool response and the agent's turn.
            if answer["accepted"] == true {
                registry.revoke_attempt(&ids.attempt_id);
            }
            Ok(answer)
        })
    }
}
