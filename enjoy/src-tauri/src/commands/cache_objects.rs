//! `cacheObjects` namespace (`src/main/db/handlers/cache-objects-handler.ts`,
//! `src/main/db/models/cache-object.ts`).

use super::sequelize::{changed, col, now_iso};
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{self, Kind, Model};
use crate::ipc::IpcResult;
use base64::Engine;
use serde_json::{Map, Value, json};
use std::fs;

pub const MODEL: Model = Model {
    table: "cache_objects",
    columns: &[
        col("id", "id", Kind::Text),
        col("key", "key", Kind::Text),
        col("value", "value", Kind::Text),
        col("ttl", "ttl", Kind::Integer),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let key = args.first().cloned().unwrap_or(Value::Null);
    let result = match channel {
        "cache-objects-get" => get(backend, &key).await,
        "cache-objects-set" => set(backend, &key, args.get(1), args.get(2)).await,
        "cache-objects-delete" => delete(backend, Some(&key)).await,
        "cache-objects-clear" => delete(backend, None).await,
        "cache-objects-write-file" => return Some(write_file(backend, args)),
        _ => return None,
    };
    // Every failure is caught and shown as a notification; the call itself resolves.
    Some(result.or_else(|message| {
        (backend.events)(
            "on-notification",
            vec![json!({ "type": "error", "message": message })],
        );
        Ok(Value::Null)
    }))
}

/// `CacheObject.get`: the stored text parsed as JSON, or the text itself; an expired row is deleted.
async fn get(backend: &Backend, key: &Value) -> IpcResult {
    let conn = backend.connected().await?.db.conn()?;
    let Some(row) = Find::default()
        .eq(&MODEL, "key", key)?
        .first(&conn, &MODEL)
        .await?
    else {
        return Ok(Value::Null);
    };
    let object = MODEL.to_json(&row);
    let ttl = object.get("ttl").and_then(Value::as_i64).unwrap_or(0);
    let updated =
        chrono::DateTime::parse_from_rfc3339(super::sequelize::text(object.get("updatedAt")))
            .map_or(0, |date| date.timestamp_millis());
    if ttl > 0 && updated + ttl * 1000 < chrono::Utc::now().timestamp_millis() {
        rows::execute(
            &conn,
            "DELETE FROM `cache_objects` WHERE `id` = ?1",
            vec![rows::encode(
                object.get("id").unwrap_or(&Value::Null),
                Kind::Text,
            )],
        )
        .await?;
        return Ok(Value::Null);
    }
    let text = super::sequelize::text(object.get("value"));
    Ok(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string())))
}

/// `CacheObject.set`: objects are stored as JSON text. `update` skips undefined
/// values, so a missing ttl keeps the old one and a new row gets the default 0.
async fn set(
    backend: &Backend,
    key: &Value,
    value: Option<&Value>,
    ttl: Option<&Value>,
) -> IpcResult {
    let conn = backend.connected().await?.db.conn()?;
    let text = value.map(|value| match value {
        Value::Object(_) | Value::Array(_) | Value::Null => value.to_string(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => i32::from(*flag).to_string(),
        other => other.to_string(),
    });
    let ttl = ttl.filter(|ttl| !ttl.is_null());
    let existing = Find::default()
        .eq(&MODEL, "key", key)?
        .first(&conn, &MODEL)
        .await?
        .map(|row| MODEL.to_json(&row));
    if let Some(existing) = existing {
        let mut changes = Map::new();
        for (attr, new) in [("value", text.map(Value::String)), ("ttl", ttl.cloned())] {
            if let Some(new) = new.filter(|new| changed(existing.get(attr), new)) {
                changes.insert(attr.into(), new);
            }
        }
        if !changes.is_empty() {
            changes.insert("updatedAt".into(), Value::String(now_iso()));
            super::sequelize::update(
                &conn,
                &MODEL,
                existing.get("id").unwrap_or(&Value::Null),
                &changes,
            )
            .await?;
        }
        return Ok(Value::Null);
    }
    let text = text.ok_or("notNull Violation: CacheObject.value cannot be null")?;
    let now = Value::String(now_iso());
    let record = Map::from_iter([
        ("id".into(), Value::String(uuid::Uuid::new_v4().to_string())),
        ("key".into(), key.clone()),
        ("value".into(), Value::String(text)),
        ("ttl".into(), ttl.cloned().unwrap_or(json!(0))),
        ("createdAt".into(), now.clone()),
        ("updatedAt".into(), now),
    ]);
    super::sequelize::insert(&conn, &MODEL, &record).await?;
    Ok(Value::Null)
}

/// `destroy({ where: { key } })`, or `destroy({ where: {} })` to clear. Electron then
/// runs an in-place `VACUUM`, which Turso does not support (research/turso.md, trap 5).
async fn delete(backend: &Backend, key: Option<&Value>) -> IpcResult {
    let conn = backend.connected().await?.db.conn()?;
    match key {
        Some(key) => {
            rows::execute(
                &conn,
                "DELETE FROM `cache_objects` WHERE `key` = ?1",
                vec![rows::encode(key, Kind::Text)],
            )
            .await?
        }
        None => rows::execute(&conn, "DELETE FROM `cache_objects`", vec![]).await?,
    };
    Ok(Value::Null)
}

/// `writeFile(filename, data)`: the bytes land in the library's `cache` folder and
/// come back as an `enjoy://` URL. `data` is `{ "$base64": text }` or an array of bytes.
fn write_file(backend: &Backend, args: &[Value]) -> IpcResult {
    let filename = args.first().and_then(Value::as_str).unwrap_or_default();
    let bytes = match args.get(1) {
        Some(Value::Object(map)) => map
            .get("$base64")
            .and_then(Value::as_str)
            .and_then(|text| base64::engine::general_purpose::STANDARD.decode(text).ok()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_u64().and_then(|byte| u8::try_from(byte).ok()))
            .collect(),
        _ => None,
    }
    .ok_or("The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object")?;
    let cache = backend.library_path()?.join("cache");
    fs::create_dir_all(&cache).map_err(|error| error.to_string())?;
    fs::write(cache.join(filename), bytes).map_err(|error| error.to_string())?;
    Ok(Value::String(format!("enjoy://library/cache/{filename}")))
}
