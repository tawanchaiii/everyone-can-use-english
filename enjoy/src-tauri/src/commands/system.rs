//! `system` namespace: proxy settings (`src/main/window.ts`).

use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use serde_json::{Value, json as value};

pub fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "system-proxy-get" => proxy_get(backend),
        "system-proxy-set" => proxy_set(backend, args.first().cloned().unwrap_or(Value::Null)),
        // system-proxy-refresh and system-preferences-media-access need the webview: W1.2.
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
