//! `userSettings` namespace (`src/main/db/handlers/user-settings-handler.ts`,
//! `src/main/db/models/user-setting.ts`).

use crate::backend::{Backend, Connected};
use crate::db::rows;
use crate::ipc::{IpcResult, json};
use serde_json::Value;

const CLOUDFLARE_TRANSCRIBE: &str = "cloudflare_transcribe";
const AZURE_OPENAI: &str = "azure_openai";
const PROVIDER_SELECTION_MIGRATION: &str = "provider_selection_migration_v1";

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let key = args.first().and_then(Value::as_str).unwrap_or_default();
    Some(match channel {
        "user-settings-get" if key == CLOUDFLARE_TRANSCRIBE => match backend.connected().await {
            Ok(connected) => cloudflare_transcribe_config(&connected).await,
            Err(error) => Err(error),
        },
        "user-settings-get" if key == AZURE_OPENAI => match backend.connected().await {
            Ok(connected) => get(&connected, key).await.map(locked_azure_provider_config),
            Err(error) => Err(error),
        },
        "user-settings-get" => match backend.connected().await {
            Ok(connected) => get(&connected, key).await,
            Err(error) => Err(error),
        },
        "user-settings-set" if key == CLOUDFLARE_TRANSCRIBE => Err("protected_user_setting".into()),
        "user-settings-set" if key == AZURE_OPENAI => {
            Err(crate::ipc::not_ported("user-settings-set:azure_openai"))
        }
        "user-settings-set" => match backend.connected().await {
            Ok(connected) => set(&connected, key, args.get(1).cloned().unwrap_or(Value::Null))
                .await
                .and_then(json),
            Err(error) => Err(error),
        },
        "user-settings-delete" => match backend.connected().await {
            Ok(connected) => delete(&connected, Some(key)).await.and_then(json),
            Err(error) => Err(error),
        },
        "user-settings-clear" => match backend.connected().await {
            Ok(connected) => delete(&connected, None).await.and_then(json),
            Err(error) => Err(error),
        },
        _ => return None,
    })
}

/// `UserSetting.get`: the stored text parsed as JSON, or the text itself.
pub async fn get(connected: &Connected, key: &str) -> IpcResult {
    let conn = connected.db.conn()?;
    let value = rows::query_scalar(
        &conn,
        "SELECT `value` FROM `user_settings` WHERE `key` = ?1 LIMIT 1",
        vec![key.into()],
    )
    .await?;
    Ok(match value {
        Some(Value::String(text)) => serde_json::from_str(&text).unwrap_or(Value::String(text)),
        Some(other) => other,
        None => Value::Null,
    })
}

