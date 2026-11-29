//! One entry point for every IPC channel of the Electron preload (`src/preload.ts`).
//! Channel names stay exactly as Electron's `ipcMain.handle` registered them, so the
//! renderer and preload do not change. Each ported domain claims its channels in
//! [`dispatch`]; everything else answers `not_ported:<channel>` (ADR-003).

use serde_json::Value;
use tauri::AppHandle;

pub type IpcResult = Result<Value, String>;

#[tauri::command]
pub async fn ipc_invoke(app: AppHandle, channel: String, args: Vec<Value>) -> IpcResult {
    dispatch(&app, &channel, args).await
}

async fn dispatch(_app: &AppHandle, channel: &str, _args: Vec<Value>) -> IpcResult {
    if cfg!(debug_assertions) {
        // The list of channels the renderer still needs, in call order, while porting.
        eprintln!("[ipc] not ported: {channel}");
    }
    Err(not_ported(channel))
}

pub fn not_ported(channel: &str) -> String {
    format!("not_ported:{channel}")
}
