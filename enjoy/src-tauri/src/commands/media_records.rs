//! The `Audio` and `Video` models (`src/main/db/models/{audio,video}.ts`) behind the
//! `audios` and `videos` namespaces. The two models are the same shape; they differ in
//! the folder, the compressed extension, how `transcribed` is derived, and the cover job
//! only videos have. Importing a file of the other kind hands over to that kind's model,
//! as `buildFromLocalFile` does.

use super::collections;
use super::sequelize::{self, changed, col, content_id, now_iso, stamped, text, truthy};
use super::transcriptions;
use crate::backend::{Backend, Connected, EventSink, notify};
use crate::db::query::Find;
use crate::db::rows::{self, Column, Kind, Model};
use crate::i18n::t;
use crate::ipc::IpcResult;
use crate::media::{ffmpeg::Ffmpeg, paths::MediaPaths};
use md5::{Digest, Md5};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use turso::Connection;

const COLUMNS: &[Column] = &[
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

pub struct Media {
    /// The model name events carry, and the `targetType` of its transcriptions and recordings.
    pub kind: &'static str,
    /// The i18n key segment: `models.<key>.notFound`.
    key: &'static str,
    /// The library folder, and the path segment of `enjoy://library/<folder>/...`.
    pub folder: &'static str,
    /// The extension of the compressed copy.
    compressed: &'static str,
    /// `AudioFormats` / `VideoFormats` in `src/constants`.
    formats: &'static [&'static str],
    pub model: Model,
}

pub const AUDIO: Media = Media {
    kind: "Audio",
    key: "audio",
    folder: "audios",
    compressed: "mp3",
    formats: &["mp3", "wav", "ogg", "flac", "m4a", "wma", "aac"],
    model: Model {
        table: "audios",
        columns: COLUMNS,
    },
};

pub const VIDEO: Media = Media {
    kind: "Video",
    key: "video",
    folder: "videos",
    compressed: "mp4",
    formats: &["mp4", "mkv", "avi", "mov", "wmv", "flv", "webm"],
    model: Model {
        table: "videos",
        columns: COLUMNS,
    },
};

/// `_options.attributes` of an instance: the columns, the virtual getters, then the timestamps.
const ATTRIBUTES: [&str; 22] = [
    "id",
    "language",
    "source",
    "md5",
    "name",
    "description",
    "metadata",
    "coverUrl",
    "recordingsCount",
    "recordingsDuration",
    "syncedAt",
    "uploadedAt",
    "isSynced",
    "isUploaded",
    "transcribing",
    "transcribed",
    "src",
    "duration",
    "mediaType",
    "filename",
    "createdAt",
    "updatedAt",
];

impl Media {
    fn is_video(&self) -> bool {
        self.kind == "Video"
    }

    /// `t("models.<key>.<name>", vars)`
    pub fn message(&self, name: &str, vars: &[(&str, &str)]) -> String {
        t(&format!("models.{}.{name}", self.key), vars)
    }
}

/// `extname`: the metadata's, else the source's, else none.
fn extname(data: &Map<String, Value>) -> String {
    match data
        .get("metadata")
        .and_then(|metadata| metadata.get("extname")?.as_str())
    {
        Some(extname) if !extname.is_empty() => extname.to_string(),
        _ => Path::new(text(data.get("source")))
            .extension()
            .map_or(String::new(), |ext| format!(".{}", ext.to_string_lossy())),
    }
}

/// `filePath`: the compressed copy when it exists, else the original.
pub fn file_path(
    user_data: Option<&Path>,
    m: &Media,
    data: &Map<String, Value>,
) -> Option<PathBuf> {
    let dir = user_data?.join(m.folder);
    let md5 = text(data.get("md5"));
    [
        dir.join(format!("{md5}.compressed.{}", m.compressed)),
        dir.join(format!("{md5}{}", extname(data))),
    ]
    .into_iter()
    .find(|file| file.exists())
}

