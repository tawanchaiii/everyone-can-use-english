//! Rust backend of the Enjoy desktop app. It replaces the Electron main process:
//! the renderer's unchanged preload calls `ipc_invoke` with the same channel names.

pub mod acp;
mod alignment;
mod asr;
mod backend;
mod commands;
mod db;
mod http;
mod i18n;
mod ipc;
mod mdict;
pub mod media;
mod network_policy;
mod profile;
mod pronunciation;
mod protocol;
mod providers;
#[cfg(test)]
mod replay;
mod settings;
mod smoke;
pub mod tts;

use backend::Backend;
use settings::SettingsStore;
use tauri::{Emitter, Manager};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .on_window_event(|window, event| {
            if let Some(webview) = window.app_handle().get_webview_window(window.label()) {
                commands::window::emit_window_change(&webview, event);
            }
        })
        .setup(|app| {
            app.manage(create_backend(app.handle())?);
            smoke::start(app.handle());
            Ok(())
        })
        .register_asynchronous_uri_scheme_protocol("enjoy", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            // File reads must not block the main thread.
            std::thread::spawn(move || responder.respond(serve_enjoy_url(&app, &request)));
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

fn serve_enjoy_url(
    app: &tauri::AppHandle,
    request: &tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    let uri = request.uri().to_string();
    let backend = app.state::<Backend>();
    let range = request
        .headers()
        .get("range")
        .and_then(|value| value.to_str().ok());
    if protocol::is_learning_asset(&uri) {
        return tauri::async_runtime::block_on(async {
            let connected = backend.db.read().await.clone();
            commands::learning::serve_asset(
                connected.as_deref(),
                &uri,
                request.method().as_str(),
                range,
            )
            .await
        });
    }
    match backend.library_path() {
        Ok(library) => match protocol::resolve_path(
            &uri,
            backend.user_data_path().ok().flatten().as_deref(),
            &library,
        ) {
            Some(path) => protocol::serve(&path, request.method().as_str(), range),
            None => protocol::serve(std::path::Path::new(""), request.method().as_str(), range),
        },
        Err(_) => protocol::serve(std::path::Path::new(""), request.method().as_str(), range),
    }
}
