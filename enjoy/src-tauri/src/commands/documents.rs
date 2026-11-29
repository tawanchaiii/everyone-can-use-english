//! `documents` namespace (`src/main/db/handlers/documents-handler.ts`,
//! `src/main/db/models/document.ts`).

use crate::backend::Backend;
use crate::db::query::Find;
use crate::db::rows::{self, Column, Kind, Model};
use crate::i18n::t;
use crate::ipc::{IpcResult, json};
use chrono::{DateTime, SecondsFormat, Utc};
use md5::{Digest, Md5};
use serde_json::{Map, Value, json as value};
use std::fs;
use std::path::{Path, PathBuf};
use turso::Connection;

const fn col(attr: &'static str, column: &'static str, kind: Kind) -> Column {
    Column { attr, column, kind }
}

const DOCUMENT: Model = Model {
    table: "documents",
    columns: &[
        col("id", "id", Kind::Text),
        col("language", "language", Kind::Text),
        col("md5", "md5", Kind::Text),
        col("title", "title", Kind::Text),
        col("coverUrl", "cover_url", Kind::Text),
        col("source", "source", Kind::Text),
        col("metadata", "metadata", Kind::Json),
        col("config", "config", Kind::Json),
        col("lastReadPosition", "last_read_position", Kind::Json),
        col("lastReadAt", "last_read_at", Kind::Date),
        col("syncedAt", "synced_at", Kind::Date),
        col("uploadedAt", "uploaded_at", Kind::Date),
        col("createdAt", "created_at", Kind::Date),
        col("updatedAt", "updated_at", Kind::Date),
    ],
};

const DOCUMENT_FORMATS: [&str; 5] = ["epub", "md", "markdown", "html", "txt"];
/// The handler's `t` has no i18next resources, so Electron returns the bare key.
const NOT_FOUND: &str = "models.document.notFound";

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !matches!(
        channel,
        "documents-find-all"
            | "documents-find-one"
            | "documents-create"
            | "documents-update"
            | "documents-destroy"
            | "documents-clean-up"
    ) {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    let id = arg(0).as_str().unwrap_or_default();
    let connected = backend.connected().await?;
    let conn = connected.db.conn()?;
    match channel {
        "documents-find-all" => find_all(backend, &conn, arg(0)).await,
        "documents-find-one" => find_one(backend, &conn, arg(0)).await,
        "documents-create" => create(backend, &conn, arg(0)).await,
        "documents-update" => update(backend, &conn, id, arg(1)).await,
        "documents-destroy" => destroy(backend, &conn, id).await,
        _ => clean_up(backend, &conn).await,
    }
}

/// The JS `||` fallback: any falsy value gives the default.
fn or_default(value: Option<&Value>, default: Value) -> Value {
    let truthy = match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    };
    value.filter(|_| truthy).cloned().unwrap_or(default)
}

fn file_name(data: &Map<String, Value>) -> String {
    let md5 = data.get("md5").and_then(Value::as_str);
    let extension = data
        .get("metadata")
        .and_then(|metadata| metadata.get("extension"))
        .and_then(Value::as_str);
    format!(
        "{}.{}",
        md5.unwrap_or("undefined"),
        extension.unwrap_or("undefined")
    )
}

/// The virtual `filePath`: the library copy, only while it exists.
fn file_path(backend: &Backend, data: &Map<String, Value>) -> Result<Option<PathBuf>, String> {
    let Some(dir) = backend.user_data_path()? else {
        return Ok(None);
    };
    let file = dir.join("documents").join(file_name(data));
    Ok(file.exists().then_some(file))
}

