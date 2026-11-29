//! `app` namespace: platform facts and app lifecycle (`src/main/window.ts`).

use crate::backend::Backend;
use crate::commands::{app_data, db};
use crate::ipc::{IpcResult, json};
use serde_json::{Value, json as value};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

const DEFAULT_REPOSITORY_URL: &str = "https://github.com/thuongtin/everyone-can-use-english";

pub async fn handle(app: &AppHandle, channel: &str, args: &[Value]) -> Option<IpcResult> {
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
        "app-reset" => reset(app).await,
        // Electron answers false while no update feed is configured. Tauri's updater
        // is not wired in yet (W7.1), so no feed exists and both channels say so.
        "app-check-for-updates" => json(false),
        "app-quit-and-install" => json(false),
        "app-create-issue" => {
            let url = issue_url(
                &repository_url(),
                &app.package_info().version.to_string(),
                &format!("{} {} {}", node_platform(), node_arch(), system_version()),
                &js_string(args.first()),
                &js_string(args.get(1)),
            );
            // Electron does not wait for openExternal or report its failure.
            let _ = app.opener().open_url(url, None::<&str>);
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

/// `app-reset`: close the database, delete the profile folder and `settings.json`,
/// then start the app again.
async fn reset(app: &AppHandle) -> IpcResult {
    let backend = app.state::<Backend>();
    db::disconnect(&backend, None).await?;
    app_data::reset_files(&backend)?;
    app.request_restart();
    json(())
}

/// `String(value)` for a handler argument.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// `DISTRIBUTION_CONFIG.repositoryUrl`: `ENJOY_REPO_URL` at build time when it is a safe
/// http(s) URL, else the fork's repository.
fn repository_url() -> String {
    safe_repository_url(option_env!("ENJOY_REPO_URL"))
}

fn safe_repository_url(configured: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|value| {
            tauri::Url::parse(value).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.host_str().is_some_and(|host| {
                        !host.is_empty() && !crate::network_policy::is_retired_enjoy_hostname(host)
                    })
                    && url.username().is_empty()
                    && url.password().is_none()
            })
        })
        .unwrap_or(DEFAULT_REPOSITORY_URL)
        .to_string()
}

/// The GitHub "new issue" link `app-create-issue` opens.
fn issue_url(repository: &str, version: &str, platform: &str, title: &str, log: &str) -> String {
    let body = format!(
        "**Version**\n\n{version}\n\n**Platform**\n\n{platform}\n\n**Log**\n```\n{log}\n```\n  "
    );
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("title", title)
        .append_pair("body", &body)
        .finish();
    format!("{}/issues/new?{query}", repository.trim_end_matches('/'))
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
    fn issue_link_encodes_like_url_search_params() {
        let url = issue_url(
            "https://example.com/repo/",
            "1.2.3",
            "darwin arm64 15.1",
            "Bug & more",
            "line1\nline2",
        );
        assert_eq!(
            url,
            "https://example.com/repo/issues/new?title=Bug+%26+more&body=**Version**%0A%0A1.2.3%0A%0A**Platform**%0A%0Adarwin+arm64+15.1%0A%0A**Log**%0A%60%60%60%0Aline1%0Aline2%0A%60%60%60%0A++"
        );
        assert_eq!(js_string(None), "undefined");
        assert_eq!(js_string(Some(&value!(null))), "null");
    }

    #[test]
    fn repository_url_falls_back_unless_the_configured_one_is_safe() {
        assert_eq!(safe_repository_url(None), DEFAULT_REPOSITORY_URL);
        assert_eq!(
            safe_repository_url(Some(" https://git.example/r ")),
            "https://git.example/r"
        );
        for bad in [
            "ftp://git.example/r",
            "https://user:pw@git.example/r",
            "https://enjoy.bot/r",
            "nope",
        ] {
            assert_eq!(
                safe_repository_url(Some(bad)),
                DEFAULT_REPOSITORY_URL,
                "{bad}"
            );
        }
    }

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
