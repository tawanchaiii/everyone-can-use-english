//! `LearningJobs` (`src/main/learning/job-runner.ts`): jobs, stages and attempts with their
//! leases and terminal states. Provider calls live outside these transactions.

use super::storage::{
    ASSET_SLOT, GENERATION_JOB, GENERATION_STAGE, LESSON, LESSON_REVISION, MAP, MAP_REVISION, Row,
    STAGE_ATTEMPT, fail, find_all, find_one, ids, new_id, scoped, str_of, to_row, update,
    update_where,
};
use crate::backend::Connected;
use crate::commands::sequelize::now_iso;
use serde_json::{Value, json};
use turso::Connection;

/// `jobs.get`: the job, its stages and their attempts.
pub async fn get(c: &Connected, job_id: &Value) -> Result<Value, String> {
    c.learning
        .write(&c.db, async |conn| {
            let Some(job) = find_one(conn, c, &GENERATION_JOB, &[("id", job_id.clone())]).await?
            else {
                return fail("learning_not_found");
            };
            let stages = find_all(
                conn,
                c,
                &GENERATION_STAGE,
                &[("jobId", job_id.clone())],
                &[("createdAt", "ASC"), ("key", "ASC")],
            )
            .await?;
            let stage_ids = ids(&stages);
            let attempts = if stage_ids.is_empty() {
                Vec::new()
            } else {
                let in_stages = [("stageId", Value::Array(stage_ids))];
                find_all(conn, c, &STAGE_ATTEMPT, &in_stages, &[("ordinal", "ASC")]).await?
            };
            Ok(json!({ "job": job, "stages": stages, "attempts": attempts }))
        })
        .await
}

/// `jobs.cancel`: the attempts that were active, as they were before cancelling.
pub async fn cancel(c: &Connected, job_id: &Value) -> Result<Vec<Row>, String> {
    c.learning
        .write(&c.db, async |conn| {
            let Some(mut job) =
                find_one(conn, c, &GENERATION_JOB, &[("id", job_id.clone())]).await?
            else {
                return fail("learning_not_found");
            };
            if str_of(&job, "state") == Some("completed") {
                return Ok(Vec::new());
            }
            let mut stages = scoped(c, &GENERATION_STAGE, &[("jobId", job_id.clone())])?;
            stages.clauses.push("`state` != 'completed'".into());
            let stages: Vec<Row> = stages
                .all(conn, &GENERATION_STAGE)
                .await?
                .iter()
                .map(|stage| GENERATION_STAGE.to_json(stage))
                .collect();
            let active: Vec<Value> = stages
                .iter()
                .filter_map(|stage| str_of(stage, "activeAttemptId").filter(|id| !id.is_empty()))
                .map(|id| json!(id))
                .collect();
            let attempts = if active.is_empty() {
                Vec::new()
            } else {
                find_all(
                    conn,
                    c,
                    &STAGE_ATTEMPT,
                    &[("id", Value::Array(active))],
                    &[],
                )
                .await?
            };
            let stage_ids = ids(&stages);
            if !stage_ids.is_empty() {
                let running = scoped(
                    c,
                    &STAGE_ATTEMPT,
                    &[
                        ("stageId", Value::Array(stage_ids)),
                        ("state", json!("running")),
                    ],
                )?;
                let changes = to_row(json!({ "state": "cancelled", "finishedAt": now_iso() }));
                update_where(conn, &STAGE_ATTEMPT, running, &changes).await?;
            }
            for mut stage in stages {
                let changes = to_row(json!({ "state": "cancelled" }));
                update(conn, &GENERATION_STAGE, &mut stage, changes).await?;
            }
            update(
                conn,
                &GENERATION_JOB,
                &mut job,
                to_row(json!({ "state": "cancelled" })),
            )
            .await?;
            Ok(attempts)
        })
        .await
}

/// `recoverInterrupted`: queued, running and partial jobs whose stages were still in flight.
pub async fn recover_interrupted(c: &Connected) -> Result<(), String> {
    c.learning
        .write(&c.db, async |conn| {
            let states = json!(["running", "queued", "partial"]);
            let jobs = find_all(conn, c, &GENERATION_JOB, &[("state", states)], &[]).await?;
            for mut job in jobs {
                let in_flight = json!(["running", "queued", "cancelling", "reconciling"]);
                let filters = [("jobId", job["id"].clone()), ("state", in_flight)];
                let stages = find_all(conn, c, &GENERATION_STAGE, &filters, &[]).await?;
                if stages.is_empty() {
                    continue;
                }
                let running = scoped(
                    c,
                    &STAGE_ATTEMPT,
                    &[
                        ("stageId", Value::Array(ids(&stages))),
                        ("state", json!("running")),
                    ],
                )?;
                let changes = to_row(json!({
                    "state": "interrupted", "errorCode": "app_interrupted", "finishedAt": now_iso(),
                }));
                update_where(conn, &STAGE_ATTEMPT, running, &changes).await?;
                for mut stage in stages {
                    let changes = to_row(json!({ "state": "interrupted" }));
                    update(conn, &GENERATION_STAGE, &mut stage, changes).await?;
                }
                update(
                    conn,
                    &GENERATION_JOB,
                    &mut job,
                    to_row(json!({ "state": "interrupted" })),
                )
                .await?;
            }
            Ok(())
        })
        .await
}

