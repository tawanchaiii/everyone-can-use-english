//! Port of `src/main/local-profile.ts`: which profile folder of the library is
//! the current user, and the backups taken before the pointer moves.

use serde::Serialize;
use serde_json::Value;
use std::cmp::Ordering;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_LOCAL_PROFILE_ID: &str = "local";
pub const DEFAULT_LOCAL_PROFILE_NAME: &str = "Local";
const NAME_SOURCES: [&str; 4] = ["explicit", "discovered", "default", "database"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalProfile {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_source: Option<String>,
}

fn is_profile_id(id: &str) -> bool {
    (1..=200).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// JavaScript `String(value ?? "")` for the values a settings file can hold.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

pub fn normalize_local_profile(value: &Value) -> Option<LocalProfile> {
    let candidate = value.as_object()?;
    let id = js_string(candidate.get("id"));
    if !is_profile_id(&id) {
        return None;
    }
    let name = match candidate.get("name").and_then(Value::as_str).map(str::trim) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => DEFAULT_LOCAL_PROFILE_NAME.to_string(),
    };
    let name_source = candidate
        .get("nameSource")
        .and_then(Value::as_str)
        .filter(|source| NAME_SOURCES.contains(source))
        .map(str::to_string);
    Some(LocalProfile {
        id,
        name,
        name_source,
    })
}

/// `String.prototype.localeCompare` (ICU root collation) restricted to profile ids:
/// `_` < `-` < digits < letters, letters case-insensitive with lowercase first on ties.
fn locale_compare(left: &str, right: &str) -> Ordering {
    fn primary(byte: u8) -> u8 {
        match byte {
            b'_' => 0,
            b'-' => 1,
            b'0'..=b'9' => 2 + (byte - b'0'),
            _ => 12 + (byte.to_ascii_lowercase() - b'a'),
        }
    }
    let primary_order = left.bytes().map(primary).cmp(right.bytes().map(primary));
    primary_order.then_with(|| {
        left.bytes()
            .zip(right.bytes())
            .find(|(a, b)| a != b)
            .map_or(Ordering::Equal, |(a, b)| {
                a.is_ascii_uppercase().cmp(&b.is_ascii_uppercase())
            })
    })
}

pub fn discover_local_profiles(library: &Path, database_names: &[&str]) -> Vec<LocalProfile> {
    let Ok(entries) = fs::read_dir(library) else {
        return Vec::new();
    };
    let mut profiles: Vec<LocalProfile> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_profile_id(name))
        .filter(|name| {
            database_names
                .iter()
                .any(|db| library.join(name).join(db).exists())
        })
        .map(|id| LocalProfile {
            id,
            name: DEFAULT_LOCAL_PROFILE_NAME.to_string(),
            name_source: Some("discovered".to_string()),
        })
        .collect();
    profiles.sort_by(|left, right| locale_compare(&left.id, &right.id));
    profiles
}

pub fn resolve_initial_local_profile(
    current: &Value,
    discovered: &[LocalProfile],
) -> Option<LocalProfile> {
    if let Some(stored) = normalize_local_profile(current) {
        return Some(stored);
    }
    if discovered.len() > 1 {
        return None;
    }
    Some(discovered.first().cloned().unwrap_or_else(|| LocalProfile {
        id: DEFAULT_LOCAL_PROFILE_ID.to_string(),
        name: DEFAULT_LOCAL_PROFILE_NAME.to_string(),
        name_source: Some("default".to_string()),
    }))
}

pub fn resolve_profile_for_library(
    current: &Value,
    discovered: &[LocalProfile],
) -> Option<LocalProfile> {
    match normalize_local_profile(current) {
        Some(stored) if discovered.iter().any(|profile| profile.id == stored.id) => Some(stored),
        _ => resolve_initial_local_profile(&Value::Null, discovered),
    }
}

