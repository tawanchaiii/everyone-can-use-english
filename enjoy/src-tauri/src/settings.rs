//! The Electron app's `settings.json` (electron-settings), read and written in place
//! so both apps share one file (ADR-005). Keys are lodash-style dot paths
//! (`user.id`), key order is kept, and writes are atomic like electron-settings'.

use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct SettingsStore {
    file: PathBuf,
    lock: Mutex<()>,
}

impl SettingsStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            file: dir.join("settings.json"),
            lock: Mutex::new(()),
        }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn get(&self, key: &str) -> Result<Option<Value>, String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "settings lock poisoned".to_string())?;
        let root = self.read()?;
        Ok(lookup(&root, key).cloned())
    }

    pub fn set(&self, key: &str, value: Value) -> Result<(), String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "settings lock poisoned".to_string())?;
        let mut root = self.read()?;
        assign(&mut root, key, value);
        self.write(&root)
    }

    /// `settings.getSync()`: the whole file.
    pub fn all(&self) -> Result<Map<String, Value>, String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "settings lock poisoned".to_string())?;
        self.read()
    }

    /// `settings.setSync(object)`: replace the whole file.
    pub fn replace(&self, root: Map<String, Value>) -> Result<(), String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "settings lock poisoned".to_string())?;
        self.write(&root)
    }

    fn read(&self) -> Result<Map<String, Value>, String> {
        let text = match fs::read_to_string(&self.file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(error) => return Err(format!("Failed to read settings: {error}")),
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Ok(Map::new()),
            Err(error) => Err(format!("Failed to parse settings: {error}")),
        }
    }

    fn write(&self, root: &Map<String, Value>) -> Result<(), String> {
        let dir = self.file.parent().ok_or("settings file has no folder")?;
        fs::create_dir_all(dir)
            .map_err(|error| format!("Failed to create settings folder: {error}"))?;
        let text = serde_json::to_string(root).map_err(|error| error.to_string())?;
        let temp = dir.join(format!(".settings.json.{}.tmp", std::process::id()));
        fs::write(&temp, text).map_err(|error| format!("Failed to write settings: {error}"))?;
        fs::rename(&temp, &self.file).map_err(|error| format!("Failed to save settings: {error}"))
    }
}

fn lookup<'a>(root: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    let mut parts = key.split('.');
    let mut current = root.get(parts.next()?)?;
    for part in parts {
        current = current.as_object()?.get(part)?;
    }
    Some(current)
}

fn assign(root: &mut Map<String, Value>, key: &str, value: Value) {
    let parts: Vec<&str> = key.split('.').collect();
    let Some((last, parents)) = parts.split_last() else {
        return;
    };
    let mut current = root;
    for part in parents {
        let entry = current
            .entry(part.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        let Value::Object(next) = entry else { return };
        current = next;
    }
    current.insert(last.to_string(), value);
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nested_keys_round_trip_and_keep_order() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("settings.json"), r#"{"library":"/L","user":{"id":"local","name":"Local"},"proxy":{"enabled":false,"url":""}}"#).unwrap();
        let store = SettingsStore::new(dir.path());
        assert_eq!(store.get("user.id").unwrap(), Some(json!("local")));
        assert_eq!(store.get("user.missing").unwrap(), None);
        store.set("user.name", json!("Champ")).unwrap();
        store.set("a.b.c", json!(1)).unwrap();
        let text = fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert_eq!(
            text,
            r#"{"library":"/L","user":{"id":"local","name":"Champ"},"proxy":{"enabled":false,"url":""},"a":{"b":{"c":1}}}"#
        );
    }

    #[test]
    fn missing_file_reads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path());
        assert_eq!(store.get("library").unwrap(), None);
    }
}
