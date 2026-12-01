//! `db` namespace: connect, disconnect, backup and restore (`src/main/db/index.ts`).

use crate::backend::{Backend, Connected};
use crate::commands::{learning, user_settings};
use crate::db::Db;
use crate::i18n::t;
use crate::ipc::{IpcResult, json};
use serde_json::{Value, json as value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "db-connect" => connect(backend).await,
        "db-disconnect" => match args
            .first()
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            Some(id) => disconnect(backend, Some(id)).await.and_then(|()| json(())),
            None => json(()),
        },
        "db-backup" => {
            let _lifecycle = backend.lifecycle.lock().await;
            backup(backend, false).await.and_then(|_| json(()))
        }
        "db-restore" => match args.first().and_then(Value::as_str) {
            Some(path) => restore(backend, Path::new(path))
                .await
                .and_then(|()| json(())),
            None => json(()),
        },
        _ => return None,
    })
}

/// `db-connect` never rejects: failures come back as `{ state: "error" }`.
async fn connect(backend: &Backend) -> IpcResult {
    let path = backend
        .db_path()
        .ok()
        .flatten()
        .map(|path| path.display().to_string());
    let Ok(_lifecycle) = backend.lifecycle.try_lock() else {
        return Ok(value!({ "state": "connecting", "path": path, "error": null }));
    };
    match connect_internal(backend).await {
        Ok(connected) => Ok(value!({
            "state": "connected",
            "path": path,
            "error": null,
            "connectionId": connected.connection_id,
            "profileId": connected.profile_id,
        })),
        Err(error) => Ok(value!({ "state": "error", "error": error, "path": path })),
    }
}

pub async fn connect_internal(backend: &Backend) -> Result<Arc<Connected>, String> {
    if let Some(connected) = backend.db.read().await.clone() {
        return Ok(connected);
    }
    let path = backend.db_path()?.ok_or("Db path is not ready")?;
    if let Some((pid, command)) = other_process_with_file_open(&path) {
        return Err(file_in_use_error(pid, &command));
    }
    let backup_dir = backup_dir(backend)?;
    let db = Db::open(&path, &backup_dir).await?;
    let profile_id = match backend.settings.get("user.id")? {
        Some(Value::String(id)) if !id.is_empty() => id,
        Some(Value::Number(id)) => id.to_string(),
        _ => return Err("Database profile is not ready".into()),
    };
    // The learning asset root lives under the canonical profile folder (`fs.realpath`), because
    // the asset store refuses symlinked path components.
    let user_data = backend
        .user_data_path()?
        .ok_or("Database profile is not ready")?;
    let user_data = fs::canonicalize(&user_data).map_err(|error| error.to_string())?;
    backend.acp.set_proxy(crate::acp::agents::proxy_environment(
        backend.settings.get("proxy")?.as_ref(),
    ));
    let generation = Box::new(learning::AcpGeneration::new(backend.acp.resolver()));
    let connected = Arc::new(Connected {
        db,
        connection_id: uuid::Uuid::new_v4().to_string(),
        profile_id,
        learning: learning::LearningRuntime::new(user_data, generation),
    });
    learning::open(&connected).await?;
    *backend.db.write().await = Some(connected.clone());
    if let Err(error) = backup(backend, false).await {
        eprintln!("[db] daily backup failed: {error}");
    }
    user_settings::check_provider_selection_migration(&connected).await?;
    let language = user_settings::get(&connected, "language").await?;
    crate::i18n::set_language(language.as_str());
    Ok(connected)
}

pub async fn disconnect(backend: &Backend, connection_id: Option<&str>) -> Result<(), String> {
    let _lifecycle = backend.lifecycle.lock().await;
    let mut slot = backend.db.write().await;
    if connection_id.is_some_and(|id| {
        slot.as_ref()
            .is_some_and(|current| current.connection_id != id)
    }) {
        return Ok(());
    }
    let closing = slot.take();
    drop(slot);
    // A profile change ends its agent requests (`registerCancellation` of the profile scope).
    backend.acp.close().await;
    // Learning writes in flight finish on the old connection before it goes away.
    if let Some(connected) = closing {
        connected.learning.close().await;
    }
    Ok(())
}

fn backup_dir(backend: &Backend) -> Result<PathBuf, String> {
    Ok(backend
        .user_data_path()?
        .ok_or("Db path is not ready")?
        .join("backup"))
}

