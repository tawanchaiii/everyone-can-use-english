//! `appSettings` namespace (`src/main/settings.ts` handlers).

use crate::backend::Backend;
use crate::backend::{DATABASE_NAMES, LIBRARY_PATH_SUFFIX};
use crate::commands::db;
use crate::commands::system::is_truthy;
use crate::ipc::{IpcResult, json};
use crate::profile::{self, normalize_local_profile};
use serde_json::{Map, Value};
use std::fs;
use std::path::Path;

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
        "app-settings-set-library" => set_library(backend, args.first().unwrap_or(&Value::Null))
            .await
            .and_then(json),
        _ => return None,
    })
}

/// `app-settings-set-library`: point the app at another library folder. The database is
/// closed, `settings.json` and both profiles are backed up, the profile pointer moves to
/// the profile the new library resolves to, and the database reopens. Any failure puts
/// the previous settings back and reopens the previous database.
async fn set_library(backend: &Backend, library: &Value) -> Result<(), String> {
    let library = library
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or("Invalid library path")?;
    let dir = if library
        .file_name()
        .is_some_and(|name| name == LIBRARY_PATH_SUFFIX)
    {
        library.to_path_buf()
    } else {
        library.join(LIBRARY_PATH_SUFFIX)
    };
    let previous_library = backend.library_path()?;
    if previous_library == dir {
        return Ok(());
    }
    let previous_settings = backend.settings.all()?;
    let previous_user = previous_settings
        .get("user")
        .cloned()
        .unwrap_or(Value::Null);
    let moved = move_library(
        backend,
        &dir,
        &previous_library,
        &previous_settings,
        &previous_user,
    )
    .await;
    if moved.is_err() {
        // Keep the original failure for the caller, as Electron does.
        {
            let _lifecycle = backend.lifecycle.lock().await;
            *backend.db.write().await = None;
            let _ = backend.settings.replace(previous_settings);
        }
        if is_truthy(&previous_user) {
            let _lifecycle = backend.lifecycle.lock().await;
            let _ = db::connect_internal(backend).await;
        }
    }
    moved
}

async fn move_library(
    backend: &Backend,
    dir: &Path,
    previous_library: &Path,
    previous_settings: &Map<String, Value>,
    previous_user: &Value,
) -> Result<(), String> {
    let io_error = |error: std::io::Error| error.to_string();
    let next = {
        let _lifecycle = backend.lifecycle.lock().await;
        *backend.db.write().await = None;
        fs::create_dir_all(dir).map_err(io_error)?;
        profile::backup_settings_file(backend.settings.file()).map_err(io_error)?;
        if let Some(current) = normalize_local_profile(previous_user) {
            profile::backup_disconnected_profile(previous_library, &current.id, &DATABASE_NAMES)
                .map_err(io_error)?;
        }
        let targets = profile::discover_local_profiles(dir, &DATABASE_NAMES);
        let next = profile::resolve_profile_for_library(previous_user, &targets);
        if let Some(next) = &next {
            profile::backup_disconnected_profile(dir, &next.id, &DATABASE_NAMES)
                .map_err(io_error)?;
        }
        let mut settings = previous_settings.clone();
        settings.insert("library".into(), Value::String(dir.display().to_string()));
        match &next {
            Some(next) => {
                let user = serde_json::to_value(next).map_err(|error| error.to_string())?;
                settings.insert("user".into(), user);
            }
            None => {
                settings.shift_remove("user");
            }
        }
        backend.settings.replace(settings)?;
        next
    };
    if next.is_some() {
        let _lifecycle = backend.lifecycle.lock().await;
        db::connect_internal(backend).await?;
    }
    Ok(())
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
    async fn set_library_moves_the_pointer_with_backups_and_rolls_back_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsStore::new(&dir.path().join("settings"));
        let old = dir.path().join("Old");
        settings
            .set("library", json!(old.display().to_string()))
            .unwrap();
        settings
            .set("user", json!({"id": "local", "name": "Local"}))
            .unwrap();
        settings
            .set("proxy", json!({"enabled": false, "url": ""}))
            .unwrap();
        let backend = Backend::new(settings, dir.path().into(), Box::new(|_, _| {}));
        db::handle(&backend, "db-connect", &[])
            .await
            .unwrap()
            .unwrap();
        let old_library = old.join("EnjoyLibrary");
        assert_eq!(backend.library_path().unwrap(), old_library);

        assert_eq!(
            set_library(&backend, &json!("relative/path"))
                .await
                .unwrap_err(),
            "Invalid library path"
        );
        // The same library is a no-op that keeps the connection.
        set_library(&backend, &json!(old.display().to_string()))
            .await
            .unwrap();
        assert!(backend.db.read().await.is_some());

        let new = dir.path().join("New");
        set_library(&backend, &json!(new.display().to_string()))
            .await
            .unwrap();
        let new_library = new.join("EnjoyLibrary");
        assert_eq!(
            backend.settings.get("library").unwrap(),
            Some(json!(new_library.display().to_string()))
        );
        assert_eq!(
            backend.settings.get("user").unwrap(),
            Some(json!({"id": "local", "name": "Local", "nameSource": "default"}))
        );
        assert_eq!(
            backend.settings.get("proxy.enabled").unwrap(),
            Some(json!(false)),
            "other settings survive"
        );
        assert!(
            new_library.join("local").is_dir(),
            "the new profile database opens"
        );
        assert!(backend.db.read().await.is_some());
        let backed_up = |library: &Path| {
            library.join("local/backup").read_dir().unwrap().any(|e| {
                e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("local-profile-pointer-")
            })
        };
        assert!(backed_up(&old_library), "the old profile is backed up");
        assert!(dir.path().join("settings").read_dir().unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".local-profile.")
        }));

        // A library that cannot be created leaves settings and the connection as they were.
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, b"file").unwrap();
        let before = backend.settings.all().unwrap();
        set_library(
            &backend,
            &json!(blocker.join("inside").display().to_string()),
        )
        .await
        .unwrap_err();
        assert_eq!(backend.settings.all().unwrap(), before);
        assert!(backend.db.read().await.is_some());
    }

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