fn unique_backup_path(candidate: PathBuf) -> PathBuf {
    let mut destination = candidate.clone();
    let mut sequence = 1;
    while destination.exists() {
        destination = PathBuf::from(format!("{}.{sequence}", candidate.display()));
        sequence += 1;
    }
    destination
}

pub fn now_millis() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    format!("{millis:0>13}")
}

/// `copyFileSync(source, destination, COPYFILE_EXCL)` followed by `chmod 600`.
fn copy_exclusive(source: &Path, destination: &Path) -> io::Result<()> {
    let mut input = fs::File::open(source)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    io::copy(&mut input, &mut output)?;
    fs::set_permissions(destination, fs::Permissions::from_mode(0o600))
}

pub fn backup_settings_file(settings_file: &Path) -> io::Result<Option<PathBuf>> {
    if !settings_file.exists() {
        return Ok(None);
    }
    let destination = unique_backup_path(PathBuf::from(format!(
        "{}.local-profile.{}.bak",
        settings_file.display(),
        now_millis()
    )));
    copy_exclusive(settings_file, &destination)?;
    Ok(Some(destination))
}

pub fn backup_disconnected_profile(
    library: &Path,
    profile_id: &str,
    database_names: &[&str],
) -> io::Result<Option<PathBuf>> {
    let profile_root = library.join(profile_id);
    let databases: Vec<PathBuf> = database_names
        .iter()
        .map(|name| profile_root.join(name))
        .filter(|path| path.exists())
        .collect();
    if databases.is_empty() {
        return Ok(None);
    }
    let destination = unique_backup_path(
        profile_root
            .join("backup")
            .join(format!("local-profile-pointer-{}", now_millis())),
    );
    fs::create_dir_all(&destination)?;
    if let Some(parent) = destination.parent() {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o700))?;
    for database in databases {
        for suffix in ["", "-wal", "-shm"] {
            let source = PathBuf::from(format!("{}{suffix}", database.display()));
            if let Some(name) = source.file_name().filter(|_| source.exists()) {
                copy_exclusive(&source, &destination.join(name))?;
            }
        }
    }
    Ok(Some(destination))
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use serde_json::json;

    fn profile(id: &str, name: &str, source: Option<&str>) -> LocalProfile {
        LocalProfile {
            id: id.into(),
            name: name.into(),
            name_source: source.map(Into::into),
        }
    }

    #[test]
    fn normalize_matches_the_typescript_rules() {
        assert_eq!(normalize_local_profile(&json!(null)), None);
        assert_eq!(normalize_local_profile(&json!("local")), None);
        assert_eq!(normalize_local_profile(&json!({"id": "bad id"})), None);
        assert_eq!(normalize_local_profile(&json!({"id": ""})), None);
        assert_eq!(
            normalize_local_profile(&json!({"id": "a".repeat(201)})),
            None
        );
        assert_eq!(
            normalize_local_profile(&json!({"id": 42})),
            Some(profile("42", "Local", None))
        );
        assert_eq!(
            normalize_local_profile(&json!({"id": "local", "name": "  "})),
            Some(profile("local", "Local", None))
        );
        assert_eq!(
            normalize_local_profile(
                &json!({"id": "local", "name": " Champ ", "nameSource": "database"})
            ),
            Some(profile("local", "Champ", Some("database")))
        );
        assert_eq!(
            normalize_local_profile(&json!({"id": "x", "nameSource": "other"})),
            Some(profile("x", "Local", None))
        );
        assert_eq!(normalize_local_profile(&json!({"id": "ไทย"})), None);
    }

    #[test]
    fn serializes_like_the_electron_object() {
        assert_eq!(
            serde_json::to_value(profile("local", "Local", None)).unwrap(),
            json!({"id":"local","name":"Local"})
        );
        assert_eq!(
            serde_json::to_value(profile("local", "Local", Some("default"))).unwrap(),
            json!({"id":"local","name":"Local","nameSource":"default"})
        );
    }

    #[test]
    fn locale_compare_orders_like_icu() {
        // Expected order printed by Node 24: [...].sort((l, r) => l.localeCompare(r)).
        let mut ids = vec![
            "b", "B", "a", "A", "10", "2", "_x", "-x", "local", "a-b", "a_b", "ab", "a1",
        ];
        ids.sort_by(|l, r| locale_compare(l, r));
        assert_eq!(
            ids,
            vec![
                "_x", "-x", "10", "2", "a", "A", "a_b", "a-b", "a1", "ab", "b", "B", "local"
            ]
        );
    }

    #[test]
    fn discovers_profile_folders_with_a_database() {
        let dir = tempfile::tempdir().unwrap();
        for (name, db) in [
            ("local", true),
            ("beta", true),
            ("empty", false),
            ("bad name", true),
        ] {
            fs::create_dir_all(dir.path().join(name)).unwrap();
            if db {
                fs::write(dir.path().join(name).join("enjoy_database_dev.sqlite"), b"").unwrap();
            }
        }
        fs::write(dir.path().join("file"), b"").unwrap();
        let found = discover_local_profiles(
            dir.path(),
            &["enjoy_database.sqlite", "enjoy_database_dev.sqlite"],
        );
        assert_eq!(
            found,
            vec![
                profile("beta", "Local", Some("discovered")),
                profile("local", "Local", Some("discovered"))
            ]
        );
        assert!(discover_local_profiles(&dir.path().join("missing"), &["x"]).is_empty());
    }

    #[test]
    fn resolves_like_the_typescript_rules() {
        let one = vec![profile("beta", "Local", Some("discovered"))];
        let two = vec![
            profile("a", "Local", Some("discovered")),
            profile("b", "Local", Some("discovered")),
        ];
        assert_eq!(
            resolve_initial_local_profile(&json!(null), &[]),
            Some(profile("local", "Local", Some("default")))
        );
        assert_eq!(
            resolve_initial_local_profile(&json!(null), &one),
            Some(one[0].clone())
        );
        assert_eq!(resolve_initial_local_profile(&json!(null), &two), None);
        assert_eq!(
            resolve_initial_local_profile(&json!({"id": "z"}), &two),
            Some(profile("z", "Local", None))
        );
        assert_eq!(
            resolve_profile_for_library(&json!({"id": "b"}), &two),
            Some(profile("b", "Local", None))
        );
        assert_eq!(
            resolve_profile_for_library(&json!({"id": "z"}), &one),
            Some(one[0].clone())
        );
        assert_eq!(resolve_profile_for_library(&json!({"id": "z"}), &two), None);
    }

    #[test]
    fn backups_copy_databases_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("local");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("enjoy_database.sqlite"), b"db").unwrap();
        fs::write(root.join("enjoy_database.sqlite-wal"), b"wal").unwrap();
        let backup = backup_disconnected_profile(dir.path(), "local", &["enjoy_database.sqlite"])
            .unwrap()
            .unwrap();
        assert_eq!(
            fs::read(backup.join("enjoy_database.sqlite")).unwrap(),
            b"db"
        );
        assert_eq!(
            fs::read(backup.join("enjoy_database.sqlite-wal")).unwrap(),
            b"wal"
        );
        assert!(!backup.join("enjoy_database.sqlite-shm").exists());
        assert_eq!(
            backup_disconnected_profile(dir.path(), "nobody", &["enjoy_database.sqlite"]).unwrap(),
            None
        );

        let settings = dir.path().join("settings.json");
        assert_eq!(backup_settings_file(&settings).unwrap(), None);
        fs::write(&settings, b"{}").unwrap();
        let copy = backup_settings_file(&settings).unwrap().unwrap();
        assert!(
            copy.display()
                .to_string()
                .contains("settings.json.local-profile.")
        );
        assert_eq!(
            fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