/// `lookupStage`: the stage and its job, both required.
async fn lookup_stage(
    conn: &Connection,
    c: &Connected,
    stage_id: &Value,
) -> Result<(Row, Row), String> {
    if !super::contract::is_resource_id(stage_id) {
        return fail("learning_request_failed");
    }
    let Some(stage) = find_one(conn, c, &GENERATION_STAGE, &[("id", stage_id.clone())]).await?
    else {
        return fail("learning_not_found");
    };
    let Some(job) = find_one(conn, c, &GENERATION_JOB, &[("id", stage["jobId"].clone())]).await?
    else {
        return fail("learning_not_found");
    };
    Ok((stage, job))
}

/// `expireLeases`: running attempts this connection does not hold a live lease on.
pub async fn expire_leases(c: &Connected) -> Result<Vec<String>, String> {
    c.learning
        .write(&c.db, async |conn| {
            let running = [("state", json!("running"))];
            let attempts = find_all(conn, c, &STAGE_ATTEMPT, &running, &[]).await?;
            let now = chrono::Utc::now().timestamp_millis() as f64;
            let mut expired = Vec::new();
            for mut attempt in attempts {
                let lease = &attempt["metadata"];
                let owned = lease["ownerConnectionId"].as_str() == Some(c.connection_id.as_str());
                if owned && lease["leaseExpiresAt"].as_f64().is_some_and(|at| at > now) {
                    continue;
                }
                let (mut stage, mut job) = lookup_stage(conn, c, &attempt["stageId"]).await?;
                if stage["activeAttemptId"] != attempt["id"]
                    || str_of(&stage, "state") != Some("running")
                {
                    continue;
                }
                let changes = to_row(json!({
                    "state": "interrupted", "errorCode": "lease_expired", "finishedAt": now_iso(),
                }));
                update(conn, &STAGE_ATTEMPT, &mut attempt, changes).await?;
                let changes = to_row(json!({ "state": "awaiting_retry" }));
                update(conn, &GENERATION_STAGE, &mut stage, changes).await?;
                update(
                    conn,
                    &GENERATION_JOB,
                    &mut job,
                    to_row(json!({ "state": "interrupted" })),
                )
                .await?;
                expired.extend(str_of(&attempt, "id").map(str::to_string));
            }
            Ok(expired)
        })
        .await
}

const ACTIVE_JOB_STATES: [&str; 4] = ["queued", "running", "partial", "interrupted"];
const RETRYABLE_STATES: [&str; 4] = ["queued", "failed", "interrupted", "awaiting_retry"];
const MAX_LEASE_MS: i64 = 900_000;

