//! `recordings` namespace (`src/main/db/handlers/recordings-handler.ts`,
//! `src/main/db/models/recording.ts`).
//!
//! Quirks kept on purpose (ADR-007): every `toJSON` throws when the recording's file is
//! gone, so re-creating a recording identical to a deleted one fails (the deleted row is
//! found first, its file is gone, and its JSON cannot be built); `stats`, `groupByDate`,
//! `groupByTarget` and `groupBySegment` count soft-deleted recordings; a soft delete does
//! not decrement the audio's or video's counters.

use super::blob;
use super::conversations::swallow;
use super::pronunciation_assessments as assessments;
use super::sequelize::{self, col, find_by_pk, now_iso, stamped, text};
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{self, Kind, Model, Row};
use crate::i18n::t;
use crate::ipc::IpcResult;
use crate::media::{ffmpeg::Ffmpeg, paths::MediaPaths, wav};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use md5::{Digest, Md5};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use turso::Connection;

pub const MODEL: Model = Model {
    table: "recordings",
    columns: &[
        col("id", "id", Kind::Text),
        col("language", "language", Kind::Text),
        col("targetId", "target_id", Kind::Text),
        col("targetType", "target_type", Kind::Text),
        col("md5", "md5", Kind::Text),
        col("filename", "filename", Kind::Text),
        col("referenceId", "reference_id", Kind::Integer),
        col("referenceText", "reference_text", Kind::Text),
        col("duration", "duration", Kind::Integer),
        col("syncedAt", "synced_at", Kind::Date),
        col("uploadedAt", "uploaded_at", Kind::Date),
        col("deletedAt", "deleted_at", Kind::Date),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

const NIL_UUID: &str = "00000000-0000-0000-0000-000000000000";
/// `path.extname(null)`, which every virtual getter reaches when the file is missing.
const NO_FILE: &str = "The \"path\" argument must be of type string. Received null";
const NOT_FOUND: &str = "models.recording.notFound";

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !matches!(
        channel,
        "recordings-find-all"
            | "recordings-find-one"
            | "recordings-create"
            | "recordings-destroy"
            | "recordings-destroy-bulk"
            | "recordings-stats"
            | "recordings-group-by-date"
            | "recordings-group-by-target"
            | "recordings-group-by-segment"
            | "recordings-stats-for-delete-bulk"
            | "recordings-export"
    ) {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let conn = backend.connected().await?.db.conn()?;
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    match channel {
        "recordings-find-all" => swallow(backend, find_all(backend, &conn, arg(0)).await),
        "recordings-find-one" => find_one(backend, &conn, arg(0)).await,
        "recordings-create" => create(backend, &conn, arg(0)).await,
        "recordings-destroy" => destroy(backend, &conn, arg(0)).await,
        "recordings-destroy-bulk" => destroy_bulk(backend, &conn, arg(0)).await,
        "recordings-stats" => swallow(backend, stats(&conn, arg(0)).await),
        "recordings-group-by-date" => swallow(backend, group_by_date(&conn, arg(0)).await),
        "recordings-group-by-target" => swallow(backend, group_by_target(&conn, arg(0)).await),
        "recordings-group-by-segment" => {
            swallow(backend, group_by_segment(&conn, arg(0), arg(1)).await)
        }
        "recordings-stats-for-delete-bulk" => stats_for_delete_bulk(&conn).await,
        _ => export(backend, &conn, arg(0), arg(1)).await,
    }
}

fn recording_file(
    backend: &Backend,
    values: &Map<String, Value>,
) -> Result<Option<PathBuf>, String> {
    let dir = backend.user_data_path()?;
    Ok(dir
        .map(|dir| dir.join("recordings").join(text(values.get("filename"))))
        .filter(|file| file.exists()))
}

/// `recording.toJSON()`: the virtual getters, then the stored attributes. `mimeType` reads
/// the file's extension, so a missing file is an error here.
pub fn to_json(
    backend: &Backend,
    mut values: Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let file = recording_file(backend, &values)?.ok_or(NO_FILE)?;
    let extension = file
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let mime = match extension.as_str() {
        ".wav" => "audio/wav",
        ".ogg" => "audio/ogg",
        ".m4a" => "audio/mp4",
        ".aac" => "audio/aac",
        ".flac" => "audio/flac",
        ".wma" => "audio/x-ms-wma",
        _ => "audio/mpeg",
    };
    let set = |attr: &str| values.get(attr).is_some_and(|v| !v.is_null());
    let mut out = Map::new();
    out.insert("isSynced".into(), stamped(&values, "syncedAt").into());
    out.insert("isUploaded".into(), set("uploadedAt").into());
    out.insert("isDeleted".into(), set("deletedAt").into());
    out.insert(
        "src".into(),
        format!(
            "enjoy://library/recordings/{}",
            text(values.get("filename"))
        )
        .into(),
    );
    out.insert("mimeType".into(), mime.into());
    out.append(&mut values);
    Ok(out)
}

pub async fn find_row(conn: &Connection, id: &Value) -> Result<Option<Map<String, Value>>, String> {
    find_by_pk(conn, &MODEL, id).await
}

/// `withoutDeleted` merged into a `where`.
fn scoped(filter: Option<&Value>) -> Value {
    let mut map = filter
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    map.insert("deletedAt".into(), Value::Null);
    Value::Object(map)
}

/// A recording with the `PronunciationAssessment` it includes.
async fn with_assessment(backend: &Backend, conn: &Connection, row: &Row) -> IpcResult {
    let values = MODEL.to_json(row);
    let assessment =
        assessments::find_by_target(conn, values.get("id").unwrap_or(&Value::Null)).await?;
    let mut json = to_json(backend, values)?;
    json.insert(
        "pronunciationAssessment".into(),
        assessment.map_or(Value::Null, Value::Object),
    );
    Ok(Value::Object(json))
}

async fn find_all(backend: &Backend, conn: &Connection, options: &Value) -> IpcResult {
    let find = Find::default().where_object(&MODEL, Some(&scoped(options.get("where"))))?;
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
        out.push(with_assessment(backend, conn, row).await?);
    }
    Ok(Value::Array(out))
}

async fn find_one(backend: &Backend, conn: &Connection, filter: &Value) -> IpcResult {
    let row = Find::default()
        .where_object(&MODEL, Some(&scoped(Some(filter))))?
        .order_by(&MODEL, "createdAt", "DESC")?
        .first(conn, &MODEL)
        .await?
        .ok_or_else(|| t(NOT_FOUND, &[]))?;
    with_assessment(backend, conn, &row).await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

fn hex(bytes: &[u8]) -> String {
    Md5::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Anything but a 16-bit PCM WAV goes through ffmpeg first, as echogarden's `ensureRawAudio` does.
fn decode_audio(paths: &MediaPaths, bytes: &[u8]) -> Result<wav::Pcm, String> {
    if let Some(pcm) = wav::decode(bytes) {
        return Ok(pcm);
    }
    let cache = paths.cache()?;
    let stamp = Utc::now().timestamp_millis();
    let (input, output) = (
        cache.join(format!("{stamp}.input")),
        cache.join(format!("{stamp}.decoded.wav")),
    );
    fs::write(&input, bytes).map_err(|error| error.to_string())?;
    let options = ["-c:a", "pcm_s16le"].map(String::from);
    let converted = Ffmpeg::new(paths.clone()).and_then(|ffmpeg| {
        ffmpeg.transcode(
            &input.to_string_lossy(),
            Some(&output.to_string_lossy()),
            Some(&options),
        )
    });
    let decoded = converted.and_then(|_| fs::read(&output).map_err(|error| error.to_string()));
    let _ = fs::remove_file(&input);
    let _ = fs::remove_file(&output);
    wav::decode(&decoded?).ok_or_else(|| "The audio could not be decoded".to_string())
}

struct Prepared {
    file: PathBuf,
    md5: String,
    duration: u64,
}

/// `createFromBlob` up to the hash: decode, trim the silence, measure, write the WAV to the cache.
fn prepare(paths: &MediaPaths, bytes: &[u8]) -> Result<Prepared, String> {
    let no_sound = || t("models.recording.cannotDetectAnySound", &[]);
    let mut pcm = decode_audio(paths, bytes)?;
    pcm.trim(-50.0, -100.0);
    let duration = pcm.duration_ms();
    if duration == 0 {
        return Err(no_sound());
    }
    let wave = pcm.encode();
    let file = paths
        .cache()?
        .join(format!("{}.wav", Utc::now().timestamp_millis()));
    fs::write(&file, &wave).map_err(|error| error.to_string())?;
    Ok(Prepared {
        file,
        md5: hex(&wave),
        duration,
    })
}

/// `Audio` or `Video` counters after a create: `increment` bumps `updatedAt` too.
async fn bump_counters(conn: &Connection, target_type: &str, target_id: &Value, duration: u64) {
    let table = match target_type {
        "Audio" => "audios",
        "Video" => "videos",
        _ => return,
    };
    // A missing target only makes Electron's unawaited hook reject; nothing reaches the renderer.
    let _ = rows::execute(
        conn,
        &format!(
            "UPDATE `{table}` SET `recordings_count` = `recordings_count` + 1, `recordings_duration` = `recordings_duration` + ?1, `updated_at` = ?2 WHERE `id` = ?3"
        ),
        vec![
            rows::encode(&Value::from(duration), Kind::Integer),
            rows::encode(&Value::String(now_iso()), Kind::Date),
            rows::encode(target_id, Kind::Text),
        ],
    )
    .await;
}

async fn create(backend: &Backend, conn: &Connection, options: &Value) -> IpcResult {
    let buffer = options
        .get("blob")
        .ok_or("Cannot read properties of undefined (reading 'arrayBuffer')")?
        .get("arrayBuffer")
        .and_then(blob::decode)
        .ok_or("Cannot read properties of undefined (reading 'byteLength')")?;
    if buffer.is_empty() {
        return Err(t("models.recording.cannotDetectAnySound", &[]));
    }
    let paths = MediaPaths::from_backend(backend)?;
    let prepared = {
        let paths = paths.clone();
        blocking(move || prepare(&paths, &buffer)).await?
    };

    let md5 = Value::from(prepared.md5.clone());
    if let Some(row) = Find::default()
        .eq(&MODEL, "md5", &md5)?
        .first(conn, &MODEL)
        .await?
    {
        let _ = fs::remove_file(&prepared.file);
        return Ok(Value::Object(to_json(backend, MODEL.to_json(&row))?));
    }

    let filename = format!("{}.mp3", prepared.md5);
    let dest = backend
        .user_data_path()?
        .ok_or("The user data path is not set")?
        .join("recordings")
        .join(&filename);
    let source = prepared.file.to_string_lossy().into_owned();
    let target = dest.to_string_lossy().into_owned();
    blocking(move || Ffmpeg::new(paths)?.compress_audio(&source, &target)).await?;

    let user_id = match backend.settings.get("user.id")? {
        Some(Value::String(id)) => id,
        Some(other) => other.to_string(),
        None => "undefined".into(),
    };
    let id = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        format!("{user_id}/{}", prepared.md5).as_bytes(),
    )
    .to_string();
    let target_id = options
        .get("targetId")
        .cloned()
        .unwrap_or_else(|| NIL_UUID.into());
    let target_type = options
        .get("targetType")
        .cloned()
        .unwrap_or_else(|| "None".into());
    let now = Value::String(now_iso());
    let mut values = Map::new();
    values.insert("id".into(), id.clone().into());
    values.insert("targetId".into(), target_id.clone());
    values.insert("targetType".into(), target_type.clone());
    values.insert("filename".into(), filename.into());
    values.insert("duration".into(), prepared.duration.into());
    values.insert("md5".into(), md5);
    for attr in ["referenceId", "referenceText"] {
        if let Some(value) = options.get(attr) {
            values.insert(attr.into(), value.clone());
        }
    }
    values.insert("updatedAt".into(), now.clone());
    values.insert("createdAt".into(), now);
    sequelize::insert(conn, &MODEL, &values).await?;

    let json = Value::Object(to_json(backend, values)?);
    backend.notify("Recording", &Value::from(id), "create", json.clone());
    bump_counters(
        conn,
        target_type.as_str().unwrap_or_default(),
        &target_id,
        prepared.duration,
    )
    .await;
    Ok(json)
}

/// `softDelete`: stamp `deletedAt` (the update hook notifies), then drop the file.
async fn soft_delete(
    backend: &Backend,
    conn: &Connection,
    mut row: Map<String, Value>,
) -> Result<(), String> {
    let id = row.get("id").cloned().unwrap_or(Value::Null);
    let now = Value::String(now_iso());
    let changes = Map::from_iter([
        ("deletedAt".to_string(), now.clone()),
        ("updatedAt".to_string(), now),
    ]);
    sequelize::update(conn, &MODEL, &id, &changes).await?;
    row.extend(changes);
    backend.notify(
        "Recording",
        &id,
        "update",
        Value::Object(to_json(backend, row.clone())?),
    );
    if let Some(file) = recording_file(backend, &row)? {
        let _ = fs::remove_file(file);
    }
    Ok(())
}

async fn destroy(backend: &Backend, conn: &Connection, id: &Value) -> IpcResult {
    let filter = scoped(Some(&json!({ "id": id })));
    let row = Find::default()
        .where_object(&MODEL, Some(&filter))?
        .first(conn, &MODEL)
        .await?
        .ok_or_else(|| t(NOT_FOUND, &[]))?;
    soft_delete(backend, conn, MODEL.to_json(&row)).await?;
    Ok(Value::Null)
}

async fn destroy_bulk(backend: &Backend, conn: &Connection, filter: &Value) -> IpcResult {
    let mut filter = filter
        .as_object()
        .cloned()
        .ok_or("Cannot read properties of undefined (reading 'ids')")?;
    match filter.remove("ids") {
        // `id IN ()` matches nothing.
        Some(Value::Array(ids)) if ids.is_empty() => return Ok(Value::Null),
        Some(ids) if !ids.is_null() => {
            filter.insert("id".into(), ids);
        }
        _ => {}
    }
    let rows = Find::default()
        .where_object(&MODEL, Some(&scoped(Some(&Value::Object(filter)))))?
        .all(conn, &MODEL)
        .await?;
    for row in &rows {
        soft_delete(backend, conn, MODEL.to_json(row)).await?;
    }
    Ok(Value::Null)
}

fn truthy(value: Option<&Value>) -> bool {
    value.is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.is_empty()))
}