/// `Document.toJSON()`: the virtual getters, then the stored attributes.
fn to_json(backend: &Backend, data: &Map<String, Value>) -> Result<Value, String> {
    let config = data.get("config");
    let setting = |key: &str, default: Value| or_default(config.and_then(|c| c.get(key)), default);
    let path = file_path(backend, data)?;
    let updated_at = data.get("updatedAt").and_then(Value::as_str);
    let at_or_after = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .is_some_and(|date| Some(date) >= updated_at)
    };
    let mut out = Map::new();
    out.insert(
        "autoTranslate".into(),
        setting("autoTranslate", false.into()),
    );
    out.insert(
        "autoNextSpeech".into(),
        setting("autoNextSpeech", false.into()),
    );
    out.insert("layout".into(), setting("layout", "horizontal".into()));
    out.insert("ttsConfig".into(), setting("tts", value!({})));
    out.insert(
        "filePath".into(),
        path.as_ref()
            .map_or(Value::Null, |path| path.display().to_string().into()),
    );
    out.insert(
        "src".into(),
        path.map_or(Value::Null, |_| {
            format!("enjoy://library/documents/{}", file_name(data)).into()
        }),
    );
    out.insert("isSynced".into(), at_or_after("syncedAt").into());
    out.insert("isUploaded".into(), at_or_after("uploadedAt").into());
    out.extend(data.clone());
    Ok(Value::Object(out))
}

/// What `update` and `destroy` return: the Sequelize instance itself, serialized as it was.
fn instance(data: &Map<String, Value>) -> Value {
    let stored = DOCUMENT
        .columns
        .iter()
        .map(|column| column.attr)
        .filter(|attr| !matches!(*attr, "createdAt" | "updatedAt"));
    let virtuals = [
        "autoTranslate",
        "autoNextSpeech",
        "layout",
        "ttsConfig",
        "filePath",
        "src",
        "isSynced",
        "isUploaded",
    ];
    let attributes: Vec<&str> = stored
        .chain(virtuals)
        .chain(["createdAt", "updatedAt"])
        .collect();
    value!({
        "dataValues": data,
        "_previousDataValues": data,
        "uniqno": 1,
        "_changed": [],
        "_options": {
            "isNewRecord": false, "_schema": null, "_schemaDelimiter": "", "raw": true,
            "attributes": attributes,
        },
        "isNewRecord": false,
    })
}

async fn find_by_pk(conn: &Connection, id: &str) -> Result<Option<Map<String, Value>>, String> {
    let find = Find::default().eq(&DOCUMENT, "id", &id.into())?;
    Ok(find
        .first(conn, &DOCUMENT)
        .await?
        .map(|row| DOCUMENT.to_json(&row)))
}

async fn find_all(backend: &Backend, conn: &Connection, options: &Value) -> IpcResult {
    let query = options
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut filter = options.get("where").cloned().unwrap_or(Value::Null);
    if !query.is_empty()
        && let Value::Object(map) = &mut filter
    {
        map.remove("title");
    }
    let mut find = Find::default().where_object(&DOCUMENT, Some(&filter))?;
    if !query.is_empty() {
        find.clauses.push("`title` LIKE ?".into());
        find.params.push(format!("%{query}%").into());
    }
    find = match options.get("order") {
        Some(order) => find.order_value(&DOCUMENT, Some(order))?,
        None => find.order_by(&DOCUMENT, "lastReadAt", "DESC")?.order_by(
            &DOCUMENT,
            "updatedAt",
            "DESC",
        )?,
    }
    .page(options.get("limit"), options.get("offset"));
    let rows = find.all(conn, &DOCUMENT).await?;
    json(
        rows.iter()
            .map(|row| to_json(backend, &DOCUMENT.to_json(row)))
            .collect::<Result<Vec<_>, _>>()?,
    )
}

async fn find_one(backend: &Backend, conn: &Connection, filter: &Value) -> IpcResult {
    let find = Find::default().where_object(&DOCUMENT, Some(filter))?;
    match find.first(conn, &DOCUMENT).await? {
        Some(row) => to_json(backend, &DOCUMENT.to_json(&row)),
        None => Ok(Value::Null),
    }
}

fn iso(date: DateTime<Utc>) -> String {
    date.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// `fileTypeFromFile` for the zip family, else `mime.lookup` by extension, as `buildFromLocalFile` does.
/// shortcut: other binary formats are judged by extension, not magic bytes (Electron rejects a PDF named .txt); add magic checks if that matters.
fn detect_type(path: &Path) -> (&'static str, &'static str) {
    if let Ok(bytes) = fs::read(path)
        && bytes.starts_with(b"PK\x03\x04")
    {
        let epub = bytes
            .get(30..)
            .is_some_and(|rest| rest.starts_with(b"mimetypeapplication/epub+zip"));
        return if epub {
            ("application/epub+zip", "epub")
        } else {
            ("application/zip", "zip")
        };
    }
    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "txt" => ("text/plain", "txt"),
        "md" | "markdown" => ("text/markdown", "md"),
        "html" | "htm" | "shtml" => ("text/html", "html"),
        "epub" => ("application/epub+zip", "epub"),
        _ => ("", ""),
    }
}

