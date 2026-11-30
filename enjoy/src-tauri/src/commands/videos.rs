//! `videos` namespace (`src/main/db/handlers/videos-handler.ts`,
//! `src/main/db/models/video.ts`). The model lives in [`super::media_records`].

use super::downloads;
use super::media_records::{self as media, Params, VIDEO};
use super::sequelize::truthy;
use crate::backend::Backend;
use crate::i18n::t;
use crate::ipc::{IpcResult, json};
use serde_json::Value;
use turso::Connection;

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if !matches!(
        channel,
        "videos-find-all"
            | "videos-find-one"
            | "videos-create"
            | "videos-update"
            | "videos-destroy"
            | "videos-crop"
            | "videos-clean-up"
    ) {
        return None;
    }
    Some(run(backend, channel, args).await)
}

async fn run(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
    let conn = backend.connected().await?.db.conn()?;
    match channel {
        "videos-find-all" => find_all(backend, &conn, arg(0)).await,
        "videos-find-one" => media::find_one(backend, &conn, &VIDEO, arg(0)).await,
        "videos-create" => create(backend, &conn, arg(0), arg(1)).await,
        // The handler does not wait for the save or return the instance.
        "videos-update" => media::update(backend, &conn, &VIDEO, arg(0), arg(1))
            .await
            .map(|_| Value::Null),
        "videos-destroy" => media::destroy(backend, &conn, &VIDEO, arg(0)).await,
        "videos-crop" => media::crop(backend, &conn, &VIDEO, arg(0), arg(1)).await,
        _ => media::clean_up(backend, &conn, &VIDEO).await,
    }
}

/// `findAll`, then the cover backfill for videos imported before covers existed.
async fn find_all(backend: &Backend, conn: &Connection, options: &Value) -> IpcResult {
    let user_data = backend.user_data_path()?;
    let mut rows = media::find_all(conn, &VIDEO, options).await?;
    for row in &mut rows {
        let transcription = Some(row.transcription.clone());
        media::ensure_cover(backend, &mut row.data, transcription).await;
    }
    json(
        rows.iter()
            .map(|row| {
                media::to_json(
                    user_data.as_deref(),
                    &VIDEO,
                    &row.data,
                    Some(&row.transcription),
                )
            })
            .collect::<Result<Vec<_>, _>>()?,
    )
}

/// `videos-create`: import a local file, which may turn out to be audio. Any failure is
/// wrapped in `models.video.failedToAdd`.
async fn create(backend: &Backend, conn: &Connection, uri: &Value, params: &Value) -> IpcResult {
    let uri = uri.as_str().unwrap_or_default();
    let (file, source, title) = if uri.starts_with("http") {
        let (file, title) = downloads::fetch_media(backend, uri)
            .await
            .map_err(|error| {
                eprintln!("[videos] download of {uri} failed: {error}");
                t("models.video.failedToDownloadFile", &[("file", uri)])
            })?;
        (file.display().to_string(), Some(Value::from(uri)), title)
    } else {
        (uri.to_string(), None, None)
    };
    let field = |attr: &str| params.get(attr).cloned();
    let build = Params {
        name: field("name").or(title.map(Value::from)),
        description: field("description"),
        // `{ source, ...params }`: an explicit source in the params wins.
        source: field("source").or(source),
        cover_url: field("coverUrl"),
        compressing: params.get("compressing").is_none_or(truthy),
    };
    let failed = |error: String| t("models.video.failedToAdd", &[("error", &error)]);
    let (model, data) = media::build_from_local_file(backend, conn, &VIDEO, &file, &build)
        .await
        .map_err(failed)?;
    let user_data = backend.user_data_path()?;
    json(media::to_json(user_data.as_deref(), model, &data, None).map_err(failed)?)
}
