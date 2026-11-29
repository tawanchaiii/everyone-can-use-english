//! `appSettings` namespace (`src/main/settings.ts` handlers).

use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use serde_json::Value;

pub fn handle(backend: &Backend, channel: &str, _args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "app-settings-get-library" => backend
            .library_path()
            .and_then(|_| json(backend.settings.get("library")?)),
        "app-settings-get-user" => backend.local_profile().and_then(json),
        "app-settings-get-user-data-path" => backend.user_data_path().and_then(json),
        "app-settings-get-sessions" => backend.sessions().and_then(json),
        // set-library and set-user disconnect and reconnect the database: ported with W2.1.
        _ => return None,
    })
}