/// `toJSON()`: the virtual getters, then the stored columns. `transcription` is the
/// included row (`Some(Null)` for none), or `None` when the query did not include it.
pub fn to_json(
    user_data: Option<&Path>,
    m: &Media,
    data: &Map<String, Value>,
    transcription: Option<&Value>,
) -> Result<Map<String, Value>, String> {
    let metadata = data.get("metadata").unwrap_or(&Value::Null);
    if metadata.is_null() {
        return Err("Cannot read properties of null (reading 'duration')".into());
    }
    let transcribed = if m.is_video() {
        transcription.and_then(|row| row.get("state")) == Some(&Value::from("finished"))
    } else {
        transcription
            .and_then(|row| row.get("result"))
            .is_some_and(truthy)
    };
    let src = file_path(user_data, m, data).map(|file| {
        let name = file.file_name().map(|name| name.to_string_lossy());
        format!("enjoy://library/{}/{}", m.folder, name.unwrap_or_default())
    });
    let mut out = Map::new();
    out.insert("isSynced".into(), stamped(data, "syncedAt").into());
    out.insert(
        "isUploaded".into(),
        data.get("uploadedAt").is_some_and(truthy).into(),
    );
    out.insert(
        "transcribing".into(),
        (transcription.and_then(|row| row.get("state")) == Some(&Value::from("processing"))).into(),
    );
    out.insert("transcribed".into(), transcribed.into());
    out.insert("src".into(), src.map_or(Value::Null, Value::String));
    if let Some(duration) = metadata.get("duration") {
        out.insert("duration".into(), duration.clone());
    }
    out.insert("mediaType".into(), m.kind.into());
    out.insert(
        "filename".into(),
        format!("{}{}", text(data.get("md5")), extname(data)).into(),
    );
    if let Some(row) = transcription {
        out.insert("transcription".into(), row.clone());
    }
    out.extend(data.clone());
    Ok(out)
}

fn user_data(backend: &Backend) -> Result<PathBuf, String> {
    backend
        .user_data_path()?
        .ok_or_else(|| "The user data path is not set".to_string())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())
}

/// `hashFile(path, { algo: "md5" })`
fn hash_file(path: &str) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    let (mut hash, mut buffer) = (Md5::new(), vec![0; 64 * 1024]);
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&buffer[..read]);
    }
}

/// What `buildFromLocalFile` takes beyond the path; `None` is JavaScript `undefined`.
pub struct Params {
    pub name: Option<Value>,
    pub description: Option<Value>,
    pub source: Option<Value>,
    pub cover_url: Option<Value>,
    pub compressing: bool,
}

/// `Audio.buildFromLocalFile` / `Video.buildFromLocalFile`: copy or compress the file into
/// the library, probe it, and store the row. Returns the model the file ended up in.
pub async fn build_from_local_file(
    backend: &Backend,
    conn: &Connection,
    from: &Media,
    file: &str,
    params: &Params,
) -> Result<(&'static Media, Map<String, Value>), String> {
    let shown = [("file", file)];
    if fs::File::open(file).is_err() {
        return Err(from.message("fileNotFound", &shown));
    }
    let ext = Path::new(file)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let m = [&AUDIO, &VIDEO]
        .into_iter()
        .find(|m| m.formats.contains(&ext.as_str()))
        .ok_or_else(|| from.message("fileNotSupported", &shown))?;

    let md5 = {
        let file = file.to_string();
        blocking(move || hash_file(&file)).await??
    };
    let found = Find::default().eq(&m.model, "md5", &md5.clone().into())?;
    if let Some(row) = found.first(conn, &m.model).await? {
        let mut data = m.model.to_json(&row);
        data.insert("updatedAt".into(), now_iso().into());
        let changes = Map::from_iter([("updatedAt".to_string(), data["updatedAt"].clone())]);
        sequelize::update(conn, &m.model, &data["id"], &changes).await?;
        let user_data = backend.user_data_path()?;
        let record = to_json(user_data.as_deref(), m, &data, None)?;
        backend.notify(m.kind, &data["id"], "update", Value::Object(record));
        return Ok((m, data));
    }

    let id = content_id(backend, &md5)?;
    let user_data = user_data(backend)?;
    let dir = user_data.join(m.folder);
    let extname = format!(".{ext}");
    let dest = dir.join(if params.compressing {
        format!("{md5}.compressed.{}", m.compressed)
    } else {
        format!("{md5}{extname}")
    });
    let paths = MediaPaths::from_backend(backend)?;
    let attempt = {
        let (file, dest, extname, compressing) = (
            file.to_string(),
            dest.clone(),
            extname.clone(),
            params.compressing,
        );
        blocking(move || -> Result<Map<String, Value>, String> {
            fs::create_dir_all(dest.parent().unwrap_or(Path::new("")))
                .map_err(|error| error.to_string())?;
            let ffmpeg = Ffmpeg::new(paths)?;
            let probed = ffmpeg.generate_metadata(&file)?;
            let mut metadata = Map::from_iter([("extname".to_string(), extname.into())]);
            if let Value::Object(entries) = &probed {
                metadata.extend(entries.clone());
            }
            if let Some(duration) = probed.pointer("/format/duration") {
                metadata.insert("duration".into(), duration.clone());
            }
            let output = dest.display().to_string();
            if !compressing {
                fs::copy(&file, &dest).map_err(|error| error.to_string())?;
            } else if m.is_video() {
                ffmpeg.compress_video(&file, &output)?;
            } else {
                ffmpeg.compress_audio(&file, &output)?;
            }
            fs::File::open(&dest).map_err(|error| error.to_string())?;
            Ok(metadata)
        })
        .await
    };
    let Ok(Ok(metadata)) = attempt else {
        return Err(m.message("failedToCopyFile", &shown));
    };

    // `path.basename(filePath, extname)`: only an exact-case suffix is stripped.
    let name = params.name.clone().unwrap_or_else(|| {
        let base = Path::new(file)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        start_case(base.strip_suffix(&extname).unwrap_or(&base)).into()
    });
    let now = Value::String(now_iso());
    let mut data = Map::new();
    data.insert("id".into(), id.into());
    data.extend(
        params
            .source
            .clone()
            .map(|value| ("source".to_string(), value)),
    );
    data.insert("md5".into(), md5.into());
    data.insert("name".into(), name);
    for (attr, value) in [
        ("description", &params.description),
        ("coverUrl", &params.cover_url),
    ] {
        data.extend(value.clone().map(|value| (attr.to_string(), value)));
    }
    data.insert("metadata".into(), Value::Object(metadata));
    data.insert("recordingsCount".into(), 0.into());
    data.insert("recordingsDuration".into(), 0.into());
    data.insert("createdAt".into(), now.clone());
    data.insert("updatedAt".into(), now);
    if let Err(error) = sequelize::insert(conn, &m.model, &data).await {
        let _ = fs::remove_file(&dest);
        return Err(error);
    }
    let record = to_json(Some(&user_data), m, &data, None)?;
    backend.notify(m.kind, &data["id"], "create", Value::Object(record));
    if m.is_video() {
        ensure_cover(backend, &mut data, None).await;
    }
    Ok((m, data))
}