/// A `createdAt` bound as Sequelize stores a date: the instant in UTC. A date without a
/// time is midnight UTC, as `Date.parse` reads it.
fn bound(value: Option<&Value>) -> Result<turso::Value, String> {
    let text = value
        .and_then(Value::as_str)
        .ok_or("Invalid value for a date bound")?;
    let instant = DateTime::parse_from_rfc3339(text)
        .map(|date| date.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            let day = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
            Some(day.and_hms_opt(0, 0, 0)?.and_utc())
        });
    Ok(turso::Value::Text(instant.map_or_else(
        || text.to_string(),
        rows::format_sqlite_date,
    )))
}

fn field(row: &Row, name: &str) -> Value {
    row.iter()
        .find(|(column, _)| column == name)
        .map_or(Value::Null, |(_, value)| rows::decode(value, Kind::Text))
}

fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        Value::from(n as i64)
    } else {
        json!(n)
    }
}

async fn stats(conn: &Connection, options: &Value) -> IpcResult {
    let (from, to) = (options.get("from"), options.get("to"));
    let mut sql = "SELECT COUNT(`id`) AS `count`, SUM(`duration`) AS `duration` FROM `recordings`"
        .to_string();
    let mut params = Vec::new();
    if truthy(from) && truthy(to) {
        sql.push_str(" WHERE `created_at` BETWEEN ?1 AND ?2");
        params = vec![bound(from)?, bound(to)?];
    }
    let rows = rows::query_rows(conn, &sql, params).await?;
    let get = |name: &str| match rows.first().map(|row| field(row, name)) {
        Some(Value::Null) | None => json!(0),
        Some(value) => value,
    };
    Ok(json!({ "count": get("count"), "duration": get("duration") }))
}

