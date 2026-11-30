//! `audios` namespace (`src/main/db/handlers/audios-handler.ts`,
//! `src/main/db/models/audio.ts`). The model lives in [`super::media_records`].

use super::downloads;
use super::media_records::{self as media, AUDIO, Params};
use super::sequelize::{self, truthy};
use super::transcriptions;
use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use serde_json::{Map, Value};
use turso::Connection;

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !matches!(
        channel,
        "audios-find-all"
            | "audios-find-one"
            | "audios-create"
            | "audios-update"
            | "audios-destroy"
            | "audios-crop"
            | "audios-clean-up"
    ) {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    let conn = backend.connected().await?.db.conn()?;
    match channel {
        "audios-find-all" => find_all(backend, &conn, arg(0)).await,
        "audios-find-one" => media::find_one(backend, &conn, &AUDIO, arg(0)).await,
        "audios-create" => create(backend, &conn, arg(0), arg(1)).await,
        "audios-update" => media::update(backend, &conn, &AUDIO, arg(0), arg(1)).await,
        "audios-destroy" => media::destroy(backend, &conn, &AUDIO, arg(0)).await,
        "audios-crop" => media::crop(backend, &conn, &AUDIO, arg(0), arg(1)).await,
        _ => media::clean_up(backend, &conn, &AUDIO).await,
    }
}

async fn find_all(backend: &Backend, conn: &Connection, options: &Value) -> IpcResult {
    let user_data = backend.user_data_path()?;
    let rows = media::find_all(conn, &AUDIO, options).await?;
    json(
        rows.iter()
            .map(|row| {
                media::to_json(
                    user_data.as_deref(),
                    &AUDIO,
                    &row.data,
                    Some(&row.transcription),
                )
            })
            .collect::<Result<Vec<_>, _>>()?,
    )
}

/// `audios-create`: import a local file. The file may turn out to be a video, and then the
/// result is the video's, as in Electron.
async fn create(backend: &Backend, conn: &Connection, uri: &Value, params: &Value) -> IpcResult {
    let uri = uri.as_str().unwrap_or_default();
    let (file, source, title) = if uri.starts_with("http") {
        let (file, title) = downloads::fetch_media(backend, uri).await?;
        (file.display().to_string(), Some(Value::from(uri)), title)
    } else {
        (uri.to_string(), None, None)
    };
    let field = |attr: &str| params.get(attr).cloned();
    let build = Params {
        name: field("name").or(title.map(Value::from)),
        description: None,
        source,
        cover_url: field("coverUrl"),
        compressing: params.get("compressing").is_none_or(truthy),
    };
    let (model, data) = media::build_from_local_file(backend, conn, &AUDIO, &file, &build).await?;
    // `Transcription.create` uses `audio.id`, `audio.md5` and the literal type "Audio".
    if let Some(original_text) = field("originalText").filter(truthy) {
        let now = Value::String(sequelize::now_iso());
        let transcription = Map::from_iter([
            ("id".to_string(), uuid::Uuid::new_v4().to_string().into()),
            ("targetType".into(), "Audio".into()),
            ("targetId".into(), data["id"].clone()),
            ("targetMd5".into(), data["md5"].clone()),
            ("state".into(), "pending".into()),
            (
                "result".into(),
                serde_json::json!({ "originalText": original_text }),
            ),
            ("createdAt".into(), now.clone()),
            ("updatedAt".into(), now),
        ]);
        sequelize::insert(conn, &transcriptions::MODEL, &transcription).await?;
    }
    let user_data = backend.user_data_path()?;
    json(media::to_json(user_data.as_deref(), model, &data, None)?)
}
