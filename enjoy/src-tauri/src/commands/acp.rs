//! `acp` namespace (`src/main/agents/acp-ipc.ts`): `acp-status`, `acp-invoke`, `acp-cancel`
//! and the `acp-update` events. Like Electron, every call needs an open profile and
//! answers failures with a stable code only.

use crate::acp::{AcpError, TextRequest, agents};
use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use serde_json::Value;
use std::sync::Arc;

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "acp-status" => status(backend).await,
        "acp-invoke" => invoke(backend, args.first()).await,
        "acp-cancel" => cancel(backend, args.first()).await,
        _ => return None,
    })
}

async fn ready(backend: &Backend) -> Result<(), String> {
    backend
        .connected()
        .await
        .map(drop)
        .map_err(|_| "learning_not_ready".to_string())?;
    backend.acp.set_proxy(agents::proxy_environment(
        backend.settings.get("proxy")?.as_ref(),
    ));
    Ok(())
}

async fn status(backend: &Backend) -> IpcResult {
    ready(backend).await?;
    json(backend.acp.status().await)
}

async fn invoke(backend: &Backend, request: Option<&Value>) -> IpcResult {
    ready(backend).await?;
    let request: TextRequest = request
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .ok_or("acp_request_invalid")?;
    let events = backend.events.clone();
    let result = backend
        .acp
        .invoke(
            request,
            Arc::new(move |update| events("acp-update", vec![update])),
        )
        .await
        .map_err(|error: AcpError| error.safe_code().to_string())?;
    json(result)
}

async fn cancel(backend: &Backend, request_id: Option<&Value>) -> IpcResult {
    ready(backend).await?;
    let id = request_id
        .and_then(Value::as_str)
        .filter(|id| id.chars().count() <= 100)
        .ok_or("acp_request_failed")?;
    backend.acp.cancel(id).await;
    json(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use crate::settings::SettingsStore;
    use serde_json::json;

    fn backend() -> (tempfile::TempDir, Backend) {
        let dir = tempfile::tempdir().unwrap();
        let backend = Backend::new(
            SettingsStore::new(dir.path()),
            dir.path().into(),
            Box::new(|_, _| {}),
        );
        (dir, backend)
    }

    #[tokio::test]
    async fn claims_only_its_channels_and_needs_an_open_profile() {
        let (_dir, backend) = backend();
        assert!(handle(&backend, "audios-find-all", &[]).await.is_none());
        for channel in ["acp-status", "acp-invoke", "acp-cancel"] {
            let answer = handle(&backend, channel, &[json!("x")]).await.unwrap();
            assert_eq!(answer.unwrap_err(), "learning_not_ready", "{channel}");
        }
    }
}
