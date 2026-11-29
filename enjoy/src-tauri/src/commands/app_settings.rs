//! `appSettings` namespace (`src/main/settings.ts` handlers).

use crate::backend::Backend;
use crate::commands::db;
use crate::ipc::{IpcResult, json};
use crate::profile::normalize_local_profile;
use serde_json::Value;

pub fn handle(backend: &Backend, channel: &str, _args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "app-settings-get-library" => backend
            .library_path()
            .and_then(|_| json(backend.settings.get("library")?)),
        "app-settings-get-user" => backend.local_profile().and_then(json),
        "app-settings-get-user-data-path" => backend.user_data_path().and_then(json),
        "app-settings-get-sessions" => backend.sessions().and_then(json),
        _ => return None,
    })
}

/// The appSettings channels that disconnect the database first.
pub async fn handle_async(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "app-settings-set-user" => set_user(backend, args.first().unwrap_or(&Value::Null))
            .await
            .and_then(json),
        // set-library moves the profile pointer between libraries: not ported yet.
        _ => return None,
    })
}

/// `app-settings-set-user`: switching to another profile disconnects the database
/// and backs up both profiles before the pointer moves; renaming keeps the connection.
async fn set_user(backend: &Backend, user: &Value) -> Result<(), String> {
    let mut next = normalize_local_profile(user).ok_or("Invalid profile identity")?;
    next.name_source
        .get_or_insert_with(|| "explicit".to_string());
    let stored = backend.settings.get("user")?.unwrap_or(Value::Null);
    let current = normalize_local_profile(&stored);
    let switching = current.as_ref().map(|profile| profile.id.as_str()) != Some(next.id.as_str());
    if switching {
        db::disconnect(backend, None).await?;
    }
    let ids: Vec<String> = if switching {
        current
            .map(|profile| profile.id)
            .into_iter()
            .chain([next.id.clone()])
            .collect()
    } else {
        Vec::new()
    };
    backend.persist_local_profile_pointer(&next, &ids)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::settings::SettingsStore;
    use serde_json::json;

    #[tokio::test]
    async fn set_user_renames_in_place_and_switches_with_backups() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsStore::new(&dir.path().join("settings"));
        settings
            .set(
                "library",
                json!(dir.path().join("EnjoyLibrary").display().to_string()),
            )
            .unwrap();
        settings
            .set("user", json!({"id": "local", "name": "Local"}))
            .unwrap();
        let backend = Backend::new(settings, dir.path().into(), Box::new(|_, _| {}));
        let connected = db::handle(&backend, "db-connect", &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(connected["state"], "connected");

        set_user(&backend, &json!({"id": "local", "name": "Champ"}))
            .await
            .unwrap();
        assert!(
            backend.db.read().await.is_some(),
            "renaming keeps the connection"
        );
        assert_eq!(
            backend.settings.get("user").unwrap(),
            Some(json!({"id": "local", "name": "Champ", "nameSource": "explicit"}))
        );

        set_user(
            &backend,
            &json!({"id": "beta", "name": "Beta", "nameSource": "database"}),
        )
        .await
        .unwrap();
        assert!(backend.db.read().await.is_none(), "switching disconnects");
        assert_eq!(
            backend.settings.get("user.id").unwrap(),
            Some(json!("beta"))
        );
        assert!(
            dir.path()
                .join("EnjoyLibrary/local/backup")
                .read_dir()
                .unwrap()
                .any(|e| e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("local-profile-pointer-"))
        );

        assert_eq!(
            set_user(&backend, &json!({"id": "../x"}))
                .await
                .unwrap_err(),
            "Invalid profile identity"
        );
    }
}
