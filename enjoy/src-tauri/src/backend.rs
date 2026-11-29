//! Shared backend state and the library paths of `src/main/settings.ts`.

use crate::db::Db;
use crate::profile::{self, LocalProfile};
use crate::settings::SettingsStore;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::async_runtime::{Mutex, RwLock};

pub const LIBRARY_PATH_SUFFIX: &str = "EnjoyLibrary";
pub const DATABASE_NAMES: [&str; 2] = ["enjoy_database.sqlite", "enjoy_database_dev.sqlite"];

/// Sends `webContents.send(channel, ...args)` equivalents to the renderer. Shared, so a
/// background task (the video cover job) can emit after the call that started it returned.
pub type EventSink = Arc<dyn Fn(&str, Vec<Value>) + Send + Sync>;
pub type EventFn = Box<dyn Fn(&str, Vec<Value>) + Send + Sync>;

/// An [`EventSink`] that background work can hold on to.
pub type SharedEventSink = Arc<dyn Fn(&str, Vec<Value>) + Send + Sync>;

/// A model hook event held back: `(model, id, action, record)`.
pub type LateEvent = (&'static str, Value, &'static str, Value);

pub struct Backend {
    pub settings: SettingsStore,
    pub documents_dir: PathBuf,
    /// Shared so background work (the decompress tasks) can keep emitting after the call returns.
    pub events: SharedEventSink,
    /// Zip extractions in flight (`src/main/decompresser.ts`).
    pub decompress: crate::commands::decompress::Tasks,
    /// HTTP downloads in flight and finished (`src/main/downloader.ts`).
    pub downloads: crate::commands::downloads::Downloads,
    /// Text requests to installed ACP agents; cancelled when the profile database disconnects.
    pub acp: crate::acp::TextService,
    /// Parsed MDX/MDD files, so a lookup does not parse the whole index again.
    pub mdict_readers: crate::commands::mdict::Readers,
    /// `db-on-transaction` events Electron delivers after the call that caused them
    /// returned; the chat namespaces send them with their next call (see `commands/chat_common.rs`).
    pub late_events: std::sync::Mutex<Vec<LateEvent>>,
    /// The open profile database; `None` until `db-connect`.
    pub db: RwLock<Option<Arc<Connected>>>,
    /// Serializes connect, disconnect and restore, like `serializeLifecycle` in `src/main/db`.
    pub lifecycle: Mutex<()>,
}

/// [`Backend::notify`] for a task that only holds the sink.
pub fn notify(events: &EventSink, model: &str, id: &Value, action: &str, record: Value) {
    events(
        "db-on-transaction",
        vec![serde_json::json!({ "model": model, "id": id, "action": action, "record": record })],
    );
}

pub struct Connected {
    pub db: Db,
    pub connection_id: String,
    pub profile_id: String,
    /// The learning studio bound to this connection (`db.learning` in Electron).
    pub learning: crate::commands::learning::LearningRuntime,
}

impl Backend {
    pub fn new(settings: SettingsStore, documents_dir: PathBuf, events: EventFn) -> Self {
        Self {
            settings,
            documents_dir,
            events: events.into(),
            decompress: Default::default(),
            downloads: Default::default(),
            acp: crate::acp::TextService::new(),
            mdict_readers: Default::default(),
            late_events: std::sync::Mutex::new(Vec::new()),
            db: RwLock::new(None),
            lifecycle: Mutex::new(()),
        }
    }

    /// The open database, or the error a handler gives when there is none.
    pub async fn connected(&self) -> Result<Arc<Connected>, String> {
        self.db
            .read()
            .await
            .clone()
            .ok_or_else(|| "Database is not connected".to_string())
    }

    /// `mainWindow.win.webContents.send("db-on-transaction", ...)`, the model hooks' notification.
    pub fn notify(&self, model: &str, id: &Value, action: &str, record: Value) {
        notify(&self.events, model, id, action, record);
    }

    /// `settings.dbPath()`: the dev build uses its own file, as Electron's unpackaged app does.
    pub fn db_path(&self) -> Result<Option<PathBuf>, String> {
        let name = if cfg!(debug_assertions) {
            DATABASE_NAMES[1]
        } else {
            DATABASE_NAMES[0]
        };
        Ok(self.user_data_path()?.map(|dir| dir.join(name)))
    }
    /// The library folder, repaired the way Electron repairs it on every read.
    pub fn library_path(&self) -> Result<PathBuf, String> {
        match self.settings.get("library")? {
            Some(Value::String(library)) if !library.is_empty() => {
                let library = PathBuf::from(library);
                if library
                    .file_name()
                    .is_none_or(|name| name != LIBRARY_PATH_SUFFIX)
                {
                    self.settings.set(
                        "library",
                        Value::String(library.join(LIBRARY_PATH_SUFFIX).display().to_string()),
                    )?;
                }
            }
            _ => {
                let default = std::env::var("LIBRARY_PATH").unwrap_or_else(|_| {
                    self.documents_dir
                        .join(LIBRARY_PATH_SUFFIX)
                        .display()
                        .to_string()
                });
                self.settings.set("library", Value::String(default))?;
            }
        }
        let library = match self.settings.get("library")? {
            Some(Value::String(library)) => PathBuf::from(library),
            _ => return Err("library path missing from settings".into()),
        };
        fs::create_dir_all(&library)
            .map_err(|error| format!("Failed to create library: {error}"))?;
        Ok(library)
    }