/// lodash `startCase`: words capitalized and joined by spaces.
/// shortcut: no ordinal words (`1st`) and every non-ASCII letter counts as lower case
/// (lodash's Unicode word rules differ for some scripts); add them if a file name shows it.
pub fn start_case(text: &str) -> String {
    #[derive(PartialEq, Clone, Copy)]
    enum Class {
        Break,
        Upper,
        Lower,
        Digit,
    }
    let classify = |c: char| match c {
        c if c.is_ascii_digit() => Class::Digit,
        c if c.is_ascii_uppercase() => Class::Upper,
        c if c.is_ascii_lowercase() => Class::Lower,
        c if c.is_ascii() => Class::Break,
        c if c.is_whitespace() => Class::Break,
        c if c.is_uppercase() => Class::Upper,
        _ => Class::Lower,
    };
    let chars: Vec<(char, Class)> = text.chars().map(|c| (c, classify(c))).collect();
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut previous = Class::Break;
    for (index, &(c, class)) in chars.iter().enumerate() {
        let next = chars.get(index + 1).map(|&(_, class)| class);
        let boundary = match (previous, class) {
            (_, Class::Break) => true,
            (Class::Lower, Class::Upper) => true,
            (Class::Digit, Class::Lower | Class::Upper) => true,
            (Class::Lower | Class::Upper, Class::Digit) => true,
            (Class::Upper, Class::Upper) => next == Some(Class::Lower),
            _ => false,
        };
        if boundary && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        if class != Class::Break {
            current.push(c);
        }
        previous = class;
    }
    words.extend((!current.is_empty()).then_some(current));
    let upper_first = |word: String| {
        let mut chars = word.chars();
        chars.next().map_or(String::new(), |first| {
            first.to_uppercase().chain(chars).collect()
        })
    };
    words
        .into_iter()
        .map(upper_first)
        .collect::<Vec<_>>()
        .join(" ")
}

