//! `dict` namespace (`DictHandler` in `src/main/dict.ts`): the legacy preset dictionaries,
//! zipped SQLite files unpacked to `<library>/dictionaries/<name>/`. The SQLite file is opened
//! read-only so turso never converts it to WAL (ADR-012).

use super::decompress;
use super::legacy_dicts::LEGACY_DICTS;
use crate::backend::Backend;
use crate::db::rows;
use crate::ipc::{IpcResult, json};
use base64::Engine;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// `<library>/dictionaries`, created on demand like the `dictsPath` getters.
pub fn dictionaries_dir(backend: &Backend) -> Result<PathBuf, String> {
    let dir = backend.library_path()?.join("dictionaries");
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    Ok(dir)
}

/// A name or hash from the renderer that becomes one folder; anything else could leave
/// the dictionaries folder.
pub fn component(value: &str) -> Result<&str, String> {
    let ok =
        !value.is_empty() && value != "." && value != ".." && !value.contains(['/', '\\', '\0']);
    if ok {
        Ok(value)
    } else {
        Err(format!("Invalid dictionary folder name: {value:?}"))
    }
}

/// `path.join(base, key)` for a key the renderer sends: `None` when the key would leave `base`.
pub fn join_inside(base: &Path, key: &str) -> Option<PathBuf> {
    let relative = Path::new(key.trim_start_matches(['/', '\\']));
    relative
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        .then(|| base.join(relative))
}

pub fn md5_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Md5::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn string_arg(args: &[Value], index: usize) -> Result<&str, String> {
    args.get(index)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("argument {index} must be a string"))
}

/// The `name` of the dictionary object at `index`.
fn dict_name(args: &[Value], index: usize) -> Result<&str, String> {
    args.get(index)
        .and_then(|dict| dict.get("name"))
        .and_then(Value::as_str)
        .ok_or_else(|| "dict.name must be a string".to_string())
        .and_then(component)
}

fn is_installed(dir: &Path, name: &str) -> bool {
    fs::read_dir(dir)
        .map(|entries| entries.flatten().any(|entry| entry.file_name() == name))
        .unwrap_or(false)
}

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "dict-list" => list(backend),
        "dict-import" => import(backend, args).await,
        "dict-remove" => remove(backend, args).await,
        "dict-lookup" => lookup(backend, args).await,
        "dict-read-file" => read_file(backend, args),
        _ => return None,
    })
}

fn list(backend: &Backend) -> IpcResult {
    let dir = dictionaries_dir(backend)?;
    let installed: Vec<Value> = LEGACY_DICTS
        .iter()
        .filter(|dict| is_installed(&dir, dict.name))
        .map(|dict| {
            let mut value = serde_json::to_value(dict).unwrap_or(Value::Null);
            if let Some(object) = value.as_object_mut() {
                object.insert("state".into(), json!("installed"));
            }
            value
        })
        .collect();
    json(installed)
}

async fn import(backend: &Backend, args: &[Value]) -> IpcResult {
    let file = string_arg(args, 0)?.to_string();
    let hash = {
        let file = file.clone();
        tauri::async_runtime::spawn_blocking(move || md5_file(Path::new(&file)))
            .await
            .map_err(|error| error.to_string())??
    };
    let dict = LEGACY_DICTS
        .iter()
        .find(|dict| dict.hash == hash)
        .ok_or("SQLite file not match with any perset dictionary")?;
    let dir = dictionaries_dir(backend)?;
    if is_installed(&dir, dict.name) {
        return Err("Current dict is already installed".into());
    }
    // Electron starts the extraction and answers at once; progress comes as events.
    decompress::depress(
        backend,
        json!({
            "id": format!("dict-{}", dict.name),
            "type": "dict",
            "title": dict.title,
            "filePath": file,
            "destPath": dir.join(dict.name).display().to_string(),
        }),
    );
    Ok(Value::Null)
}

async fn remove(backend: &Backend, args: &[Value]) -> IpcResult {
    let target = dictionaries_dir(backend)?.join(dict_name(args, 0)?);
    tauri::async_runtime::spawn_blocking(move || remove_path(&target))
        .await
        .map_err(|error| error.to_string())??;
    Ok(Value::Null)
}

/// `fs.remove`: a missing path is not an error.
pub fn remove_path(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => return Ok(()),
    }
    .map_err(|error| error.to_string())
}

async fn lookup(backend: &Backend, args: &[Value]) -> IpcResult {
    let word = string_arg(args, 0)?.to_string();
    let name = dict_name(args, 1)?;
    let addition = args
        .get(1)
        .and_then(|dict| dict.get("addition"))
        .and_then(Value::as_str)
        .unwrap_or("undefined");
    let file = dictionaries_dir(backend)?
        .join(name)
        .join(format!("{name}.sqlite"));
    let definition = query_definition(&file, word).await?;
    json(if definition.is_empty() {
        None
    } else {
        Some(format!("{addition}{definition}"))
    })
}