async fn group_by_date(conn: &Connection, options: &Value) -> IpcResult {
    let sql = "SELECT DATE(`created_at`) AS `date`, COUNT(`id`) AS `count` FROM `recordings` \
               WHERE `created_at` BETWEEN ?1 AND ?2 GROUP BY DATE(`created_at`) ORDER BY `date` ASC";
    let params = vec![bound(options.get("from"))?, bound(options.get("to"))?];
    let rows = rows::query_rows(conn, sql, params).await?;
    Ok(Value::Array(
        rows.iter()
            .map(|row| json!({ "date": field(row, "date"), "count": field(row, "count") }))
            .collect(),
    ))
}

async fn group_by_target(conn: &Connection, options: &Value) -> IpcResult {
    // The last 7 days by default; dayjs's `format()` drops the milliseconds.
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap_or_default();
    let default = |at: DateTime<Utc>| Value::String(at.to_rfc3339());
    let from = options
        .get("from")
        .cloned()
        .unwrap_or_else(|| default(now - Duration::days(7)));
    let to = options.get("to").cloned().unwrap_or_else(|| default(now));
    let sql = "SELECT DATE(r.`created_at`) AS `date`, r.`target_id` AS `target_id`, r.`target_type` AS `target_type`, \
               COUNT(r.`id`) AS `count`, SUM(r.`duration`) AS `duration`, \
               MAX(a.`name`) AS `audio_name`, MAX(a.`id`) AS `audio_id`, MAX(v.`name`) AS `video_name`, MAX(v.`id`) AS `video_id` \
               FROM `recordings` AS r \
               LEFT OUTER JOIN `audios` AS a ON r.`target_id` = a.`id` \
               LEFT OUTER JOIN `videos` AS v ON r.`target_id` = v.`id` \
               WHERE r.`created_at` BETWEEN ?1 AND ?2 \
               GROUP BY DATE(r.`created_at`), r.`target_id`, r.`target_type` \
               ORDER BY `date` DESC, `count` DESC, r.`target_id` ASC, r.`target_type` ASC";
    let params = vec![bound(Some(&from))?, bound(Some(&to))?];
    let mut out = Vec::new();
    for row in rows::query_rows(conn, sql, params).await? {
        let kind = field(&row, "target_type");
        let mut item = json!({
            "targetId": field(&row, "target_id"),
            "targetType": kind,
            "date": field(&row, "date"),
            "count": field(&row, "count"),
            "duration": field(&row, "duration"),
        });
        // `findTarget`: the joined Audio or Video, as `{ name, id }`.
        let side = match kind.as_str() {
            Some("Audio") => Some("audio"),
            Some("Video") => Some("video"),
            _ => None,
        };
        if let Some(side) = side {
            let id = field(&row, &format!("{side}_id"));
            if !id.is_null() {
                item["target"] = json!({ "name": field(&row, &format!("{side}_name")), "id": id });
            }
        }
        out.push(item);
    }
    Ok(Value::Array(out))
}