/// `enjoyUrlToPath`
fn enjoy_url_to_path(backend: &Backend, url: &str) -> Result<PathBuf, String> {
    let Some(rest) = url.strip_prefix("enjoy://library/") else {
        return Ok(url.into());
    };
    let media = ["audios", "videos", "recordings", "speeches", "segments"]
        .iter()
        .any(|kind| rest.starts_with(kind));
    let base = if media {
        backend.user_data_path()?.unwrap_or_default()
    } else {
        backend.library_path()?
    };
    Ok(base.join(rest))
}

async fn create(backend: &Backend, conn: &Connection, params: &Value) -> IpcResult {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let downloaded;
    let uri = if uri.starts_with("http") {
        downloaded = super::downloads::fetch_file(backend, uri)
            .await?
            .display()
            .to_string();
        downloaded.as_str()
    } else {
        uri
    };
    let path = enjoy_url_to_path(backend, uri)?;
    let shown = path.display().to_string();
    let file = &[("file", shown.as_str())];
    if fs::File::open(&path).is_err() {
        return Err(t("models.document.fileNotFound", file));
    }
    let bytes = fs::read(&path).map_err(|error| error.to_string())?;
    let md5: String = Md5::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    let existing = Find::default().eq(&DOCUMENT, "md5", &md5.clone().into())?;
    if let Some(row) = existing.first(conn, &DOCUMENT).await? {
        return to_json(backend, &DOCUMENT.to_json(&row));
    }

    let (mime_type, mut extension) = detect_type(&path);
    if extension == "zip" && shown.ends_with(".epub") {
        extension = "epub";
    } else if !DOCUMENT_FORMATS.contains(&extension) {
        return Err(t("models.document.fileNotSupported", file));
    }
    let stat = fs::metadata(&path).map_err(|error| error.to_string())?;
    let modified = stat.modified().map_err(|error| error.to_string())?;
    let metadata = value!({
        "size": stat.len(),
        "created": iso(stat.created().unwrap_or(modified).into()),
        "modified": iso(modified.into()),
        "mimeType": mime_type,
        "extension": extension,
        "extname": extension,
    });

    let user_id = match backend.settings.get("user.id")? {
        Some(Value::String(id)) => id,
        Some(other) => other.to_string(),
        None => "undefined".into(),
    };
    let id = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        format!("{user_id}/{md5}").as_bytes(),
    )
    .to_string();

    let dest_dir = backend
        .user_data_path()?
        .unwrap_or_default()
        .join("documents");
    fs::create_dir_all(&dest_dir).map_err(|error| error.to_string())?;
    let dest = dest_dir.join(format!("{md5}.{extension}"));
    if fs::copy(&path, &dest).is_err() {
        return Err(t("models.document.failedToCopyFile", file));
    }

    // `path.basename(filePath, ".ext")`
    let title = params.get("title").and_then(Value::as_str).map_or_else(
        || {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let name = name.unwrap_or_default();
            name.strip_suffix(&format!(".{extension}"))
                .map_or(name.clone(), str::to_string)
        },
        str::to_string,
    );
    let config = params
        .get("config")
        .filter(|config| !config.is_null())
        .cloned()
        .unwrap_or_else(|| {
            value!({
                "autoTranslate": false, "autoNextSpeech": true, "layout": "horizontal",
                "tts": {"engine": "needs-selection"},
            })
        });

    let now = iso(Utc::now());
    let mut data = Map::new();
    data.insert("id".into(), id.into());
    data.insert("md5".into(), md5.into());
    data.insert("title".into(), title.into());
    data.insert("metadata".into(), metadata);
    data.insert("config".into(), config);
    if let Some(source) = params.get("source").filter(|source| !source.is_null()) {
        data.insert("source".into(), source.clone());
    }
    data.insert("updatedAt".into(), now.clone().into());
    data.insert("createdAt".into(), now.into());

    let columns: Vec<&Column> = data
        .keys()
        .filter_map(|attr| DOCUMENT.column(attr))
        .collect();
    let names: Vec<String> = columns.iter().map(|c| format!("`{}`", c.column)).collect();
    let sql = format!(
        "INSERT INTO `documents` ({}) VALUES ({})",
        names.join(", "),
        vec!["?"; columns.len()].join(", ")
    );
    let values = columns
        .iter()
        .map(|c| rows::encode(&data[c.attr], c.kind))
        .collect();
    if let Err(error) = rows::execute(conn, &sql, values).await {
        let _ = fs::remove_file(&dest);
        return Err(error);
    }
    let record = to_json(backend, &data)?;
    backend.notify("Document", &data["id"], "create", record.clone());
    Ok(record)
}