/// JavaScript `Number.prototype.toFixed(2)`: ties round up, unlike Rust's `{:.2}`.
fn to_fixed_2(value: f64) -> String {
    let exact = format!("{:.40}", value.abs());
    let (whole, fraction) = exact.split_once('.').unwrap_or((&exact, ""));
    let hundredths = format!("{whole}{}", &fraction[..2])
        .parse::<u128>()
        .unwrap_or(0)
        + u128::from(fraction.as_bytes()[2] >= b'5');
    let sign = if value < 0.0 && hundredths > 0 {
        "-"
    } else {
        ""
    };
    format!("{sign}{}.{:02}", hundredths / 100, hundredths % 100)
}

/// `startTime.toFixed(2)` on whatever the renderer sent.
fn fixed_time(params: &Value, attr: &str) -> Result<(f64, String), String> {
    match params.get(attr) {
        Some(Value::Number(n)) => {
            let value = n.as_f64().unwrap_or(0.0);
            Ok((value, to_fixed_2(value)))
        }
        Some(Value::Null) => Err("Cannot read properties of null (reading 'toFixed')".into()),
        None => Err("Cannot read properties of undefined (reading 'toFixed')".into()),
        Some(_) => Err(format!("{attr}.toFixed is not a function")),
    }
}

/// `audio.crop` / `video.crop` and the handler's `pathToEnjoyUrl`: the span as an mp3 in the cache.
pub async fn crop(
    backend: &Backend,
    conn: &Connection,
    m: &Media,
    id: &Value,
    params: &Value,
) -> IpcResult {
    let data = sequelize::find_by_pk(conn, &m.model, id)
        .await?
        .ok_or_else(|| m.message("notFound", &[]))?;
    let (start, start_text) = fixed_time(params, "startTime")?;
    let (end, end_text) = fixed_time(params, "endTime")?;
    let user_data = backend.user_data_path()?;
    let name = match data.get("name") {
        Some(Value::String(name)) => name.clone(),
        _ => "null".into(),
    };
    let input = file_path(user_data.as_deref(), m, &data)
        .ok_or("The media file of this record does not exist")?;
    let paths = MediaPaths::from_backend(backend)?;
    let output = paths
        .cache()?
        .join(format!("{name}({start_text}s-{end_text}).mp3"));
    let (input, output) = (input.display().to_string(), output.display().to_string());
    let ffmpeg = Ffmpeg::new(paths.clone())?;
    let output = blocking(move || ffmpeg.crop(&input, start, end, &output)).await??;
    Ok(Value::String(paths.path_to_enjoy_url(&output)))
}

/// A row with the transcription `findAll` includes (`Null` when it has none).
pub struct Loaded {
    pub data: Map<String, Value>,
    pub transcription: Value,
}

/// `Model.findAll` as the handlers call it: `query` is a name search, `where` an equality
/// filter, `order` defaults to the latest update, and `limit` and `offset` page.
pub async fn find_all(
    conn: &Connection,
    m: &Media,
    options: &Value,
) -> Result<Vec<Loaded>, String> {
    let query = options
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut filter = options.get("where").cloned().unwrap_or(Value::Null);
    if !query.is_empty()
        && let Value::Object(map) = &mut filter
    {
        map.remove("name");
    }
    let mut find = Find::default().where_object(&m.model, Some(&filter))?;
    if !query.is_empty() {
        find.clauses.push("`name` LIKE ?".into());
        find.params.push(format!("%{query}%").into());
    }
    // Inside a collection the user's order wins; its params follow the WHERE ones, as the
    // ORDER BY text does.
    find = if let Some(collection) = options.get("collectionId").filter(|id| !id.is_null()) {
        let collection = rows::encode(collection, Kind::Text);
        find.clauses.push(
            "`id` IN (SELECT `target_id` FROM `collection_items` WHERE `collection_id` = ?)"
                .into(),
        );
        find.order.push(format!(
            "(SELECT `position` FROM `collection_items` WHERE `collection_id` = ? AND `target_id` = `{}`.`id`)",
            m.model.table
        ));
        find.params.extend([collection.clone(), collection]);
        find
    } else {
        match options.get("order") {
            Some(order) => find.order_value(&m.model, Some(order))?,
            None => find.order_by(&m.model, "updatedAt", "DESC")?,
        }
    }
    .page(options.get("limit"), options.get("offset"));
    let mut loaded = Vec::new();
    for row in find.all(conn, &m.model).await? {
        let data = m.model.to_json(&row);
        let transcription = Find::default()
            .eq(&transcriptions::MODEL, "targetId", &data["id"])?
            .eq(&transcriptions::MODEL, "targetType", &m.kind.into())?
            .first(conn, &transcriptions::MODEL)
            .await?
            .map_or(Value::Null, |row| {
                Value::Object(transcriptions::to_json(transcriptions::MODEL.to_json(&row)))
            });
        loaded.push(Loaded {
            data,
            transcription,
        });
    }
    Ok(loaded)
}

