//! `pronunciationAssessments` namespace (`src/main/db/handlers/pronunciation-assessments-handler.ts`,
//! `src/main/db/models/pronunciation-assessment.ts`).
//!
//! `assess` always takes the local path: the Azure path is dropped (ADR-004), so Azure Speech
//! is "not configured". It transcribes with the local ASR server, aligns the recognized text
//! (`commands::echogarden`) and scores words (`pronunciation`, W5.2).

use super::echogarden;
use super::learning_asr;
use super::recordings;
use super::sequelize::{self, changed, col, find_by_pk, now_iso, stamped};
use super::user_settings;
use crate::asr::Provider;
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{self, Kind, Model, Row};
use crate::i18n::t;
use crate::ipc::{IpcResult, not_ported};
use crate::media::paths::MediaPaths;
use crate::pronunciation::local;
use serde_json::{Map, Value};
use turso::Connection;

pub const MODEL: Model = Model {
    table: "pronunciation_assessments",
    columns: &[
        col("id", "id", Kind::Text),
        col("language", "language", Kind::Text),
        col("targetId", "target_id", Kind::Text),
        col("targetType", "target_type", Kind::Text),
        col("referenceText", "reference_text", Kind::Text),
        col("accuracyScore", "accuracy_score", Kind::Real),
        col("completenessScore", "completeness_score", Kind::Real),
        col("fluencyScore", "fluency_score", Kind::Real),
        col("prosodyScore", "prosody_score", Kind::Real),
        col("pronunciationScore", "pronunciation_score", Kind::Real),
        col("grammarScore", "grammar_score", Kind::Real),
        col("vocabularyScore", "vocabulary_score", Kind::Real),
        col("topicScore", "topic_score", Kind::Real),
        col("result", "result", Kind::Json),
        col("syncedAt", "synced_at", Kind::Date),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

const NOT_FOUND: &str = "Assessment not found";
const NULL_TO_JSON: &str = "Cannot read properties of null (reading 'toJSON')";

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !channel.starts_with("pronunciation-assessments-") {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let conn = backend.connected().await?.db.conn()?;
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    match channel {
        "pronunciation-assessments-find-all" => find_all(backend, &conn, arg(0)).await,
        "pronunciation-assessments-find-one" => find_one(backend, &conn, arg(0)).await,
        "pronunciation-assessments-create" => create(backend, &conn, arg(0)).await,
        "pronunciation-assessments-assess" => assess(backend, &conn, arg(0)).await,
        "pronunciation-assessments-update" => update(backend, &conn, arg(0), arg(1)).await,
        "pronunciation-assessments-destroy" => destroy(backend, &conn, arg(0)).await,
        _ => Err(not_ported(channel)),
    }
}

/// `assessment.toJSON()` without a target: `isSynced` first.
pub fn to_json(mut values: Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("isSynced".into(), stamped(&values, "syncedAt").into());
    out.append(&mut values);
    out
}

/// The `PronunciationAssessment` a recording includes: joined on its id alone.
pub async fn find_by_target(
    conn: &Connection,
    target_id: &Value,
) -> Result<Option<Map<String, Value>>, String> {
    Ok(Find::default()
        .eq(&MODEL, "targetId", target_id)?
        .first(conn, &MODEL)
        .await?
        .map(|row| to_json(MODEL.to_json(&row))))
}

/// The `AfterFind` hook: a Recording target becomes `target`, the full recording JSON,
/// which throws for a recording whose file is gone.
async fn with_target(
    backend: &Backend,
    conn: &Connection,
    row: &Row,
) -> Result<Map<String, Value>, String> {
    let values = MODEL.to_json(row);
    let recording = match (
        values.get("targetType").and_then(Value::as_str),
        values.get("targetId"),
    ) {
        (Some("Recording"), Some(id)) => recordings::find_row(conn, id).await?,
        _ => None,
    };
    let mut json = to_json(values);
    if let Some(recording) = recording {
        json.insert(
            "target".into(),
            Value::Object(recordings::to_json(backend, recording)?),
        );
    }
    Ok(json)
}

async fn find_all(backend: &Backend, conn: &Connection, options: &Value) -> IpcResult {
    let find = Find::default().where_object(&MODEL, options.get("where"))?;
    let find = match options.get("order") {
        Some(order) => find.order_value(&MODEL, Some(order))?,
        None => find.order_by(&MODEL, "createdAt", "DESC")?,
    };
    let rows = find
        .page(options.get("limit"), options.get("offset"))
        .all(conn, &MODEL)
        .await?;
    let mut out = Vec::new();
    for row in &rows {
        out.push(Value::Object(with_target(backend, conn, row).await?));
    }
    Ok(Value::Array(out))
}

async fn find_one(backend: &Backend, conn: &Connection, filter: &Value) -> IpcResult {
    let row = Find::default()
        .where_object(&MODEL, Some(filter))?
        .first(conn, &MODEL)
        .await?
        .ok_or(NULL_TO_JSON)?;
    Ok(Value::Object(with_target(backend, conn, &row).await?))
}

async fn create(backend: &Backend, conn: &Connection, data: &Value) -> IpcResult {
    // `findOne({ where: { targetId, targetType } })` refuses an undefined value.
    for (attr, column) in [("targetId", "target_id"), ("targetType", "target_type")] {
        if data.get(attr).is_none() {
            return Err(format!(
                "WHERE parameter \"{column}\" has invalid \"undefined\" value"
            ));
        }
    }
    let wanted = Value::Object(Map::from_iter(
        ["targetId", "targetType"]
            .into_iter()
            .filter_map(|attr| Some((attr.to_string(), data.get(attr)?.clone()))),
    ));
    if let Some(row) = Find::default()
        .where_object(&MODEL, Some(&wanted))?
        .first(conn, &MODEL)
        .await?
    {
        return Ok(Value::Object(to_json(MODEL.to_json(&row))));
    }
    let missing: Vec<String> = ["targetId", "targetType", "result"]
        .into_iter()
        .filter(|attr| data.get(attr).is_none_or(Value::is_null))
        .map(|attr| format!("notNull Violation: PronunciationAssessment.{attr} cannot be null"))
        .collect();
    if !missing.is_empty() {
        return Err(missing.join(",\n"));
    }
    let now = Value::String(now_iso());
    let mut values = Map::new();
    values.insert(
        "id".into(),
        data.get("id")
            .cloned()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string().into()),
    );
    for column in MODEL.columns {
        if !matches!(column.attr, "id" | "createdAt" | "updatedAt")
            && let Some(value) = data.get(column.attr)
        {
            values.insert(column.attr.into(), value.clone());
        }
    }
    values.insert("updatedAt".into(), now.clone());
    values.insert("createdAt".into(), now);
    sequelize::insert(conn, &MODEL, &values).await?;
    let json = to_json(values);
    backend.notify(
        "PronunciationAssessment",
        json.get("id").unwrap_or(&Value::Null),
        "create",
        Value::Object(json.clone()),
    );
    Ok(Value::Object(json))
}

async fn assess(backend: &Backend, conn: &Connection, params: &Value) -> IpcResult {
    let recording_id = params
        .get("recordingId")
        .and_then(Value::as_str)
        .map_or("", str::trim);
    if recording_id.is_empty() {
        return Err("Recording is required for assessment.".into());
    }
    let recording = recordings::find_row(conn, &Value::from(recording_id))
        .await?
        .ok_or("Recording not found.")?;
    let wanted = serde_json::json!({"targetId": recording_id, "targetType": "Recording"});
    let existed = Find::default()
        .where_object(&MODEL, Some(&wanted))?
        .first(conn, &MODEL)
        .await?;
    match existed {
        Some(row) => Ok(Value::Object(to_json(MODEL.to_json(&row)))),
        None => assess_locally(backend, conn, recording, params).await,
    }
}

/// The non-Azure branch of the handler: transcode, transcribe, align, score, store.
async fn assess_locally(
    backend: &Backend,
    conn: &Connection,
    recording: Map<String, Value>,
    params: &Value,
) -> IpcResult {
    fn text(value: Option<&Value>) -> Option<&str> {
        value.and_then(Value::as_str).map(str::trim)
    }
    let language = text(params.get("language"))
        .filter(|language| !language.is_empty())
        .unwrap_or("en-US")
        .to_string();
    let reference = text(params.get("reference"))
        .filter(|reference| !reference.is_empty())
        .or_else(|| text(recording.get("referenceText")))
        .unwrap_or_default()
        .to_string();
    let duration_ms = recording
        .get("duration")
        .and_then(Value::as_f64)
        .unwrap_or_default();
    let src = recordings::to_json(backend, recording.clone())?
        .get("src")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or("Cannot read properties of undefined (reading 'replace')")?;

    let paths = MediaPaths::from_backend(backend)?;
    let wav = {
        let paths = paths.clone();
        tauri::async_runtime::spawn_blocking(move || {
            echogarden::transcode_to_cache(&paths, &src, None)
        })
        .await
        .map_err(|error| error.to_string())??
    };
    let wav_path = paths.enjoy_url_to_path(&wav)?;
    if reference.is_empty() {
        return Err(t("pronunciationAssessments.localReferenceRequired", &[]));
    }

    let connected = backend.connected().await?;
    let saved = user_settings::get(&connected, "local_asr_server").await?;
    let field = |name: &str, default: &str| {
        saved
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(default)
            .to_string()
    };
    let provider = Provider::local_server(
        &field("baseUrl", learning_asr::LOCAL_ASR_DEFAULT_URL),
        &field("model", learning_asr::LOCAL_ASR_DEFAULT_MODEL),
    )
    .map_err(|error| local::asr_message(error.code, &error.message))?;
    let audio = std::fs::read(&wav_path).map_err(|error| error.to_string())?;
    let aligned_language = language.clone();
    let local = local::assess_locally(
        &provider,
        audio,
        &reference,
        &language,
        duration_ms / 1000.0,
        move |transcript| echogarden::timed_words(&wav_path, &transcript, &aligned_language),
    )
    .await?;

    let mut detail = local.detail;
    detail["duration"] = duration_ms.into();
    let mut data = Map::new();
    data.insert(
        "targetId".into(),
        recording.get("id").cloned().unwrap_or(Value::Null),
    );
    data.insert("targetType".into(), "Recording".into());
    data.insert("referenceText".into(), reference.into());
    for score in [
        "pronunciationScore",
        "accuracyScore",
        "completenessScore",
        "fluencyScore",
        "prosodyScore",
    ] {
        data.insert(score.into(), local.scores[score].clone());
    }
    data.insert("result".into(), detail);
    data.insert("language".into(), language.into());
    create(backend, conn, &Value::Object(data)).await
}

async fn update(backend: &Backend, conn: &Connection, id: &Value, data: &Value) -> IpcResult {
    let mut row = find_by_pk(conn, &MODEL, id).await?.ok_or(NOT_FOUND)?;
    let mut changes: Map<String, Value> = MODEL
        .columns
        .iter()
        .filter(|column| !matches!(column.attr, "id" | "createdAt" | "updatedAt"))
        .filter_map(|column| Some((column.attr.to_string(), data.get(column.attr)?.clone())))
        .filter(|(attr, new)| changed(row.get(attr), new))
        .collect();
    if !changes.is_empty() {
        changes.insert("updatedAt".into(), Value::String(now_iso()));
        sequelize::update(conn, &MODEL, id, &changes).await?;
        row.extend(changes);
        backend.notify(
            "PronunciationAssessment",
            id,
            "update",
            Value::Object(to_json(row)),
        );
    }
    Ok(Value::Null)
}

async fn destroy(backend: &Backend, conn: &Connection, id: &Value) -> IpcResult {
    let row = find_by_pk(conn, &MODEL, id).await?.ok_or(NOT_FOUND)?;
    rows::execute(
        conn,
        "DELETE FROM `pronunciation_assessments` WHERE `id` = ?1",
        vec![rows::encode(id, Kind::Text)],
    )
    .await?;
    backend.notify(
        "PronunciationAssessment",
        id,
        "destroy",
        Value::Object(to_json(row)),
    );
    Ok(Value::Null)
}

#[cfg(test)]
#[path = "pronunciation_assessments_tests.rs"]
mod tests;
