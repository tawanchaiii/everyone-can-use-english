//! `transcriptions` namespace (`src/main/db/handlers/transcriptions-handler.ts`,
//! `src/main/db/models/transcription.ts`).

use super::sequelize::{self, changed, col, now_iso, stamped, text};
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{self, Kind, Model};
use crate::ipc::IpcResult;
use md5::{Digest, Md5};
use serde_json::{Map, Value};
use turso::Connection;

pub const MODEL: Model = Model {
    table: "transcriptions",
    columns: &[
        col("id", "id", Kind::Text),
        col("language", "language", Kind::Text),
        col("targetId", "target_id", Kind::Text),
        col("targetType", "target_type", Kind::Text),
        col("targetMd5", "target_md5", Kind::Text),
        col("state", "state", Kind::Text),
        col("engine", "engine", Kind::Text),
        col("model", "model", Kind::Text),
        col("result", "result", Kind::Json),
        col("syncedAt", "synced_at", Kind::Date),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

/// A transcription stuck in `processing` this long is settled by the next read.
const PROCESS_TIMEOUT_MS: i64 = 15 * 60 * 1000;

const NULL_MD5: &str = "Cannot read properties of null (reading 'md5')";

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !matches!(
        channel,
        "transcriptions-find-or-create" | "transcriptions-update"
    ) {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let conn = backend.connected().await?.db.conn()?;
    let first = args.first().cloned().unwrap_or(Value::Null);
    if channel == "transcriptions-find-or-create" {
        find_or_create(backend, &conn, &first)
            .await
            .map(Value::Object)
    } else {
        let stored = update(backend, &conn, &first, args.get(1)).await?;
        Ok(sequelize::raw_instance(&stored, &ATTRIBUTES))
    }
}

/// `transcription.toJSON()`: the `md5` and `isSynced` getters come first.
pub fn to_json(mut values: Map<String, Value>) -> Map<String, Value> {
    let md5 = match values.get("result") {
        Some(result) if truthy(result) => {
            Value::String(format!("{:x}", Md5::digest(result.to_string())))
        }
        _ => Value::Null,
    };
    let mut out = Map::new();
    out.insert("md5".into(), md5);
    out.insert("isSynced".into(), stamped(&values, "syncedAt").into());
    out.append(&mut values);
    out
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

/// `Transcription.findOne({ where: { targetId, targetType } })`, with the `AfterFind` hook.
pub async fn find_by_target(
    backend: &Backend,
    conn: &Connection,
    target_id: &Value,
    target_type: &Value,
) -> Result<Option<Map<String, Value>>, String> {
    let row = Find::default()
        .eq(&MODEL, "targetId", target_id)?
        .eq(&MODEL, "targetType", target_type)?
        .first(conn, &MODEL)
        .await?;
    match row {
        Some(row) => expire_processing(backend, conn, MODEL.to_json(&row))
            .await
            .map(Some),
        None => Ok(None),
    }
}

/// `@AfterFind expireProcessingState`: settle a stale `processing` row as finished (it
/// has a result) or pending.
async fn expire_processing(
    backend: &Backend,
    conn: &Connection,
    mut values: Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let updated = chrono::DateTime::parse_from_rfc3339(text(values.get("updatedAt")))
        .map_or(i64::MAX, |date| date.timestamp_millis());
    if text(values.get("state")) == "processing"
        && updated + PROCESS_TIMEOUT_MS < chrono::Utc::now().timestamp_millis()
    {
        let state = if values.get("result").is_some_and(truthy) {
            "finished"
        } else {
            "pending"
        };
        let changes = Map::from_iter([("state".to_string(), Value::String(state.into()))]);
        apply(backend, conn, &mut values, changes).await?;
    }
    Ok(values)
}

/// `instance.update(changes)` plus the `AfterUpdate` notification. Nothing changed, nothing saved.
async fn apply(
    backend: &Backend,
    conn: &Connection,
    values: &mut Map<String, Value>,
    changes: Map<String, Value>,
) -> Result<(), String> {
    let mut changes: Map<String, Value> = changes
        .into_iter()
        .filter(|(attr, new)| changed(values.get(attr), new))
        .collect();
    if changes.is_empty() {
        return Ok(());
    }
    changes.insert("updatedAt".into(), Value::String(now_iso()));
    let id = values.get("id").cloned().unwrap_or(Value::Null);
    sequelize::update(conn, &MODEL, &id, &changes).await?;
    values.extend(changes);
    backend.notify(
        "Transcription",
        &id,
        "update",
        Value::Object(to_json(values.clone())),
    );
    Ok(())
}

async fn find_or_create(
    backend: &Backend,
    conn: &Connection,
    filter: &Value,
) -> Result<Map<String, Value>, String> {
    let target_id = filter.get("targetId").cloned().unwrap_or(Value::Null);
    let target_type = filter.get("targetType").cloned().unwrap_or(Value::Null);
    let table = match target_type.as_str() {
        Some("Video") => "videos",
        Some("Audio") => "audios",
        _ => return Err("models.transcription.invalidTargetType".into()),
    };
    let target_md5 = match target_id.is_null() {
        true => None,
        false => {
            rows::query_scalar(
                conn,
                &format!("SELECT `md5` FROM `{table}` WHERE `id` = ?1 LIMIT 1"),
                vec![rows::encode(&target_id, Kind::Text)],
            )
            .await?
        }
    }
    .ok_or(NULL_MD5)?;
    if let Some(found) = find_by_target(backend, conn, &target_id, &target_type).await? {
        return Ok(to_json(found));
    }
    let now = Value::String(now_iso());
    let created = Map::from_iter([
        (
            "id".to_string(),
            Value::String(uuid::Uuid::new_v4().to_string()),
        ),
        ("targetId".into(), target_id),
        ("targetType".into(), target_type),
        ("targetMd5".into(), target_md5),
        ("state".into(), Value::String("pending".into())),
        ("createdAt".into(), now.clone()),
        ("updatedAt".into(), now),
    ]);
    sequelize::insert(conn, &MODEL, &created).await?;
    Ok(to_json(created))
}

/// Electron returns the updated Sequelize instance itself, so the renderer receives its
/// structured clone (ADR-007; nothing in the renderer reads it).
async fn update(
    backend: &Backend,
    conn: &Connection,
    id: &Value,
    params: Option<&Value>,
) -> Result<Map<String, Value>, String> {
    let row = Find::default()
        .eq(&MODEL, "id", id)?
        .first(conn, &MODEL)
        .await?
        .ok_or("models.transcription.notFound")?;
    let mut values = expire_processing(backend, conn, MODEL.to_json(&row)).await?;
    let changes: Map<String, Value> = ["result", "engine", "model", "state", "language"]
        .into_iter()
        .filter_map(|attr| Some((attr.to_string(), params?.get(attr)?.clone())))
        .collect();
    apply(backend, conn, &mut values, changes).await?;
    Ok(values)
}

const ATTRIBUTES: [&str; 14] = [
    "id",
    "language",
    "targetId",
    "targetType",
    "targetMd5",
    "state",
    "engine",
    "model",
    "result",
    "syncedAt",
    "md5",
    "isSynced",
    "createdAt",
    "updatedAt",
];