fn safe_key(key: &str) -> bool {
    (1..=128).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// One requested stage: `{ key, kind, slotId }`, `slot_id` a string or null.
pub struct NewStage {
    pub key: String,
    pub kind: &'static str,
    pub slot_id: Value,
}

/// `assertRevision`: the resource exists and `revision_id` is its active revision.
async fn assert_revision(conn: &Connection, c: &Connected, job: &Row) -> Result<(), String> {
    let (model, revision_model, owner) = if job["resourceType"] == "lesson" {
        (&LESSON, &LESSON_REVISION, "lessonId")
    } else {
        (&MAP, &MAP_REVISION, "mapId")
    };
    let Some(resource) = find_one(conn, c, model, &[("id", job["resourceId"].clone())]).await?
    else {
        return fail("learning_not_found");
    };
    if resource["activeRevisionId"] != job["revisionId"] {
        return fail("learning_revision_conflict");
    }
    let filters = [
        ("id", job["revisionId"].clone()),
        (owner, job["resourceId"].clone()),
    ];
    if find_one(conn, c, revision_model, &filters).await?.is_none() {
        return fail("learning_not_found");
    }
    Ok(())
}

/// `jobs.create`: an existing job of the same request key when it asked for the same stages.
pub async fn create(
    c: &Connected,
    target: &Row,
    request_key: &str,
    requested: &[NewStage],
) -> Result<(Row, Vec<Row>), String> {
    let is_id = super::contract::is_resource_id;
    if !is_id(&target["resourceId"]) || !is_id(&target["revisionId"]) {
        return fail("learning_request_failed");
    }
    let unique = requested
        .iter()
        .enumerate()
        .all(|(i, stage)| requested[..i].iter().all(|other| other.key != stage.key));
    if !safe_key(request_key)
        || requested.is_empty()
        || requested.len() > 64
        || !unique
        || !requested.iter().all(|stage| safe_key(&stage.key))
    {
        return fail("learning_job_invalid");
    }
    let revision_id = &target["revisionId"];
    c.learning
        .write(&c.db, async |conn| {
            let resource = [
                ("resourceType", target["resourceType"].clone()),
                ("resourceId", target["resourceId"].clone()),
            ];
            let mut keyed = resource.to_vec();
            keyed.push(("requestKey", json!(request_key)));
            if let Some(existing) = find_one(conn, c, &GENERATION_JOB, &keyed).await? {
                if existing["revisionId"] != *revision_id {
                    return fail("learning_request_conflict");
                }
                let filters = [("jobId", existing["id"].clone())];
                let stages = find_all(conn, c, &GENERATION_STAGE, &filters, &[]).await?;
                let recorded = existing["metadata"]["requestedStages"]
                    .as_array()
                    .cloned()
                    .unwrap_or_else(|| stages.iter().cloned().map(Value::Object).collect());
                let same = recorded.len() == requested.len()
                    && requested.iter().all(|wanted| {
                        recorded.iter().any(|stage| {
                            stage["key"] == wanted.key.as_str()
                                && stage["kind"] == wanted.kind
                                && stage.get("slotId").unwrap_or(&Value::Null) == &wanted.slot_id
                        })
                    });
                if !same {
                    return fail("learning_request_conflict");
                }
                return Ok((existing, stages));
            }
            assert_revision(conn, c, target).await?;
            let mut busy = resource.to_vec();
            busy.push(("state", json!(ACTIVE_JOB_STATES)));
            if find_one(conn, c, &GENERATION_JOB, &busy).await?.is_some() {
                return fail("learning_resource_busy");
            }
            let job_id = new_id();
            let requested_stages: Vec<Value> = requested
                .iter()
                .map(|stage| json!({"key": stage.key, "kind": stage.kind, "slotId": stage.slot_id}))
                .collect();
            let job = super::storage::create(
                conn,
                &GENERATION_JOB,
                to_row(json!({
                    "id": job_id, "profileId": c.profile_id,
                    "resourceType": target["resourceType"], "resourceId": target["resourceId"],
                    "revisionId": revision_id, "requestKey": request_key, "state": "queued",
                    "metadata": {"requestedStages": requested_stages},
                })),
            )
            .await?;
            let mut stages = Vec::new();
            for stage in requested {
                if matches!(stage.kind, "image" | "audio") == stage.slot_id.is_null() {
                    return fail("learning_slot_required");
                }
                if !stage.slot_id.is_null() {
                    if !is_id(&stage.slot_id) {
                        return fail("learning_request_failed");
                    }
                    let slot =
                        find_one(conn, c, &ASSET_SLOT, &[("id", stage.slot_id.clone())]).await?;
                    let fits = slot.is_some_and(|slot| {
                        let owner = if slot["lessonRevisionId"].is_null() {
                            &slot["mapRevisionId"]
                        } else {
                            &slot["lessonRevisionId"]
                        };
                        slot["kind"] == stage.kind && owner == revision_id
                    });
                    if !fits {
                        return fail("learning_slot_mismatch");
                    }
                }
                let row = to_row(json!({
                    "id": new_id(), "profileId": c.profile_id, "jobId": job_id,
                    "key": stage.key, "kind": stage.kind, "slotId": stage.slot_id,
                    "state": "queued", "activeAttemptId": null,
                    "expectedRevisionId": revision_id,
                }));
                stages.push(super::storage::create(conn, &GENERATION_STAGE, row).await?);
            }
            Ok((job, stages))
        })
        .await
}

/// `startAttempt` / `retryAttempt`: a new running attempt holding a lease of this connection.
pub async fn begin_attempt(
    c: &Connected,
    stage_id: &Value,
    provider: &str,
    explicit_retry: bool,
    lease_ms: i64,
) -> Result<Row, String> {
    let provider_ok = (1..=100).contains(&provider.len())
        && provider
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b));
    if !provider_ok {
        return fail("learning_provider_invalid");
    }
    if !(1..=MAX_LEASE_MS).contains(&lease_ms) {
        return fail("learning_lease_invalid");
    }
    c.learning
        .write(&c.db, async |conn| {
            let (mut stage, mut job) = lookup_stage(conn, c, stage_id).await?;
            let state = str_of(&stage, "state").unwrap_or_default();
            if str_of(&job, "state") == Some("cancelled") && !explicit_retry {
                return fail("learning_job_cancelled");
            }
            if !RETRYABLE_STATES.contains(&state) && !(explicit_retry && state == "cancelled") {
                return fail("learning_stage_busy");
            }
            assert_revision(conn, c, &job).await?;
            let mut others = scoped(
                c,
                &GENERATION_JOB,
                &[
                    ("resourceType", job["resourceType"].clone()),
                    ("resourceId", job["resourceId"].clone()),
                    ("state", json!(ACTIVE_JOB_STATES)),
                ],
            )?;
            others.clauses.push("`id` != ?".into());
            others
                .params
                .push(job["id"].as_str().unwrap_or_default().into());
            if others.first(conn, &GENERATION_JOB).await?.is_some() {
                return fail("learning_resource_busy");
            }
            let busy = [
                ("jobId", job["id"].clone()),
                ("state", json!(["running", "cancelling", "reconciling"])),
            ];
            if find_one(conn, c, &GENERATION_STAGE, &busy).await?.is_some() {
                return fail("learning_stage_busy");
            }
            let filters = [("stageId", stage_id.clone())];
            let previous = find_all(conn, c, &STAGE_ATTEMPT, &filters, &[]).await?;
            let ordinal = previous
                .iter()
                .filter_map(|attempt| attempt["ordinal"].as_i64())
                .max()
                .unwrap_or(0)
                + 1;
            let attempt_id = new_id();
            let row = to_row(json!({
                "id": attempt_id, "profileId": c.profile_id, "stageId": stage_id,
                "ordinal": ordinal, "state": "running", "provider": provider,
                "startedAt": now_iso(),
                "metadata": {
                    "leaseExpiresAt": now_ms() + lease_ms,
                    "ownerConnectionId": c.connection_id,
                },
            }));
            let attempt = super::storage::create(conn, &STAGE_ATTEMPT, row).await?;
            let changes = to_row(json!({ "state": "running", "activeAttemptId": attempt_id }));
            update(conn, &GENERATION_STAGE, &mut stage, changes).await?;
            let changes = to_row(json!({ "state": "running" }));
            update(conn, &GENERATION_JOB, &mut job, changes).await?;
            Ok(attempt)
        })
        .await
}