/// `db.backup()`: at most one copy a day, ten kept. The copy is a `VACUUM INTO`
/// snapshot, because a WAL database's main file alone can miss committed pages.
async fn backup(backend: &Backend, force: bool) -> Result<Option<PathBuf>, String> {
    let Some(path) = backend.db_path()? else {
        return Ok(None);
    };
    let connected = backend.connected().await?;
    let dir = backup_dir(backend)?;
    fs::create_dir_all(&dir).map_err(|error| format!("Failed to create backup folder: {error}"))?;
    let base = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut existing: Vec<String> = fs::read_dir(&dir)
        .map_err(|error| error.to_string())?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(&base))
        .collect();
    existing.sort();
    let last = existing.pop();
    let last_millis = last.as_deref().and_then(thirteen_digits);
    let day_ago = chrono::Utc::now().timestamp_millis() - 24 * 60 * 60 * 1000;
    if !force && last_millis.is_some_and(|millis| millis > day_ago) {
        return Ok(None);
    }
    if existing.len() >= 10 {
        let _ = fs::remove_file(dir.join(&existing[0]));
    }
    let destination = dir.join(format!("{base}.{}", crate::profile::now_millis()));
    let conn = connected.db.conn()?;
    let target = destination.display().to_string().replace('\'', "''");
    conn.execute(format!("VACUUM INTO '{target}'"), ())
        .await
        .map_err(|error| format!("Backup failed: {error}"))?;
    Ok(Some(destination))
}

fn thirteen_digits(name: &str) -> Option<i64> {
    let bytes = name.as_bytes();
    (0..bytes.len().saturating_sub(12))
        .find(|&start| bytes[start..start + 13].iter().all(u8::is_ascii_digit))
        .and_then(|start| name[start..start + 13].parse().ok())
}

/// `db.restore()`: swap the file in while disconnected, dropping the old WAL so it
/// cannot replay onto the restored pages, then connect again.
async fn restore(backend: &Backend, source: &Path) -> Result<(), String> {
    let Some(path) = backend.db_path()? else {
        return Ok(());
    };
    if !source.exists() {
        return Ok(());
    }
    disconnect(backend, None).await?;
    let _lifecycle = backend.lifecycle.lock().await;
    let copied = fs::copy(source, &path)
        .map_err(|error| error.to_string())
        .and_then(|_| {
            for suffix in ["-wal", "-shm"] {
                let side = PathBuf::from(format!("{}{suffix}", path.display()));
                if side.exists() {
                    fs::remove_file(&side).map_err(|error| error.to_string())?;
                }
            }
            Ok(())
        });
    let reconnected = connect_internal(backend).await.map(|_| ());
    copied.and(reconnected)
}

/// ADR-012: Turso must not share a database file with another writer.
fn other_process_with_file_open(path: &Path) -> Option<(u32, String)> {
    let output = std::process::Command::new("/usr/sbin/lsof")
        .args(["+c", "0", "-F", "pc", "--"])
        .arg(path)
        .output()
        .ok()?;
    other_holder(&String::from_utf8_lossy(&output.stdout), std::process::id())
}

/// The first process other than `own` in `lsof -F pc` output, with its command name.
fn other_holder(lsof: &str, own: u32) -> Option<(u32, String)> {
    let mut pid = None;
    for line in lsof.lines() {
        if let Some(found) = line.strip_prefix('p') {
            pid = found.parse::<u32>().ok().filter(|found| *found != own);
        } else if let (Some(found), Some(command)) = (pid, line.strip_prefix('c')) {
            return Some((found, command.to_string()));
        }
    }
    None
}

/// iCloud Drive's daemon opens files in the folders it syncs (Desktop and Documents), so
/// a library there is blocked whenever iCloud is uploading it.
fn file_in_use_error(pid: u32, command: &str) -> String {
    if matches!(command, "fileproviderd" | "bird") {
        t("databaseInICloud", &[])
    } else {
        t(
            "databaseInUse",
            &[("app", command), ("pid", &pid.to_string())],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_other_process_that_holds_the_database() {
        let lsof = "p100\ncenjoy\nf12\np744\ncfileproviderd\nf39\n";
        assert_eq!(other_holder(lsof, 100), Some((744, "fileproviderd".into())));
        assert_eq!(other_holder("p100\ncenjoy\nf12\n", 100), None);
        assert_eq!(other_holder("", 100), None);
    }

    #[test]
    fn finds_the_backup_timestamp() {
        assert_eq!(
            thirteen_digits("enjoy_database.sqlite.1795942561984"),
            Some(1_795_942_561_984)
        );
        assert_eq!(
            thirteen_digits("enjoy_database.sqlite.pre-turso.1795942561984"),
            Some(1_795_942_561_984)
        );
        assert_eq!(thirteen_digits("enjoy_database.sqlite"), None);
    }
}
