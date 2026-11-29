//! `segments` namespace (`src/main/db/handlers/segments-handler.ts`,
//! `src/main/db/models/segment.ts`).

use super::sequelize::{self, NULL_LENGTH, col, find_by_pk as find_row, now_iso, stamped, text};
use super::transcriptions;
use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{Column, Kind, Model};
use crate::ipc::IpcResult;
use md5::{Digest, Md5};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use turso::Connection;

pub const MODEL: Model = Model {
    table: "segments",
    columns: &[
        col("id", "id", Kind::Text),
        col("targetId", "target_id", Kind::Text),
        col("targetType", "target_type", Kind::Text),
        col("segmentIndex", "segment_index", Kind::Integer),
        col("md5", "md5", Kind::Text),
        col("caption", "caption", Kind::Json),
        col("startTime", "start_time", Kind::Real),
        col("endTime", "end_time", Kind::Real),
        col("syncedAt", "synced_at", Kind::Date),
        col("uploadedAt", "uploaded_at", Kind::Date),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

const MEDIA_COLUMNS: &[Column] = &[
    col("id", "id", Kind::Text),
    col("language", "language", Kind::Text),
    col("source", "source", Kind::Text),
    col("md5", "md5", Kind::Text),
    col("name", "name", Kind::Text),
    col("description", "description", Kind::Text),
    col("metadata", "metadata", Kind::Json),
    col("coverUrl", "cover_url", Kind::Text),
    col("recordingsCount", "recordings_count", Kind::Integer),
    col("recordingsDuration", "recordings_duration", Kind::Integer),
    col("syncedAt", "synced_at", Kind::Date),
    col("uploadedAt", "uploaded_at", Kind::Date),
    col("createdAt", "created_at", Kind::Date),
    col("updatedAt", "updated_at", Kind::Date),
];
// The audios and videos namespaces will own these models; segments only reads them
// for `target` and for the file to crop.
const AUDIO: Model = Model {
    table: "audios",
    columns: MEDIA_COLUMNS,
};
const VIDEO: Model = Model {
    table: "videos",
    columns: MEDIA_COLUMNS,
};

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !matches!(
        channel,
        "segments-create" | "segments-find" | "segments-find-all"
    ) {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let conn = backend.connected().await?.db.conn()?;
    let first = args.first().cloned().unwrap_or(Value::Null);
    match channel {
        "segments-create" => create(backend, &conn, &first).await.map(Value::Object),
        "segments-find" => find_by_pk(backend, &conn, &first).await.map(Value::Object),
        _ => find_all(backend, &conn, &first).await,
    }
}

/// `segment.toJSON()`: the getters first, `src` only when the cropped file exists.
pub fn to_json(user_data: Option<&Path>, mut values: Map<String, Value>) -> Map<String, Value> {
    let md5 = text(values.get("md5")).to_string();
    let file = user_data.map(|dir| dir.join("segments").join(format!("{md5}.mp3")));
    let src = match file {
        Some(file) if file.exists() => Value::String(format!("enjoy://library/segments/{md5}.mp3")),
        _ => Value::Null,
    };
    let mut out = Map::new();
    out.insert("isSynced".into(), stamped(&values, "syncedAt").into());
    out.insert("isUploaded".into(), stamped(&values, "uploadedAt").into());
    out.insert("src".into(), src);
    out.append(&mut values);
    out
}

/// `Segment.findByPk` / `findOne`. The `AfterFind` hook reads `.length` of the result, so
/// a miss throws a TypeError instead of returning null.
pub async fn find_by_pk(
    backend: &Backend,
    conn: &Connection,
    id: &Value,
) -> Result<Map<String, Value>, String> {
    let values = find_row(conn, &MODEL, id).await?.ok_or(NULL_LENGTH)?;
    Ok(to_json(backend.user_data_path()?.as_deref(), values))
}

async fn find_all(backend: &Backend, conn: &Connection, params: &Value) -> IpcResult {
    let mut filter = Map::new();
    for attr in ["targetId", "targetType", "segmentIndex"] {
        let value = params
            .get(attr)
            .ok_or_else(|| format!("WHERE parameter \"{attr}\" has invalid \"undefined\" value"))?;
        filter.insert(attr.into(), value.clone());
    }
    let rows = Find::default()
        .where_object(&MODEL, Some(&Value::Object(filter)))?
        .all(conn, &MODEL)
        .await?;
    let user_data = backend.user_data_path()?;
    let mut out = Vec::new();
    for row in rows {
        let values = MODEL.to_json(&row);
        let target_id = values.get("targetId").cloned().unwrap_or(Value::Null);
        let media = match text(values.get("targetType")) {
            "Audio" => Some((AUDIO, "audios")),
            "Video" => Some((VIDEO, "videos")),
            _ => None,
        };
        let mut segment = to_json(user_data.as_deref(), values);
        if let Some((model, folder)) = media
            && let Some(target) = find_row(conn, &model, &target_id).await?
        {
            let target = media_json(user_data.as_deref(), folder, target)?;
            segment.insert("target".into(), Value::Object(target));
        }
        out.push(Value::Object(segment));
    }
    Ok(Value::Array(out))
}

/// `audio.toJSON()` / `video.toJSON()` as `target`; the transcription is not loaded, so
/// `transcribing` and `transcribed` are false.
fn media_json(
    user_data: Option<&Path>,
    folder: &str,
    mut values: Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let video = folder == "videos";
    let md5 = text(values.get("md5")).to_string();
    let metadata = values.get("metadata").cloned().unwrap_or(Value::Null);
    let extname = extname(&values);
    let exists = |name: String| user_data.is_some_and(|dir| dir.join(folder).join(&name).exists());
    let compressed = format!("{md5}.compressed.{}", if video { "mp4" } else { "mp3" });
    let original = format!("{md5}{extname}");
    let src = if exists(compressed.clone()) {
        Value::String(format!("enjoy://library/{folder}/{compressed}"))
    } else if exists(original.clone()) {
        Value::String(format!("enjoy://library/{folder}/{original}"))
    } else {
        Value::Null
    };
    if metadata.is_null() {
        return Err("Cannot read properties of null (reading 'duration')".into());
    }
    let mut out = Map::new();
    out.insert("isSynced".into(), stamped(&values, "syncedAt").into());
    out.insert(
        "isUploaded".into(),
        values
            .get("uploadedAt")
            .is_some_and(|at| !at.is_null())
            .into(),
    );
    out.insert("transcribing".into(), false.into());
    out.insert("transcribed".into(), false.into());
    out.insert("src".into(), src);
    if let Some(duration) = metadata.get("duration") {
        out.insert("duration".into(), duration.clone());
    }
    out.insert(
        "mediaType".into(),
        Value::String(if video { "Video" } else { "Audio" }.into()),
    );
    out.insert("filename".into(), Value::String(original));
    out.append(&mut values);
    Ok(out)
}

/// `Segment.generate`: crop the caption's span out of the media with ffmpeg, name the
/// clip by its md5, and store the row under an id derived from the user and the md5.
async fn create(
    backend: &Backend,
    conn: &Connection,
    params: &Value,
) -> Result<Map<String, Value>, String> {
    let field = |attr: &str| params.get(attr).cloned().unwrap_or(Value::Null);
    let (target_id, target_type, segment_index) = (
        field("targetId"),
        field("targetType"),
        field("segmentIndex"),
    );
    let (model, folder) = match target_type.as_str() {
        Some("Video") => (VIDEO, "videos"),
        Some("Audio") => (AUDIO, "audios"),
        _ => return Err("Invalid targetType".into()),
    };
    let target = find_row(conn, &model, &target_id).await?;
    let transcription = transcriptions::find_by_target(backend, conn, &target_id, &target_type)
        .await?
        .ok_or("Transcription not found")?;
    let result = transcription.get("result").unwrap_or(&Value::Null);
    if result.is_null() {
        return Err("Cannot read properties of null (reading 'timeline')".into());
    }
    let timeline = result.get("timeline").ok_or_else(|| {
        format!(
            "Cannot read properties of undefined (reading '{}')",
            segment_index
                .as_i64()
                .map_or("undefined".into(), |n| n.to_string())
        )
    })?;
    let caption = segment_index
        .as_u64()
        .and_then(|index| timeline.get(usize::try_from(index).ok()?))
        .filter(|caption| !caption.is_null())
        .ok_or("Caption not found")?
        .clone();
    let target = target.ok_or("Cannot read properties of null (reading 'md5')")?;
    let target_md5 = text(target.get("md5"));
    let user_data = backend.user_data_path()?;
    let input = media_file(user_data.as_deref(), folder, &target)
        .ok_or("The media file of the segment's target does not exist")?;
    let number = |attr: &str| caption.get(attr).and_then(Value::as_f64);
    let (Some(start), Some(end)) = (number("startTime"), number("endTime")) else {
        return Err("Cannot read properties of undefined (reading 'toString')".into());
    };

    let cache = backend.library_path()?.join("cache");
    std::fs::create_dir_all(&cache).map_err(|error| error.to_string())?;
    let output = cache.join(format!(
        "{target_md5}-{}.mp3",
        segment_index.as_i64().unwrap_or(0)
    ));
    crop(&input, start, end, &output).await?;

    let md5 = format!(
        "{:x}",
        Md5::digest(std::fs::read(&output).map_err(|error| error.to_string())?)
    );
    let user_id = match backend.settings.get("user.id")? {
        Some(Value::String(id)) => id,
        Some(other) => other.to_string(),
        None => "undefined".into(),
    };
    let id = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        format!("{user_id}/{md5}").as_bytes(),
    );
    let dir = user_data
        .clone()
        .ok_or("Db path is not ready")?
        .join("segments");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let destination = dir.join(format!("{md5}.mp3"));
    if std::fs::rename(&output, &destination).is_err() {
        std::fs::copy(&output, &destination).map_err(|error| error.to_string())?;
        let _ = std::fs::remove_file(&output);
    }

    let now = Value::String(now_iso());
    let record = Map::from_iter([
        ("id".to_string(), Value::String(id.to_string())),
        ("targetId".into(), target_id),
        ("targetType".into(), target_type),
        ("segmentIndex".into(), segment_index),
        ("md5".into(), Value::String(md5)),
        ("startTime".into(), field_of(&caption, "startTime")),
        ("endTime".into(), field_of(&caption, "endTime")),
        ("caption".into(), caption),
        ("createdAt".into(), now.clone()),
        ("updatedAt".into(), now),
    ]);
    sequelize::insert(conn, &MODEL, &record).await?;
    Ok(to_json(user_data.as_deref(), record))
}

fn field_of(object: &Value, attr: &str) -> Value {
    object.get(attr).cloned().unwrap_or(Value::Null)
}

/// `extname`: the metadata's, else the source file's, else none.
fn extname(media: &Map<String, Value>) -> String {
    match media
        .get("metadata")
        .and_then(|m| m.get("extname")?.as_str())
    {
        Some(extname) if !extname.is_empty() => extname.to_string(),
        _ => Path::new(text(media.get("source")))
            .extension()
            .map_or(String::new(), |ext| format!(".{}", ext.to_string_lossy())),
    }
}

/// `target.filePath`: the compressed file when it exists, else the original.
fn media_file(
    user_data: Option<&Path>,
    folder: &str,
    target: &Map<String, Value>,
) -> Option<PathBuf> {
    let dir = user_data?.join(folder);
    let md5 = text(target.get("md5"));
    let extension = if folder == "videos" { "mp4" } else { "mp3" };
    [
        dir.join(format!("{md5}.compressed.{extension}")),
        dir.join(format!("{md5}{}", extname(target))),
    ]
    .into_iter()
    .find(|file| file.exists())
}

/// shortcut: finds ffmpeg through `ENJOY_FFMPEG`, then an `ffmpeg-static` in a
/// `node_modules` above this crate (the checkout, or the main checkout when this is
/// a linked one), then PATH. The clip's md5 depends on the ffmpeg build (the recording
/// used ffmpeg-static 6.0); the ffmpeg unit (W3.1) replaces this with the bundled binary.
fn ffmpeg_binary() -> PathBuf {
    if let Some(path) = std::env::var_os("ENJOY_FFMPEG") {
        return path.into();
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .flat_map(|dir| {
            [
                dir.join("node_modules/ffmpeg-static/ffmpeg"),
                dir.join("enjoy/node_modules/ffmpeg-static/ffmpeg"),
            ]
        })
        .find(|candidate| candidate.exists())
        .unwrap_or_else(|| "ffmpeg".into())
}

/// `FfmpegWrapper.crop`: the same arguments fluent-ffmpeg builds.
async fn crop(input: &Path, start: f64, end: f64, output: &Path) -> Result<(), String> {
    let (input, output) = (input.to_path_buf(), output.to_path_buf());
    // JS prints 0.4 and 1 for numbers; Rust's `Display` for f64 does the same.
    let (start, end) = (start.to_string(), end.to_string());
    let result = tauri::async_runtime::spawn_blocking(move || {
        std::process::Command::new(ffmpeg_binary())
            .args(["-y", "-protocol_whitelist", "file,pipe", "-i"])
            .arg(&input)
            .args(["-ss", &start, "-to", &end])
            .arg(&output)
            .output()
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| format!("Failed to start ffmpeg: {error}"))?;
    if result.status.success() {
        return Ok(());
    }
    let log = String::from_utf8_lossy(&result.stderr);
    Err(format!(
        "ffmpeg exited with {}: {}",
        result.status,
        log.lines().last().unwrap_or_default()
    ))
}