    pub fn user_data_path(&self) -> Result<Option<PathBuf>, String> {
        let user_id = match self.settings.get("user.id")? {
            None | Some(Value::Null) | Some(Value::Bool(false)) => return Ok(None),
            Some(Value::String(id)) if id.is_empty() => return Ok(None),
            Some(Value::Number(id)) if id.as_f64() == Some(0.0) => return Ok(None),
            Some(Value::String(id)) => id,
            Some(other) => other.to_string(),
        };
        let user_data = self.library_path()?.join(user_id);
        fs::create_dir_all(&user_data)
            .map_err(|error| format!("Failed to create profile folder: {error}"))?;
        Ok(Some(user_data))
    }

    pub fn sessions(&self) -> Result<Vec<LocalProfile>, String> {
        Ok(profile::discover_local_profiles(
            &self.library_path()?,
            &DATABASE_NAMES,
        ))
    }

    pub fn persist_local_profile_pointer(
        &self,
        profile: &LocalProfile,
        ids_to_backup: &[String],
    ) -> Result<(), String> {
        profile::backup_settings_file(self.settings.file()).map_err(|error| error.to_string())?;
        let library = self.library_path()?;
        let unique: std::collections::BTreeSet<&String> = ids_to_backup.iter().collect();
        for id in unique {
            profile::backup_disconnected_profile(&library, id, &DATABASE_NAMES)
                .map_err(|error| error.to_string())?;
        }
        let value = serde_json::to_value(profile).map_err(|error| error.to_string())?;
        self.settings.set("user", value)
    }

    /// `localProfile()`: the stored profile when its folder exists, else the one the
    /// library resolves to, persisted with backups.
    pub fn local_profile(&self) -> Result<Option<LocalProfile>, String> {
        let stored = self.settings.get("user")?.unwrap_or(Value::Null);
        let current = profile::normalize_local_profile(&stored);
        let profiles = self.sessions()?;
        if let Some(current) = current {
            let known = profiles.iter().any(|profile| profile.id == current.id);
            if known || (profiles.is_empty() && current.id == profile::DEFAULT_LOCAL_PROFILE_ID) {
                return Ok(Some(current));
            }
        }
        let Some(resolved) = profile::resolve_profile_for_library(&stored, &profiles) else {
            return Ok(None);
        };
        let ids = if profiles.len() == 1 {
            vec![resolved.id.clone()]
        } else {
            Vec::new()
        };
        self.persist_local_profile_pointer(&resolved, &ids)?;
        Ok(Some(resolved))
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use serde_json::json;

    fn backend(dir: &std::path::Path) -> Backend {
        Backend::new(
            SettingsStore::new(&dir.join("userData")),
            dir.join("Documents"),
            Box::new(|_, _| {}),
        )
    }

    #[test]
    fn library_defaults_to_documents_and_appends_the_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let backend = backend(dir.path());
        assert_eq!(
            backend.library_path().unwrap(),
            dir.path().join("Documents/EnjoyLibrary")
        );
        backend
            .settings
            .set(
                "library",
                json!(dir.path().join("Elsewhere").display().to_string()),
            )
            .unwrap();
        assert_eq!(
            backend.library_path().unwrap(),
            dir.path().join("Elsewhere/EnjoyLibrary")
        );
        assert!(dir.path().join("Elsewhere/EnjoyLibrary").is_dir());
    }

    #[test]
    fn local_profile_keeps_a_known_profile_and_resolves_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let backend = backend(dir.path());
        // No profiles and no stored user: the default profile is persisted.
        assert_eq!(backend.local_profile().unwrap().unwrap().id, "local");
        assert_eq!(
            backend.settings.get("user").unwrap(),
            Some(json!({"id":"local","name":"Local","nameSource":"default"}))
        );
        // A stored profile whose folder has a database stays.
        let library = backend.library_path().unwrap();
        fs::create_dir_all(library.join("beta")).unwrap();
        fs::write(library.join("beta/enjoy_database.sqlite"), b"").unwrap();
        backend
            .settings
            .set("user", json!({"id":"beta","name":"Beta"}))
            .unwrap();
        assert_eq!(backend.local_profile().unwrap().unwrap().name, "Beta");
        // A stored profile with no folder moves to the only discovered one, with a backup.
        backend.settings.set("user", json!({"id":"gone"})).unwrap();
        assert_eq!(backend.local_profile().unwrap().unwrap().id, "beta");
        assert!(library.join("beta/backup").is_dir());
        assert_eq!(
            backend.user_data_path().unwrap(),
            Some(library.join("beta"))
        );
    }
}