pub async fn find_one(
    backend: &Backend,
    conn: &Connection,
    m: &Media,
    filter: &Value,
) -> IpcResult {
    let find = Find::default().where_object(&m.model, Some(filter))?;
    let Some(row) = find.first(conn, &m.model).await? else {
        return Ok(Value::Null);
    };
    let user_data = backend.user_data_path()?;
    let data = m.model.to_json(&row);
    Ok(Value::Object(to_json(
        user_data.as_deref(),
        m,
        &data,
        None,
    )?))
}

/// `instance.update({name, description, metadata, language, coverUrl, source})` after
/// `findByPk`. Returns the stored values, and sends the `AfterUpdate` event when anything changed.
pub async fn update(
    backend: &Backend,
    conn: &Connection,
    m: &Media,
    id: &Value,
    params: &Value,
) -> Result<Value, String> {
    let mut data = sequelize::find_by_pk(conn, &m.model, id)
        .await?
        .ok_or_else(|| m.message("notFound", &[]))?;
    let mut changes: Map<String, Value> = [
        "name",
        "description",
        "metadata",
        "language",
        "coverUrl",
        "source",
    ]
    .into_iter()
    .filter_map(|attr| Some((attr.to_string(), params.get(attr)?.clone())))
    .filter(|(attr, new)| changed(data.get(attr), new))
    .collect();
    if !changes.is_empty() {
        changes.insert("updatedAt".into(), now_iso().into());
        sequelize::update(conn, &m.model, &data["id"], &changes).await?;
        data.extend(changes);
        let user_data = backend.user_data_path()?;
        let record = to_json(user_data.as_deref(), m, &data, None)?;
        backend.notify(m.kind, &data["id"], "update", Value::Object(record));
    }
    Ok(sequelize::raw_instance(&data, &ATTRIBUTES))
}

/// `destroy` after `findByPk`: the instance as it was.
pub async fn destroy(backend: &Backend, conn: &Connection, m: &Media, id: &Value) -> IpcResult {
    let data = sequelize::find_by_pk(conn, &m.model, id)
        .await?
        .ok_or_else(|| m.message("notFound", &[]))?;
    destroy_row(backend, conn, m, &data).await?;
    Ok(sequelize::raw_instance(&data, &ATTRIBUTES))
}

/// The row delete and its `AfterDestroy` hooks: notify, remove the files, and delete the
/// recordings and (for audio only) the transcriptions that point at it.
async fn destroy_row(
    backend: &Backend,
    conn: &Connection,
    m: &Media,
    data: &Map<String, Value>,
) -> Result<(), String> {
    let id = &data["id"];
    rows::execute(
        conn,
        &format!("DELETE FROM `{}` WHERE `id` = ?", m.model.table),
        vec![rows::encode(id, Kind::Text)],
    )
    .await?;
    let user_data = backend.user_data_path()?;
    if let Ok(record) = to_json(user_data.as_deref(), m, data, None) {
        backend.notify(m.kind, id, "destroy", Value::Object(record));
    }
    if let Some(file) = file_path(user_data.as_deref(), m, data) {
        let _ = fs::remove_file(file);
    }
    if m.is_video()
        && let Some(dir) = &user_data
    {
        let _ = fs::remove_file(
            dir.join(m.folder)
                .join(format!("{}.jpg", text(data.get("md5")))),
        );
    }
    collections::forget_target(conn, id).await?;
    let tables: &[&str] = if m.is_video() {
        &["recordings"]
    } else {
        &["recordings", "transcriptions"]
    };
    for table in tables {
        rows::execute(
            conn,
            &format!("DELETE FROM `{table}` WHERE `target_id` = ? AND `target_type` = ?"),
            vec![rows::encode(id, Kind::Text), m.kind.into()],
        )
        .await?;
    }
    Ok(())
}

/// `cleanUp`: drop every row whose media file is gone.
pub async fn clean_up(backend: &Backend, conn: &Connection, m: &Media) -> IpcResult {
    let user_data = backend.user_data_path()?;
    for row in Find::default().all(conn, &m.model).await? {
        let data = m.model.to_json(&row);
        if file_path(user_data.as_deref(), m, &data).is_none() {
            destroy_row(backend, conn, m, &data).await?;
        }
    }
    Ok(Value::Null)
}

