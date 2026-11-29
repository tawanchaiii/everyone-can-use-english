//! One entry point for every IPC channel of the Electron preload (`src/preload.ts`).
//! Channel names stay exactly as Electron's `ipcMain.handle` registered them, so the
//! renderer and preload do not change. Each ported namespace claims its channels in
//! [`dispatch`]; everything else answers `not_ported:<channel>` (ADR-003).

use crate::backend::Backend;
use crate::commands;
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager};

pub type IpcResult = Result<Value, String>;

#[tauri::command]
pub async fn ipc_invoke(app: AppHandle, channel: String, args: Vec<Value>) -> IpcResult {
    dispatch(&app, &channel, &args).await
}

async fn dispatch(app: &AppHandle, channel: &str, args: &[Value]) -> IpcResult {
    if let Some(result) = commands::app::handle(app, channel, args) {
        return result;
    }
    if let Some(result) = commands::window::handle(app, channel, args).await {
        return result;
    }
    let backend = app.state::<Backend>();
    dispatch_backend(&backend, channel, args)
        .await
        .unwrap_or_else(|| {
            if cfg!(debug_assertions) {
                // The list of channels the renderer still needs, in call order, while porting.
                eprintln!("[ipc] not ported: {channel}");
            }
            Err(not_ported(channel))
        })
}

/// Every namespace that needs only the backend state, not the window. Replay
/// tests call this directly against recorded Electron results (ADR-011).
pub async fn dispatch_backend(
    backend: &Backend,
    channel: &str,
    args: &[Value],
) -> Option<IpcResult> {
    if let Some(result) = commands::app_settings::handle(backend, channel, args)
        .or_else(|| commands::system::handle(backend, channel, args))
        .or_else(|| commands::waveforms::handle(backend, channel, args))
    {
        return Some(result);
    }
    if let Some(result) = commands::app_settings::handle_async(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::db::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::documents::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::conversations::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::messages::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::user_settings::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::cache_objects::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::transcriptions::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::segments::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::notes::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::chats::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::chat_agents::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::chat_members::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::chat_messages::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::audios::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::videos::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::ffmpeg::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::local_study::handle(backend, channel, args).await {
        if let Some(result) = commands::translation_engine::handle(backend, channel, args).await {
            return Some(result);
        }
        if let Some(result) = commands::learning_asr::handle(backend, channel, args).await {
            return Some(result);
        }
        return Some(result);
    }
    if let Some(result) = commands::cloudflare_transcribe::handle(backend, channel, args).await {
        return Some(result);
    }
    None
}

pub fn not_ported(channel: &str) -> String {
    format!("not_ported:{channel}")
}

/// Serialize a handler's result the way Electron's structured clone would hand it over.
pub fn json(value: impl Serialize) -> IpcResult {
    serde_json::to_value(value).map_err(|error| error.to_string())
}
