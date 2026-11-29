//! `speeches` namespace (`src/main/db/handlers/speeches-handler.ts`,
//! `src/main/db/models/speech.ts`).
//!
//! `generate` needs a TTS provider (W4.3): it answers the one error that comes before any
//! provider is chosen, then `not_ported`. The Azure speech config channels are dropped
//! with Azure (ADR-004).

use super::blob;
use super::conversations::swallow;
use super::sequelize::{self, col, now_iso, text};
use super::user_settings;
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{self, Kind, Model};
use crate::ipc::{IpcResult, not_ported};
use md5::{Digest, Md5};
use serde_json::{Map, Value};
use std::fs;
use turso::Connection;

pub const MODEL: Model = Model {
    table: "speeches",
    columns: &[
        col("id", "id", Kind::Text),
        col("sourceId", "source_id", Kind::Text),
        col("sourceType", "source_type", Kind::Text),
        col("text", "text", Kind::Text),
        col("section", "section", Kind::Integer),
        col("segment", "segment", Kind::Integer),
        col("configuration", "configuration", Kind::Json),
        col("md5", "md5", Kind::Text),
        col("extname", "extname", Kind::Text),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !matches!(
        channel,
        "speeches-find-one"
            | "speeches-create"
            | "speeches-generate"
            | "speeches-delete"
            | "azure-speech-config-get"
            | "azure-speech-config-set"
    ) {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    if channel.starts_with("azure-speech-config-") {
        return Err(not_ported(&format!("{channel}:Azure is dropped (ADR-004)")));
    }
    let connected = backend.connected().await?;
    let conn = connected.db.conn()?;
    match channel {
        "speeches-find-one" => find_one(backend, &conn, arg(0)).await,
        "speeches-create" => create(backend, &conn, arg(0), arg(1)).await,
        "speeches-generate" => generate(&connected, arg(0)).await,
        _ => delete(&conn, arg(0)).await,
    }
}

/// `speech.toJSON()`: the virtual getters (`engine`, `model`, `voice`, `src`, `filename`,
/// `filePath`), then the stored attributes.
fn to_json(
    backend: &Backend,
    mut values: Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let configuration = values
        .get("configuration")
        .filter(|value| !value.is_null())
        .cloned()
        .ok_or("Cannot read properties of null (reading 'engine')")?;
    let filename = format!("{}{}", text(values.get("md5")), text(values.get("extname")));
    let file_path = backend
        .user_data_path()?
        .ok_or("The user data path is not set")?
        .join("speeches")
        .join(&filename);
    let mut out = Map::new();
    for attr in ["engine", "model", "voice"] {
        if let Some(value) = configuration.get(attr) {
            out.insert(attr.into(), value.clone());
        }
    }
    out.insert(
        "src".into(),
        format!("enjoy://library/speeches/{filename}").into(),
    );
    out.insert("filename".into(), filename.into());
    out.insert(
        "filePath".into(),
        file_path.to_string_lossy().into_owned().into(),
    );
    out.append(&mut values);
    Ok(out)
}

async fn find_one(backend: &Backend, conn: &Connection, filter: &Value) -> IpcResult {
    let row = Find::default()
        .where_object(&MODEL, Some(filter))?
        .first(conn, &MODEL)
        .await?;
    match row {
        Some(row) => Ok(Value::Object(to_json(backend, MODEL.to_json(&row))?)),
        None => Ok(Value::Null),
    }
}

async fn create(backend: &Backend, conn: &Connection, params: &Value, blob: &Value) -> IpcResult {
    let kind = blob
        .get("type")
        .and_then(Value::as_str)
        .ok_or("Cannot read properties of undefined (reading 'type')")?;
    let format = kind.split('/').nth(1).unwrap_or("undefined");
    let bytes = blob
        .get("arrayBuffer")
        .and_then(blob::decode)
        .ok_or("The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object")?;
    let md5: String = Md5::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let dir = backend
        .user_data_path()?
        .ok_or("The user data path is not set")?
        .join("speeches");
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    fs::write(dir.join(format!("{md5}.{format}")), &bytes).map_err(|error| error.to_string())?;
    // From here on a failure is caught and shown as a notification.
    swallow(
        backend,
        insert(backend, conn, params, &format!(".{format}"), md5).await,
    )
}

async fn insert(
    backend: &Backend,
    conn: &Connection,
    params: &Value,
    extname: &str,
    md5: String,
) -> IpcResult {
    let mut values = Map::new();
    values.insert("id".into(), uuid::Uuid::new_v4().to_string().into());
    for attr in [
        "sourceId",
        "sourceType",
        "text",
        "section",
        "segment",
        "configuration",
    ] {
        if let Some(value) = params.get(attr) {
            values.insert(attr.into(), value.clone());
        }
    }
    values.insert("md5".into(), md5.into());
    values.insert("extname".into(), extname.into());
    let missing: Vec<String> = ["sourceId", "sourceType", "text", "configuration"]
        .into_iter()
        .filter(|attr| values.get(*attr).is_none_or(Value::is_null))
        .map(|attr| format!("notNull Violation: Speech.{attr} cannot be null"))
        .collect();
    if !missing.is_empty() {
        return Err(missing.join(",\n"));
    }
    let now = Value::String(now_iso());
    values.insert("updatedAt".into(), now.clone());
    values.insert("createdAt".into(), now);
    sequelize::insert(conn, &MODEL, &values).await?;
    let json = Value::Object(to_json(backend, values)?);
    backend.notify(
        "Speech",
        json.get("id").unwrap_or(&Value::Null),
        "create",
        json.clone(),
    );
    Ok(json)
}

async fn generate(connected: &crate::backend::Connected, params: &Value) -> IpcResult {
    let chosen = params
        .get("configuration")
        .and_then(|configuration| configuration.get("engine"))
        .is_some_and(|engine| {
            engine.as_str().is_none_or(|engine| !engine.is_empty()) && !engine.is_null()
        });
    if !chosen
        && !user_settings::get(connected, "tts_config")
            .await?
            .is_object()
    {
        return Err("Speech synthesis provider selection is required.".into());
    }
    Err(not_ported("speeches-generate:needs a TTS provider (W4.3)"))
}

/// `Speech.destroy({ where: { id } })`: a bulk delete, so no hook runs and the file stays.
async fn delete(conn: &Connection, id: &Value) -> IpcResult {
    rows::execute(
        conn,
        "DELETE FROM `speeches` WHERE `id` = ?1",
        vec![rows::encode(id, Kind::Text)],
    )
    .await?;
    Ok(Value::Null)
}