/// One `GROUP BY reference_id` bucket. The bare columns come from the row with the highest
/// assessment score, as SQLite picks them next to `MAX()`; with no score at all, from the last row.
struct Group {
    count: i64,
    duration: f64,
    best: Option<f64>,
    chosen: Map<String, Value>,
}

async fn per_reference(
    conn: &Connection,
    skip_deleted: bool,
    target_id: &Value,
    target_type: &Value,
) -> Result<BTreeMap<Option<i64>, Group>, String> {
    let sql = format!(
        "SELECT r.`reference_id` AS `reference_id`, r.`reference_text` AS `reference_text`, r.`target_id` AS `target_id`, \
         r.`target_type` AS `target_type`, r.`filename` AS `filename`, r.`duration` AS `duration`, \
         pa.`pronunciation_score` AS `score` \
         FROM `recordings` AS r LEFT OUTER JOIN `pronunciation_assessments` AS pa ON r.`id` = pa.`target_id` \
         WHERE r.`target_id` = ?1 AND r.`target_type` = ?2{} ORDER BY r.`rowid` ASC",
        if skip_deleted {
            " AND r.`deleted_at` IS NULL"
        } else {
            ""
        }
    );
    let params = vec![
        rows::encode(target_id, Kind::Text),
        rows::encode(target_type, Kind::Text),
    ];
    let mut groups: BTreeMap<Option<i64>, Group> = BTreeMap::new();
    for row in rows::query_rows(conn, &sql, params).await? {
        let reference = field(&row, "reference_id").as_i64();
        let score = field(&row, "score").as_f64();
        let group = groups.entry(reference).or_insert_with(|| Group {
            count: 0,
            duration: 0.0,
            best: None,
            chosen: Map::new(),
        });
        group.count += i64::from(reference.is_some());
        group.duration += field(&row, "duration").as_f64().unwrap_or(0.0);
        let takes_over = match (score, group.best) {
            (Some(score), Some(best)) => score > best,
            (Some(_), None) => true,
            (None, best) => best.is_none(),
        };
        if takes_over {
            group.best = score.or(group.best);
            group.chosen = row
                .iter()
                .map(|(name, _)| (name.clone(), field(&row, name)))
                .collect();
        }
    }
    Ok(groups)
}