/// `coversInFlight`: videos whose cover is being made.
static COVERS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

#[cfg(test)]
pub fn covers_in_flight() -> usize {
    COVERS.lock().unwrap_or_else(PoisonError::into_inner).len()
}

/// `video.ensureCover`: local files have no cover, so grab a frame in the background and
/// store its URL. `transcription` is what the row was loaded with, which its event carries.
/// When the frame is already there, the instance takes the URL at once (Sequelize's `update`
/// sets it before it saves), so `data` is what the caller returns.
pub async fn ensure_cover(
    backend: &Backend,
    data: &mut Map<String, Value>,
    transcription: Option<Value>,
) {
    let id = text(data.get("id")).to_string();
    if data.get("coverUrl").is_some_and(truthy) {
        return;
    }
    let Ok(Some(user_data)) = backend.user_data_path() else {
        return;
    };
    let Some(file) = file_path(Some(&user_data), &VIDEO, data) else {
        return;
    };
    let (Ok(connected), Ok(paths)) = (backend.connected().await, MediaPaths::from_backend(backend))
    else {
        return;
    };
    if !COVERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id.clone())
    {
        return;
    }
    if user_data.join("videos").join(cover_name(data)).exists() {
        set_cover(data);
    }
    let job = CoverJob {
        events: backend.events.clone(),
        connected,
        paths,
        user_data,
        file,
        data: data.clone(),
        transcription,
    };
    tauri::async_runtime::spawn(async move {
        if let Err(error) = job.run().await {
            eprintln!("[videos] failed to generate the cover of {id}: {error}");
        }
        COVERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    });
}

fn cover_name(data: &Map<String, Value>) -> String {
    format!("{}.jpg", text(data.get("md5")))
}

fn set_cover(data: &mut Map<String, Value>) {
    let url = format!("enjoy://library/videos/{}", cover_name(data));
    data.insert("coverUrl".into(), url.into());
    data.insert("updatedAt".into(), now_iso().into());
}

struct CoverJob {
    events: EventSink,
    connected: Arc<Connected>,
    paths: MediaPaths,
    user_data: PathBuf,
    file: PathBuf,
    data: Map<String, Value>,
    transcription: Option<Value>,
}

impl CoverJob {
    async fn run(mut self) -> Result<(), String> {
        let cover = self.user_data.join("videos").join(cover_name(&self.data));
        if !cover.exists() {
            let (file, output) = (self.file.display().to_string(), cover.display().to_string());
            let ffmpeg = Ffmpeg::new(self.paths.clone())?;
            blocking(move || ffmpeg.generate_cover(&file, &output)).await??;
            set_cover(&mut self.data);
        }
        let changes = Map::from_iter(
            ["coverUrl", "updatedAt"].map(|attr| (attr.to_string(), self.data[attr].clone())),
        );
        let conn = self.connected.db.conn()?;
        sequelize::update(&conn, &VIDEO.model, &self.data["id"], &changes).await?;
        let record = to_json(
            Some(&self.user_data),
            &VIDEO,
            &self.data,
            self.transcription.as_ref(),
        )?;
        let id = &self.data["id"];
        notify(
            &self.events,
            VIDEO.kind,
            id,
            "update",
            Value::Object(record),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_case_matches_lodash() {
        for (input, expected) in [
            ("one-second", "One Second"),
            ("my_audio-clip2", "My Audio Clip 2"),
            ("fooBar", "Foo Bar"),
            ("XMLHttpRequest", "XML Http Request"),
            ("--foo-bar--", "Foo Bar"),
            ("__FOO_BAR__", "FOO BAR"),
            ("Ep.1 Intro", "Ep 1 Intro"),
            ("", ""),
        ] {
            assert_eq!(start_case(input), expected, "{input}");
        }
    }

    #[test]
    fn to_fixed_rounds_ties_up_like_javascript() {
        assert_eq!(to_fixed_2(0.1), "0.10");
        assert_eq!(to_fixed_2(0.125), "0.13");
        assert_eq!(to_fixed_2(1.0), "1.00");
        assert_eq!(to_fixed_2(12.345), "12.35");
        assert_eq!(to_fixed_2(-0.5), "-0.50");
    }
}
