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
    let backend = app.state::<Backend>();
    if let Some(result) = commands::app::handle(app, channel, args)
        .or_else(|| commands::app_settings::handle(&backend, channel, args))
        .or_else(|| commands::system::handle(&backend, channel, args))
    {
        return result;
    }
    let handled = match channel.split('-').next() {
        Some("db") => commands::db::handle(&backend, channel, args).await,
        Some("user") => commands::user_settings::handle(&backend, channel, args).await,
        _ => None,
    };
    handled.unwrap_or_else(|| {
        if cfg!(debug_assertions) {
            // The list of channels the renderer still needs, in call order, while porting.
            eprintln!("[ipc] not ported: {channel}");
        }
        Err(not_ported(channel))
    })
}

pub fn not_ported(channel: &str) -> String {
    format!("not_ported:{channel}")
}

/// Serialize a handler's result the way Electron's structured clone would hand it over.
pub fn json(value: impl Serialize) -> IpcResult {
    serde_json::to_value(value).map_err(|error| error.to_string())
}