/// `query`: the definition of a word, `""` when there is none.
pub async fn query_definition(file: &Path, word: String) -> Result<String, String> {
    if !file.is_file() {
        return Err(format!(
            "SQLITE_CANTOPEN: unable to open database file {}",
            file.display()
        ));
    }
    let database = turso::Builder::new_local(&file.display().to_string())
        .read_only(true)
        .build()
        .await
        .map_err(|error| format!("Failed to open dictionary: {error}"))?;
    let conn = database.connect().map_err(|error| error.to_string())?;
    let rows = rows::query_rows(
        &conn,
        "SELECT definition FROM definitions WHERE id=(SELECT definition_id FROM words WHERE word=?)",
        vec![turso::Value::Text(word)],
    )
    .await?;
    Ok(match rows.first().and_then(|row| row.first()) {
        Some((_, turso::Value::Text(text))) => text.clone(),
        _ => String::new(),
    })
}

fn read_file(backend: &Backend, args: &[Value]) -> IpcResult {
    let key = string_arg(args, 0)?;
    let base = dictionaries_dir(backend)?.join(dict_name(args, 1)?);
    let data = join_inside(&base, key).and_then(|path| match fs::read(&path) {
        Ok(bytes) => Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
        Err(error) => {
            eprintln!("[dict] Failed to read file {}: {error}", path.display());
            None
        }
    });
    json(data.unwrap_or_default())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::backend::Backend;
    use crate::ipc::dispatch_backend;
    use crate::settings::SettingsStore;

    pub fn backend(dir: &Path) -> Backend {
        Backend::new(
            SettingsStore::new(&dir.join("userData")),
            dir.join("Documents"),
            Box::new(|_, _| {}),
        )
    }

    async fn call(backend: &Backend, channel: &str, args: Vec<Value>) -> IpcResult {
        dispatch_backend(backend, channel, &args).await.unwrap()
    }

    #[tokio::test]
    async fn list_reports_only_installed_preset_dictionaries() {
        let dir = tempfile::tempdir().unwrap();
        let backend = backend(dir.path());
        assert_eq!(
            call(&backend, "dict-list", vec![]).await.unwrap(),
            json!([])
        );
        let dicts = dictionaries_dir(&backend).unwrap();
        fs::create_dir_all(dicts.join("ldoce5")).unwrap();
        fs::create_dir_all(dicts.join("not-a-preset")).unwrap();
        let listed = call(&backend, "dict-list", vec![]).await.unwrap();
        let listed = listed.as_array().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["name"], "ldoce5");
        assert_eq!(listed[0]["state"], "installed");
        assert_eq!(listed[0]["fileName"], "ldoce5.zip");
        assert_eq!(listed[0]["pronunciation"], true);
    }

    #[tokio::test]
    async fn import_rejects_a_file_that_is_not_a_preset() {
        let dir = tempfile::tempdir().unwrap();
        let backend = backend(dir.path());
        let file = dir.path().join("x.zip");
        fs::write(&file, b"not a preset").unwrap();
        let error = call(
            &backend,
            "dict-import",
            vec![json!(file.display().to_string())],
        )
        .await
        .unwrap_err();
        assert_eq!(error, "SQLite file not match with any perset dictionary");
    }

    #[tokio::test]
    async fn lookup_reads_the_unpacked_sqlite_and_prefixes_the_addition() {
        let dir = tempfile::tempdir().unwrap();
        let backend = backend(dir.path());
        let target = dictionaries_dir(&backend).unwrap().join("demo");
        fs::create_dir_all(&target).unwrap();
        fs::copy(
            "../rust/app-cases/mdict/fixtures/legacy.sqlite",
            target.join("demo.sqlite"),
        )
        .unwrap();
        fs::write(target.join("theme.css"), "p{}").unwrap();
        let dict = json!({"name": "demo", "addition": "<link>"});
        let found = call(&backend, "dict-lookup", vec![json!("hello"), dict.clone()])
            .await
            .unwrap();
        assert_eq!(found, json!("<link><b>hello</b> world"));
        let missing = call(&backend, "dict-lookup", vec![json!("nope"), dict.clone()])
            .await
            .unwrap();
        assert_eq!(missing, Value::Null);
        // The file is not converted to WAL by reading it.
        assert!(!target.join("demo.sqlite-wal").exists());
        let css = call(
            &backend,
            "dict-read-file",
            vec![json!("theme.css"), dict.clone()],
        )
        .await
        .unwrap();
        assert_eq!(css, json!("cHt9"));
        let gone = call(
            &backend,
            "dict-read-file",
            vec![json!("../x.css"), dict.clone()],
        )
        .await
        .unwrap();
        assert_eq!(gone, json!(""));
        call(&backend, "dict-remove", vec![dict.clone()])
            .await
            .unwrap();
        assert!(!target.exists());
        // Removing again is fine, a name that leaves the folder is refused.
        call(&backend, "dict-remove", vec![dict]).await.unwrap();
        assert!(
            call(&backend, "dict-remove", vec![json!({"name": "../x"})])
                .await
                .is_err()
        );
    }
}
