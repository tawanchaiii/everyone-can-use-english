//! `window`, `shell` and `dialog` namespaces (`src/main/window.ts`).

use crate::ipc::{IpcResult, json};
use crate::network_policy;
use rfd::{AsyncFileDialog, AsyncMessageDialog, MessageLevel};
use serde_json::{Value, json as value};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, WindowEvent};
use tauri_plugin_opener::OpenerExt;

pub async fn handle(app: &AppHandle, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let window = || {
        app.get_webview_window("main")
            .ok_or_else(|| "main window not found".to_string())
    };
    let tauri_error = |error: tauri::Error| error.to_string();
    Some(match channel {
        "window-is-full-screen" => window()
            .and_then(|w| w.is_fullscreen().map_err(tauri_error))
            .and_then(json),
        "window-is-maximized" => window()
            .and_then(|w| w.is_maximized().map_err(tauri_error))
            .and_then(json),
        "window-toggle-maximized" => window()
            .and_then(|w| {
                if w.is_maximized().map_err(tauri_error)? {
                    w.unmaximize()
                } else {
                    w.maximize()
                }
                .map_err(tauri_error)
            })
            .and_then(json),
        "window-maximize" => window()
            .and_then(|w| w.maximize().map_err(tauri_error))
            .and_then(json),
        "window-unmaximize" => window()
            .and_then(|w| w.unmaximize().map_err(tauri_error))
            .and_then(json),
        "window-fullscreen" => window()
            .and_then(|w| w.set_fullscreen(true).map_err(tauri_error))
            .and_then(json),
        "window-unfullscreen" => window()
            .and_then(|w| w.set_fullscreen(false).map_err(tauri_error))
            .and_then(json),
        "window-minimize" => window()
            .and_then(|w| w.minimize().map_err(tauri_error))
            .and_then(json),
        "window-close" => window()
            .and_then(|w| w.close().map_err(tauri_error))
            .and_then(json),
        "shell-open-external" => {
            let url = args.first().and_then(Value::as_str).unwrap_or_default();
            network_policy::assert_allowed_network_url(url)
                .and_then(|url| {
                    app.opener()
                        .open_url(url.as_str(), None::<&str>)
                        .map_err(|e| e.to_string())
                })
                .and_then(json)
        }
        // Electron does not wait for openPath or report its error string.
        "shell-open-path" => {
            if let Some(path) = args.first().and_then(Value::as_str) {
                let _ = app.opener().open_path(path, None::<&str>);
            }
            json(())
        }
        "dialog-show-open-dialog" => {
            let options = args.first().cloned().unwrap_or(Value::Null);
            let picked = file_dialog(app, &options).await;
            Ok(picked)
        }
        "dialog-show-save-dialog" => {
            let options = args.first().cloned().unwrap_or(Value::Null);
            let mut dialog = file_builder(app, &options);
            if let Some(path) = options.get("defaultPath").and_then(Value::as_str) {
                dialog = dialog.set_file_name(path);
            }
            Ok(dialog.save_file().await.map_or(Value::Null, |file| {
                value!(file.path().display().to_string())
            }))
        }
        "dialog-show-error-box" => {
            let title = args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let content = args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            AsyncMessageDialog::new()
                .set_level(MessageLevel::Error)
                .set_title(title)
                .set_description(content)
                .show()
                .await;
            json(())
        }
        _ => return None,
    })
}

fn file_builder(app: &AppHandle, options: &Value) -> AsyncFileDialog {
    let mut dialog = AsyncFileDialog::new();
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    if let Some(title) = options.get("title").and_then(Value::as_str) {
        dialog = dialog.set_title(title);
    }
    for filter in options
        .get("filters")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = filter
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let extensions: Vec<&str> = filter
            .get("extensions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        dialog = dialog.add_filter(name, &extensions);
    }
    dialog
}

/// `showOpenDialogSync`: an array of paths, or `undefined` when cancelled.
async fn file_dialog(app: &AppHandle, options: &Value) -> Value {
    let properties: Vec<&str> = options
        .get("properties")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut dialog = file_builder(app, options);
    if let Some(path) = options.get("defaultPath").and_then(Value::as_str) {
        dialog = dialog.set_directory(path);
    }
    let multiple = properties.contains(&"multiSelections");
    let picked = match (properties.contains(&"openDirectory"), multiple) {
        (true, true) => dialog.pick_folders().await,
        (true, false) => dialog.pick_folder().await.map(|folder| vec![folder]),
        (false, true) => dialog.pick_files().await,
        (false, false) => dialog.pick_file().await.map(|file| vec![file]),
    };
    picked.map_or(Value::Null, |files| {
        value!(
            files
                .iter()
                .map(|file| file.path().display().to_string())
                .collect::<Vec<_>>()
        )
    })
}

/// `window-on-change`: Electron sent resize with bounds, and separate events for
/// full screen and maximize changes, which Tauri reports only as resizes.
pub fn emit_window_change(window: &WebviewWindow, event: &WindowEvent) {
    static LAST: std::sync::Mutex<(bool, bool)> = std::sync::Mutex::new((false, false));
    let WindowEvent::Resized(_) = event else {
        return;
    };
    let (Ok(position), Ok(size), Ok(scale)) = (
        window.outer_position(),
        window.outer_size(),
        window.scale_factor(),
    ) else {
        return;
    };
    let (position, size) = (
        position.to_logical::<f64>(scale),
        size.to_logical::<f64>(scale),
    );
    let mut payloads = vec![
        value!({ "event": "resize", "state": { "x": position.x, "y": position.y, "width": size.width, "height": size.height } }),
    ];
    let now = (
        window.is_fullscreen().unwrap_or(false),
        window.is_maximized().unwrap_or(false),
    );
    if let Ok(mut last) = LAST.lock() {
        if now.0 != last.0 {
            payloads.push(
                value!({ "event": if now.0 { "enter-full-screen" } else { "leave-full-screen" } }),
            );
        }
        if now.1 != last.1 {
            payloads.push(value!({ "event": if now.1 { "maximize" } else { "unmaximize" } }));
        }
        *last = now;
    }
    for payload in payloads {
        let _ = window.emit("window-on-change", vec![payload]);
    }
}