/// `failUnstartedStage`: fails a queued stage only when no attempt ever claimed it.
pub async fn fail_unstarted_stage(c: &Connected, stage_id: &Value) -> Result<bool, String> {
    c.learning
        .write(&c.db, async |conn| {
            let (mut stage, mut job) = lookup_stage(conn, c, stage_id).await?;
            if str_of(&stage, "state") != Some("queued") || !stage["activeAttemptId"].is_null() {
                return Ok(false);
            }
            let filters = [("stageId", stage["id"].clone())];
            if !find_all(conn, c, &STAGE_ATTEMPT, &filters, &[])
                .await?
                .is_empty()
            {
                return Ok(false);
            }
            let changes = to_row(json!({ "state": "failed" }));
            update(conn, &GENERATION_STAGE, &mut stage, changes).await?;
            let state = if completed_stages(conn, c, &job["id"]).await? > 0 {
                "partial"
            } else {
                "failed"
            };
            update(
                conn,
                &GENERATION_JOB,
                &mut job,
                to_row(json!({ "state": state })),
            )
            .await?;
            Ok(true)
        })
        .await
}

async fn completed_stages(
    conn: &Connection,
    c: &Connected,
    job_id: &Value,
) -> Result<usize, String> {
    let filters = [("jobId", job_id.clone()), ("state", json!("completed"))];
    Ok(find_all(conn, c, &GENERATION_STAGE, &filters, &[])
        .await?
        .len())
}

/// The lease of a running attempt: owned by this connection and not yet expired.
pub fn lease_live(c: &Connected, attempt: &Row) -> bool {
    let lease = &attempt["metadata"];
    lease["ownerConnectionId"].as_str() == Some(c.connection_id.as_str())
        && lease["leaseExpiresAt"]
            .as_f64()
            .is_some_and(|at| at > now_ms() as f64)
}