async fn group_by_segment(conn: &Connection, target_id: &Value, target_type: &Value) -> IpcResult {
    let groups = per_reference(conn, false, target_id, target_type).await?;
    Ok(Value::Array(
        groups
            .into_iter()
            .map(|(reference, group)| {
                let chosen = |name: &str| group.chosen.get(name).cloned().unwrap_or(Value::Null);
                json!({
                    "targetId": chosen("target_id"),
                    "targetType": chosen("target_type"),
                    "referenceId": reference,
                    "referenceText": chosen("reference_text"),
                    "count": group.count,
                    "duration": number(group.duration),
                    "pronunciationAssessment": group
                        .best
                        .map_or(Value::Null, |score| json!({ "pronunciationScore": number(score) })),
                })
            })
            .collect(),
    ))
}

async fn stats_for_delete_bulk(conn: &Connection) -> IpcResult {
    let sql = "SELECT r.`id` AS `id`, pa.`id` AS `assessment`, pa.`pronunciation_score` AS `score` \
               FROM `recordings` AS r LEFT OUTER JOIN `pronunciation_assessments` AS pa ON r.`id` = pa.`target_id` \
               WHERE r.`deleted_at` IS NULL ORDER BY r.`created_at` DESC";
    let mut buckets: [Vec<Value>; 4] = Default::default();
    for row in rows::query_rows(conn, sql, vec![]).await? {
        let (id, assessment) = (field(&row, "id"), field(&row, "assessment"));
        // `null < 90` is true in JS, so an assessment without a score counts as low.
        let score = field(&row, "score").as_f64().unwrap_or(0.0);
        let missing = assessment.is_null();
        let flags = [
            missing,
            missing || score < 90.0,
            missing || score < 80.0,
            true,
        ];
        for (bucket, flag) in buckets.iter_mut().zip(flags) {
            if flag {
                bucket.push(id.clone());
            }
        }
    }
    let [no_assessment, below_90, below_80, all] = buckets;
    Ok(json!({
        "noAssessment": no_assessment,
        "scoreLessThan90": below_90,
        "scoreLessThan80": below_80,
        "all": all,
    }))
}