/// Sequelize compares dates by instant, so equal moments in different spellings are not a change.
fn normalized(kind: Kind, value: &Value) -> Value {
    match (kind, value) {
        (Kind::Date, Value::String(text)) => rows::iso_to_sqlite_date(text)
            .map_or(value.clone(), |date| rows::sqlite_date_to_iso(&date).into()),
        _ => value.clone(),
    }
}

async fn update(backend: &Backend, conn: &Connection, id: &str, params: &Value) -> IpcResult {
    let Some(mut data) = find_by_pk(conn, id).await? else {
        return Err(NOT_FOUND.into());
    };
    let mut changed = Vec::new();
    for attr in [
        "title",
        "metadata",
        "lastReadPosition",
        "lastReadAt",
        "config",
    ] {
        let (Some(new), Some(column)) = (params.get(attr), DOCUMENT.column(attr)) else {
            continue;
        };
        if normalized(column.kind, new) != normalized(column.kind, &data[attr]) {
            changed.push(column);
            data.insert(attr.into(), new.clone());
        }
    }
    if changed.is_empty() {
        return Ok(instance(&data));
    }
    data.insert("updatedAt".into(), iso(Utc::now()).into());
    let updated_at = DOCUMENT.column("updatedAt").into_iter();
    let (mut sets, mut values) = (Vec::new(), Vec::new());
    for column in changed.iter().copied().chain(updated_at) {
        sets.push(format!("`{}` = ?", column.column));
        values.push(rows::encode(&data[column.attr], column.kind));
    }
    values.push(id.into());
    let sql = format!("UPDATE `documents` SET {} WHERE `id` = ?", sets.join(", "));
    rows::execute(conn, &sql, values).await?;
    if changed.iter().any(|c| matches!(c.attr, "config" | "title")) {
        backend.notify("Document", &data["id"], "update", to_json(backend, &data)?);
    }
    Ok(instance(&data))
}

async fn destroy(backend: &Backend, conn: &Connection, id: &str) -> IpcResult {
    let Some(data) = find_by_pk(conn, id).await? else {
        return Err(NOT_FOUND.into());
    };
    destroy_row(backend, conn, &data).await?;
    Ok(instance(&data))
}

/// The row delete and its `AfterDestroy` hooks: remove the library file, then notify.
async fn destroy_row(
    backend: &Backend,
    conn: &Connection,
    data: &Map<String, Value>,
) -> Result<(), String> {
    let id = data["id"].as_str().unwrap_or_default();
    rows::execute(
        conn,
        "DELETE FROM `documents` WHERE `id` = ?",
        vec![id.into()],
    )
    .await?;
    if let Some(path) = file_path(backend, data)? {
        let _ = fs::remove_file(path);
    }
    backend.notify("Document", &data["id"], "destroy", to_json(backend, data)?);
    Ok(())
}

async fn clean_up(backend: &Backend, conn: &Connection) -> IpcResult {
    for row in Find::default().all(conn, &DOCUMENT).await? {
        let data = DOCUMENT.to_json(&row);
        if file_path(backend, &data)?.is_none() {
            destroy_row(backend, conn, &data).await?;
        }
    }
    Ok(Value::Null)
}
