//! `window`, `shell` and `dialog` namespaces (`src/main/window.ts`).

use crate::ipc::{IpcResult, json};
use crate::network_policy;
use rfd::{AsyncFileDialog, AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};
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
            network_policy::assert_allowed_network_url(url, "external-browser", "open")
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
        "dialog-show-message-box" => message_box(app, args.first().unwrap_or(&Value::Null)).await,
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

/// `showMessageBoxSync`: the index of the clicked button. rfd draws at most three
/// custom buttons, so a longer list is refused rather than silently cut.
async fn message_box(app: &AppHandle, options: &Value) -> IpcResult {
    let text = |key: &str| options.get(key).and_then(Value::as_str).unwrap_or_default();
    let labels: Vec<String> = options
        .get("buttons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|label| label.as_str().map(str::to_string))
        .collect();
    let mut dialog = AsyncMessageDialog::new()
        .set_buttons(dialog_buttons(&labels)?)
        .set_level(match text("type") {
            "warning" => MessageLevel::Warning,
            "error" => MessageLevel::Error,
            _ => MessageLevel::Info,
        })
        .set_title(text("title"))
        .set_description(match text("detail") {
            "" => text("message").to_string(),
            detail => format!("{}\n\n{detail}", text("message")),
        });
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    let cancel_id = options.get("cancelId").and_then(Value::as_u64);
    json(chosen_index(&labels, &dialog.show().await, cancel_id))
}

fn dialog_buttons(labels: &[String]) -> Result<MessageButtons, String> {
    Ok(match labels {
        [] => MessageButtons::Ok,
        [one] => MessageButtons::OkCustom(one.clone()),
        [first, second] => MessageButtons::OkCancelCustom(first.clone(), second.clone()),
        [first, second, third] => {
            MessageButtons::YesNoCancelCustom(first.clone(), second.clone(), third.clone())
        }
        _ => return Err("Message boxes support at most 3 buttons.".to_string()),
    })
}

/// A closed dialog answers `cancelId`, which Electron defaults to the first button
/// labelled "cancel" or "no", else 0.
fn chosen_index(labels: &[String], result: &MessageDialogResult, cancel_id: Option<u64>) -> u64 {
    let position = |wanted: &dyn Fn(&str) -> bool| {
        labels
            .iter()
            .position(|label| wanted(label))
            .map(|i| i as u64)
    };
    match result {
        MessageDialogResult::Custom(label) => position(&|l| l == label),
        _ => None,
    }
    .or(cancel_id)
    .or_else(|| position(&|l| matches!(l.to_lowercase().as_str(), "cancel" | "no")))
    .unwrap_or(0)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn message_box_answers_the_clicked_index_or_the_cancel_button() {
        let choices = labels(&["Save", "Cancel", "Discard"]);
        let click = |name: &str| MessageDialogResult::Custom(name.to_string());
        assert_eq!(chosen_index(&choices, &click("Discard"), None), 2);
        assert_eq!(
            chosen_index(&choices, &MessageDialogResult::Cancel, None),
            1
        );
        assert_eq!(
            chosen_index(&choices, &MessageDialogResult::Cancel, Some(2)),
            2
        );
        assert_eq!(
            chosen_index(&labels(&["A", "B"]), &MessageDialogResult::Cancel, None),
            0
        );
        assert_eq!(chosen_index(&[], &MessageDialogResult::Ok, None), 0);
        assert!(matches!(dialog_buttons(&[]), Ok(MessageButtons::Ok)));
        assert!(dialog_buttons(&labels(&["1", "2", "3", "4"])).is_err());
    }
}