/// `jobs.commit`: checks the candidate against its stage, attempt and lease, runs `publish`
/// in the same transaction, then completes the stage. `true` for a duplicate of a commit.
pub async fn commit(
    c: &Connected,
    candidate: &Value,
    publish: impl AsyncFnOnce(&Connection) -> Result<(), String>,
) -> Result<bool, String> {
    let hash = super::canonical::payload_hash(&candidate["payload"])?;
    if candidate["payloadHash"].as_str() != Some(hash.as_str()) {
        return fail("learning_payload_hash_mismatch");
    }
    c.learning
        .write(&c.db, async |conn| {
            let (mut stage, mut job) = lookup_stage(conn, c, &candidate["stageId"]).await?;
            if stage["jobId"] != candidate["jobId"]
                || stage["kind"] != candidate["kind"]
                || stage["expectedRevisionId"] != candidate["expectedRevisionId"]
            {
                return fail("learning_candidate_scope_mismatch");
            }
            if stage["activeAttemptId"] != candidate["attemptId"] {
                return fail("learning_attempt_stale");
            }
            if str_of(&job, "state") == Some("cancelled") {
                return fail("learning_job_cancelled");
            }
            if str_of(&stage, "state") == Some("completed") {
                if stage["committedHash"] != candidate["payloadHash"] {
                    return fail("learning_candidate_conflict");
                }
                return Ok(true);
            }
            if str_of(&stage, "state") != Some("running") {
                return fail("learning_attempt_stale");
            }
            let filters = [
                ("id", candidate["attemptId"].clone()),
                ("stageId", stage["id"].clone()),
            ];
            let Some(mut attempt) = find_one(conn, c, &STAGE_ATTEMPT, &filters).await? else {
                return fail("learning_attempt_stale");
            };
            if str_of(&attempt, "state") != Some("running") {
                return fail("learning_attempt_stale");
            }
            if !lease_live(c, &attempt) {
                return fail("learning_lease_expired");
            }
            assert_revision(conn, c, &job).await?;
            publish(conn).await?;
            let changes = to_row(json!({ "state": "completed", "committedHash": hash }));
            update(conn, &GENERATION_STAGE, &mut stage, changes).await?;
            let changes = to_row(json!({ "state": "completed", "finishedAt": now_iso() }));
            update(conn, &STAGE_ATTEMPT, &mut attempt, changes).await?;
            let mut pending = scoped(c, &GENERATION_STAGE, &[("jobId", job["id"].clone())])?;
            pending.clauses.push("`state` != 'completed'".into());
            let state = if pending.first(conn, &GENERATION_STAGE).await?.is_some() {
                "partial"
            } else {
                "completed"
            };
            update(
                conn,
                &GENERATION_JOB,
                &mut job,
                to_row(json!({ "state": state })),
            )
            .await?;
            Ok(false)
        })
        .await
}

/// `failAttempt`: `true` when the attempt was no longer the running one (ignored).
pub async fn fail_attempt(
    c: &Connected,
    attempt_id: &str,
    error_code: &str,
    outcome_unknown: bool,
) -> Result<bool, String> {
    let code_ok = (1..=80).contains(&error_code.len())
        && error_code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !code_ok {
        return fail("learning_error_code_invalid");
    }
    c.learning
        .write(&c.db, async |conn| {
            let Some(mut attempt) =
                find_one(conn, c, &STAGE_ATTEMPT, &[("id", json!(attempt_id))]).await?
            else {
                return fail("learning_not_found");
            };
            let (mut stage, mut job) = lookup_stage(conn, c, &attempt["stageId"]).await?;
            if stage["activeAttemptId"] != attempt["id"]
                || str_of(&stage, "state") != Some("running")
                || str_of(&attempt, "state") != Some("running")
            {
                return Ok(true);
            }
            let changes = to_row(json!({
                "state": if outcome_unknown { "interrupted" } else { "failed" },
                "errorCode": error_code, "finishedAt": now_iso(),
            }));
            update(conn, &STAGE_ATTEMPT, &mut attempt, changes).await?;
            let state = if outcome_unknown {
                "awaiting_retry"
            } else {
                "failed"
            };
            update(
                conn,
                &GENERATION_STAGE,
                &mut stage,
                to_row(json!({ "state": state })),
            )
            .await?;
            let state = if outcome_unknown {
                "interrupted"
            } else if completed_stages(conn, c, &job["id"]).await? > 0 {
                "partial"
            } else {
                "failed"
            };
            update(
                conn,
                &GENERATION_JOB,
                &mut job,
                to_row(json!({ "state": state })),
            )
            .await?;
            Ok(false)
        })
        .await
}
