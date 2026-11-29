//! `app` namespace: platform facts and app lifecycle (`src/main/window.ts`).

use crate::ipc::{IpcResult, json};
use serde_json::{Value, json as value};
use tauri::{AppHandle, Manager};

pub fn handle(app: &AppHandle, channel: &str, _args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "app-platform-info" => Ok(value!({
            "platform": node_platform(),
            "arch": node_arch(),
            "version": system_version(),
        })),
        "app-is-packaged" => json(!cfg!(debug_assertions)),
        "app-quit" => {
            app.exit(0);
            json(())
        }
        "app-relaunch" => {
            app.request_restart();
            json(())
        }
        "app-reload" => main_window(app)
            .and_then(|window| window.reload().map_err(|e| e.to_string()))
            .and_then(json),
        "app-open-dev-tools" => main_window(app)
            .map(|window| window.open_devtools())
            .and_then(json),
        _ => return None,
    })
}

fn main_window(app: &AppHandle) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window("main")
        .ok_or_else(|| "main window not found".to_string())
}

/// `process.platform`.
fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// `process.arch`.
fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        other => other,
    }
}

/// `process.getSystemVersion()` on macOS: ProductVersion from SystemVersion.plist.
fn system_version() -> String {
    let plist = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist")
        .unwrap_or_default();
    plist
        .split("<key>ProductVersion</key>")
        .nth(1)
        .and_then(|rest| rest.split("<string>").nth(1))
        .and_then(|rest| rest.split("</string>").next())
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_names_match_node() {
        assert_eq!(node_platform(), "darwin");
        assert_eq!(node_arch(), "arm64");
        assert!(
            system_version()
                .split('.')
                .all(|part| part.parse::<u32>().is_ok())
        );
    }
}
