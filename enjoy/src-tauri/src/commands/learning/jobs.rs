//! The persisted half of `LearningJobs` (`src/main/learning/job-runner.ts`) that runs without
//! a provider: reading a job, cancelling it, recovering work a previous run left running,
//! and expiring stale leases. Creating jobs and attempts belongs to the generation path.

use super::storage::{
    GENERATION_JOB, GENERATION_STAGE, Row, STAGE_ATTEMPT, fail, find_all, find_one, ids, scoped,
    str_of, to_row, update, update_where,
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