/// The best take of each reference line of the target, joined into one MP3 in the cache folder.
async fn export(
    backend: &Backend,
    conn: &Connection,
    target_id: &Value,
    target_type: &Value,
) -> IpcResult {
    let table = if target_type.as_str() == Some("Audio") {
        "audios"
    } else {
        "videos"
    };
    let target = rows::query_scalar(
        conn,
        &format!("SELECT `id` FROM `{table}` WHERE `id` = ?1"),
        vec![rows::encode(target_id, Kind::Text)],
    )
    .await?;
    if target.is_none() {
        return Err(t(NOT_FOUND, &[]));
    }
    let groups = per_reference(conn, true, target_id, target_type).await?;
    if groups.is_empty() {
        return Err(t(NOT_FOUND, &[]));
    }
    let mut inputs = Vec::new();
    for group in groups.values() {
        let file =
            recording_file(backend, &group.chosen)?.ok_or("The recording file is missing")?;
        inputs.push(file.to_string_lossy().into_owned());
    }
    let paths = MediaPaths::from_backend(backend)?;
    let output = paths
        .cache()?
        .join(format!(
            "{}-{}.mp3",
            target_type.as_str().unwrap_or_default(),
            target_id.as_str().unwrap_or_default()
        ))
        .to_string_lossy()
        .into_owned();
    let url = paths.path_to_enjoy_url(&output);
    blocking(move || Ffmpeg::new(paths)?.concat(&inputs, &output)).await?;
    Ok(Value::String(url))
}
