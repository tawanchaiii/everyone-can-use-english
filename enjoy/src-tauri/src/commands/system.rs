//! `system` namespace: proxy settings (`src/main/window.ts`).

use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use serde_json::{Value, json as value};

pub fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "system-proxy-get" => proxy_get(backend),
        "system-proxy-set" => proxy_set(backend, args.first().cloned().unwrap_or(Value::Null)),
        "system-proxy-refresh" => proxy_refresh(backend),
        _ => return None,
    })
}

fn proxy_get(backend: &Backend) -> IpcResult {
    match backend.settings.get("proxy")? {
        Some(proxy) if is_truthy(&proxy) => Ok(proxy),
        _ => {
            let proxy = value!({ "enabled": false, "url": "" });
            backend.settings.set("proxy", proxy.clone())?;
            Ok(proxy)
        }
    }
}

/// `system-proxy-refresh`. Electron points the webview session at the proxy and drops its
/// connections. A Tauri webview takes its proxy only when it is created (research
/// `tauri-electron-apis.md` 9.7), so here the proxy applies to the backend's reqwest
/// clients, which are built per call; the webview keeps following the system proxy.
fn proxy_refresh(backend: &Backend) -> IpcResult {
    let config = proxy_get(backend)?;
    crate::http::set_proxy(proxy_server(&config)?);
    json(())
}

/// `http://host[:port]` for an enabled proxy: Electron's `proxyRules` kept only the host
/// of the URL, whatever its scheme, so a `socks5://` URL also becomes an HTTP proxy.
fn proxy_server(config: &Value) -> Result<Option<String>, String> {
    let enabled = config.get("enabled").is_some_and(is_truthy);
    let Some(url) = config.get("url").filter(|url| enabled && is_truthy(url)) else {
        return Ok(None);
    };
    let uri = url
        .as_str()
        .and_then(|url| tauri::Url::parse(url).ok())
        .ok_or("Invalid URL")?;
    let host = uri.host_str().unwrap_or_default();
    Ok(Some(match uri.port() {
        Some(port) => format!("http://{host}:{port}"),
        None => format!("http://{host}"),
    }))
}

fn proxy_set(backend: &Backend, mut config: Value) -> IpcResult {
    if !is_truthy(&config) {
        return Err("Invalid proxy config".into());
    }
    if let Some(object) = config.as_object_mut() {
        if !object.get("url").is_some_and(is_truthy) {
            object.insert("enabled".into(), Value::Bool(false));
        }
    }
    backend.settings.set("proxy", config)?;
    json(())
}

/// JavaScript truthiness of a JSON value.
pub fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::settings::SettingsStore;

    #[test]
    fn refresh_uses_the_host_of_an_enabled_proxy_only() {
        let server = |config: Value| proxy_server(&config);
        assert_eq!(
            server(value!({"enabled": false, "url": "http://p:1"})),
            Ok(None)
        );
        assert_eq!(server(value!({"enabled": true, "url": ""})), Ok(None));
        assert_eq!(
            server(value!({"enabled": true, "url": "http://user@proxy.local:8080/path"})),
            Ok(Some("http://proxy.local:8080".into()))
        );
        assert_eq!(
            server(value!({"enabled": true, "url": "socks5://10.0.0.1:1080"})),
            Ok(Some("http://10.0.0.1:1080".into()))
        );
        assert_eq!(
            server(value!({"enabled": true, "url": "http://proxy.local:80"})),
            Ok(Some("http://proxy.local".into()))
        );
        assert_eq!(
            server(value!({"enabled": true, "url": "not a url"})),
            Err("Invalid URL".into())
        );
    }

    #[test]
    fn proxy_defaults_and_disables_without_url() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Backend::new(
            SettingsStore::new(dir.path()),
            dir.path().into(),
            Box::new(|_, _| {}),
        );
        assert_eq!(
            proxy_get(&backend).unwrap(),
            value!({"enabled": false, "url": ""})
        );
        assert_eq!(
            proxy_set(&backend, Value::Null).unwrap_err(),
            "Invalid proxy config"
        );
        proxy_set(&backend, value!({"enabled": true, "url": ""})).unwrap();
        assert_eq!(
            proxy_get(&backend).unwrap(),
            value!({"enabled": false, "url": ""})
        );
        proxy_set(
            &backend,
            value!({"enabled": true, "url": "http://127.0.0.1:8080"}),
        )
        .unwrap();
        assert_eq!(
            proxy_get(&backend).unwrap(),
            value!({"enabled": true, "url": "http://127.0.0.1:8080"})
        );
    }
}