/// `UserSetting.set`: objects are stored as JSON text, anything else as given.
pub async fn set(connected: &Connected, key: &str, value: Value) -> Result<(), String> {
    let text = match &value {
        Value::Object(_) | Value::Array(_) | Value::Null => value.to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let conn = connected.db.conn()?;
    let now = rows::now_sqlite_date();
    let updated = rows::execute(
        &conn,
        "UPDATE `user_settings` SET `value` = ?1, `updated_at` = ?2 WHERE `id` = (SELECT `id` FROM `user_settings` WHERE `key` = ?3 LIMIT 1)",
        vec![text.clone().into(), now.clone().into(), key.into()],
    )
    .await?;
    if updated == 0 {
        rows::execute(
            &conn,
            "INSERT INTO `user_settings` (`id`, `key`, `value`, `created_at`, `updated_at`) VALUES (?1, ?2, ?3, ?4, ?4)",
            vec![uuid::Uuid::new_v4().to_string().into(), key.into(), text.into(), now.into()],
        )
        .await?;
    }
    Ok(())
}

pub async fn delete(connected: &Connected, key: Option<&str>) -> Result<(), String> {
    let conn = connected.db.conn()?;
    match key {
        Some(key) => {
            rows::execute(
                &conn,
                "DELETE FROM `user_settings` WHERE `key` = ?1",
                vec![key.into()],
            )
            .await?
        }
        None => rows::execute(&conn, "DELETE FROM `user_settings`", vec![]).await?,
    };
    Ok(())
}

/// `readAzureProviderConfig`: the saved Azure OpenAI config without its key. Reading
/// Electron's safeStorage is not ported, so a saved key reads as a locked one, which the
/// renderer shows as "enter the key again"; failing instead stopped every provider loading.
fn locked_azure_provider_config(saved: Value) -> Value {
    match saved {
        Value::Null => Value::Null,
        Value::Object(mut config) => {
            if config.remove("encryptedKey").is_some() {
                config.remove("key");
                config.insert("credentialError".into(), "azure_key_unavailable".into());
            }
            Value::Object(config)
        }
        _ => serde_json::json!({ "credentialError": "azure_key_unavailable" }),
    }
}

/// `getCloudflareTranscribeConfig()`: the base URL, and whether a token is saved,
/// never the token itself.
pub async fn cloudflare_transcribe_config(connected: &Connected) -> IpcResult {
    let raw = get(connected, CLOUDFLARE_TRANSCRIBE).await?;
    let clean = |field: &str| {
        raw.get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    let (base_url, token) = (clean("baseUrl"), clean("encryptedToken"));
    Ok(
        serde_json::json!({ "baseUrl": base_url, "configured": !base_url.is_empty() && !token.is_empty() }),
    )
}

/// `UserSetting.migrateProviderSelections()` runs on every connect. Databases the
/// Electron app opened carry a finished marker; planning a new migration is not ported yet.
pub async fn check_provider_selection_migration(connected: &Connected) -> Result<(), String> {
    let marker = get(connected, PROVIDER_SELECTION_MIGRATION).await?;
    let status = marker.get("status").and_then(Value::as_str);
    if !matches!(status, Some("completed" | "restored")) {
        eprintln!("[db] provider selection migration is {status:?}; planning it is not ported yet");
    }
    Ok(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::db::Db;
    use serde_json::json;

    async fn connected(dir: &std::path::Path) -> Connected {
        let db = Db::open(&dir.join("db.sqlite"), &dir.join("backup"))
            .await
            .unwrap();
        Connected {
            db,
            connection_id: "c".into(),
            profile_id: "local".into(),
            learning: crate::commands::learning::LearningRuntime::new(
                dir.to_path_buf(),
                Box::new(crate::commands::learning::AcpGeneration::new(
                    std::sync::Arc::new(|_: &str| Err("native_unavailable".to_string())),
                )),
            ),
        }
    }

    #[tokio::test]
    async fn set_get_delete_like_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let connected = connected(dir.path()).await;
        assert_eq!(get(&connected, "language").await.unwrap(), Value::Null);
        set(&connected, "language", json!("th")).await.unwrap();
        assert_eq!(get(&connected, "language").await.unwrap(), json!("th"));
        set(&connected, "hotkeys", json!({"QuitApp": "Meta+Q"}))
            .await
            .unwrap();
        set(&connected, "hotkeys", json!({"QuitApp": "Meta+W"}))
            .await
            .unwrap();
        assert_eq!(
            get(&connected, "hotkeys").await.unwrap(),
            json!({"QuitApp": "Meta+W"})
        );
        // Numbers and booleans are stored as text and come back parsed, as JSON.parse does.
        set(&connected, "count", json!(3)).await.unwrap();
        assert_eq!(get(&connected, "count").await.unwrap(), json!(3));
        let conn = connected.db.conn().unwrap();
        let count = rows::query_scalar(
            &conn,
            "SELECT count(*) FROM user_settings WHERE key = 'hotkeys'",
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(count, Some(json!(1)));
        delete(&connected, Some("hotkeys")).await.unwrap();
        assert_eq!(get(&connected, "hotkeys").await.unwrap(), Value::Null);
        delete(&connected, None).await.unwrap();
        assert_eq!(get(&connected, "language").await.unwrap(), Value::Null);
    }

    #[tokio::test]
    async fn the_azure_provider_reads_without_its_key_so_other_providers_still_load() {
        let tmp = tempfile::tempdir().unwrap();
        let library = tmp.path().join("EnjoyLibrary");
        std::fs::create_dir_all(&library).unwrap();
        let settings = crate::settings::SettingsStore::new(&tmp.path().join("settings"));
        settings
            .set("library", json!(library.display().to_string()))
            .unwrap();
        settings
            .set("user", json!({"id": "local", "name": "Local"}))
            .unwrap();
        let backend = Backend::new(settings, tmp.path().join("Documents"), Box::new(|_, _| {}));
        let call = |channel: &'static str, args: Vec<Value>| {
            let backend = &backend;
            async move { handle(backend, channel, &args).await.unwrap() }
        };
        crate::ipc::dispatch_backend(&backend, "db-connect", &[])
            .await
            .unwrap()
            .unwrap();
        let read = || call("user-settings-get", vec![json!(AZURE_OPENAI)]);
        assert_eq!(read().await.unwrap(), Value::Null);

        let saved = json!({"endpoint": "https://x.openai.azure.com", "encryptedKey": "djEwAAAA", "models": {"default": "gpt"}});
        let connected = backend.connected().await.unwrap();
        set(&connected, AZURE_OPENAI, saved).await.unwrap();
        assert_eq!(
            read().await.unwrap(),
            json!({"endpoint": "https://x.openai.azure.com", "models": {"default": "gpt"}, "credentialError": "azure_key_unavailable"})
        );
        set(&connected, AZURE_OPENAI, json!({"endpoint": "https://y"}))
            .await
            .unwrap();
        assert_eq!(read().await.unwrap(), json!({"endpoint": "https://y"}));
    }
}
