//! Rust backend of the Enjoy desktop app. It replaces the Electron main process:
//! the renderer's unchanged preload calls `ipc_invoke` with the same channel names.

mod backend;
mod commands;
mod db;
mod i18n;
mod ipc;
mod profile;
#[cfg(test)]
mod replay;
mod settings;

use backend::Backend;
use settings::SettingsStore;
use tauri::{Emitter, Manager};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let result = tauri::Builder::default()
        .setup(|app| {
            app.manage(create_backend(app.handle())?);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![ipc::ipc_invoke])
        .run(tauri::generate_context!());
    if let Err(error) = result {
        eprintln!("Enjoy failed to start: {error}");
        std::process::exit(1);
    }
}

/// Electron's userData folder holds settings.json: `~/Library/Application Support/Enjoy`,
/// or `SETTINGS_PATH` when set (as `src/main/settings.ts` honours it).
fn create_backend(app: &tauri::AppHandle) -> tauri::Result<Backend> {
    let settings_dir = match std::env::var_os("SETTINGS_PATH") {
        Some(dir) => dir.into(),
        None => app.path().data_dir()?.join("Enjoy"),
    };
    let emitter = app.clone();
    let events = Box::new(move |channel: &str, args: Vec<serde_json::Value>| {
        if let Err(error) = emitter.emit(channel, args) {
            eprintln!("[ipc] failed to emit {channel}: {error}");
        }
    });
    Ok(Backend::new(
        SettingsStore::new(&settings_dir),
        app.path().document_dir()?,
        events,
    ))
}
