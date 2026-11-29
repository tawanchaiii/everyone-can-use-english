//! `mdict` namespace (`MDictHandler` in `src/main/mdict.ts`): MDX/MDD dictionaries the user
//! imports. Lookups read the files the renderer stored in the `MDict` object, as Electron does.

use super::dict::{component, dictionaries_dir, join_inside, md5_file, remove_path};
use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use crate::mdict::Mdict;
use base64::Engine;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const ADDITION: &str =
    r#"<link href="/assets/styles/mdict-theme.css" rel="stylesheet" type="text/css" />"#;
/// Electron's recursion on `@@@LINK=` ends with a stack overflow; this is the same, sooner.
const MAX_LINK_DEPTH: usize = 1000;
const MAX_READERS: usize = 4;

type ReaderKey = (PathBuf, Option<SystemTime>, u64);

/// Parsed MDX/MDD files. js-mdict parses the whole index on every call; this keeps the last
/// few, keyed by file so a replaced file is parsed again.
#[derive(Clone, Default)]
pub struct Readers(Arc<Mutex<HashMap<ReaderKey, Arc<Mdict>>>>);

impl Readers {
    fn open(&self, path: &Path) -> Result<Arc<Mdict>, String> {
        let meta = fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let key = (path.to_path_buf(), meta.modified().ok(), meta.len());
        let cached = self.lock().get(&key).cloned();
        if let Some(reader) = cached {
            return Ok(reader);
        }
        let reader = Arc::new(Mdict::open(path)?);
        let mut readers = self.lock();
        if readers.len() >= MAX_READERS {
            readers.clear();
        }
        readers.insert(key, reader.clone());
        Ok(reader)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ReaderKey, Arc<Mdict>>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn string_arg(args: &[Value], index: usize) -> Result<&str, String> {
    args.get(index)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("argument {index} must be a string"))
}

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "mdict-import" => import(backend, args).await,
        "mdict-remove" => remove(backend, args).await,
        "mdict-lookup" => lookup(backend, args).await,
        "mdict-read-file" => read_file(backend, args).await,
        _ => return None,
    })
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())
}

async fn import(backend: &Backend, args: &[Value]) -> IpcResult {
    let paths: Vec<String> = args
        .first()
        .and_then(Value::as_array)
        .ok_or("pathes must be an array")?
        .iter()
        .map(|path| {
            path.as_str()
                .map(str::to_owned)
                .ok_or("path must be a string")
        })
        .collect::<Result<_, _>>()?;
    eprintln!("[mdict] Importing mdict: {paths:?}");
    let mdxs: Vec<&String> = paths.iter().filter(|path| path.ends_with(".mdx")).collect();
    let mdds: Vec<&String> = paths.iter().filter(|path| path.ends_with(".mdd")).collect();
    if mdxs.len() > 1 {
        return Err("Multi mdx file found, only one is allowed".into());
    }
    let Some(mdx) = mdxs.first().map(|path| path.to_string()) else {
        return Err("No mdx file found".into());
    };
    let dictionaries = dictionaries_dir(backend)?;
    let copies = paths.clone();
    let mdx_file = mdx.clone();
    let hash = blocking(move || -> Result<String, String> {
        let hash = md5_file(Path::new(&mdx_file))?;
        let target = dictionaries.join(&hash);
        fs::create_dir_all(&target).map_err(|error| error.to_string())?;
        for path in copies {
            let name = Path::new(&path)
                .file_name()
                .ok_or("path has no file name")?;
            fs::copy(&path, target.join(name)).map_err(|error| error.to_string())?;
        }
        Ok(hash)
    })
    .await??;
    let title = Path::new(&mdx)
        .file_name()
        .and_then(|name| name.to_str())
        .map_or(String::new(), |name| {
            name.strip_suffix(".mdx").unwrap_or(name).to_string()
        });
    json(json!({ "title": title, "mdx": mdx, "mdds": mdds, "hash": hash }))
}

async fn remove(backend: &Backend, args: &[Value]) -> IpcResult {
    let hash = args
        .first()
        .and_then(|mdict| mdict.get("hash"))
        .and_then(Value::as_str)
        .ok_or("mdict.hash must be a string")?;
    let target = dictionaries_dir(backend)?.join(component(hash)?);
    blocking(move || remove_path(&target)).await??;
    Ok(Value::Null)
}

async fn lookup(backend: &Backend, args: &[Value]) -> IpcResult {
    let word = string_arg(args, 0)?.to_string();
    let mdx = args
        .get(1)
        .and_then(|mdict| mdict.get("mdx"))
        .and_then(Value::as_str)
        .ok_or("mdict.mdx must be a string")?
        .to_string();
    let readers = backend.mdict_readers.clone();
    let result = blocking(move || lookup_word(&readers, Path::new(&mdx), &word, 0)).await??;
    json(result)
}

/// `lookup`: follow `@@@LINK=` entries, then prefix the stylesheet link; an empty or missing
/// definition is `null`.
fn lookup_word(
    readers: &Readers,
    mdx: &Path,
    word: &str,
    depth: usize,
) -> Result<Option<String>, String> {
    // Electron builds a new reader per call; an unreadable file fails the same way here.
    let definition = readers.open(mdx)?.lookup(word)?.definition;
    if let Some(target) = definition
        .as_deref()
        .and_then(|text| text.strip_prefix("@@@LINK="))
    {
        if depth >= MAX_LINK_DEPTH {
            return Err("Maximum call stack size exceeded".into());
        }
        return lookup_word(readers, mdx, target, depth + 1);
    }
    Ok(definition
        .filter(|text| !text.is_empty())
        .map(|text| format!("{ADDITION}{text}")))
}

async fn read_file(backend: &Backend, args: &[Value]) -> IpcResult {
    let key = string_arg(args, 0)?.to_string();
    let mdict = args.get(1).cloned().unwrap_or(Value::Null);
    let dictionaries = dictionaries_dir(backend)?;
    let readers = backend.mdict_readers.clone();
    blocking(move || resource(&readers, &dictionaries, &key, &mdict)).await?
}

/// `getResource`: a css or js file beside the imported files, else the first MDD's entry.
/// Not found is `null`, a failure to read the MDD is `""`, no MDD at all is `null` too (where
/// Electron resolves `undefined`).
fn resource(readers: &Readers, dictionaries: &Path, key: &str, mdict: &Value) -> IpcResult {
    if key.ends_with(".css") || key.ends_with(".js") {
        let hash = mdict
            .get("hash")
            .and_then(Value::as_str)
            .ok_or("The \"path\" argument must be of type string")?;
        let folder = dictionaries.join(component(hash)?);
        if let Some(file) = join_inside(&folder, key).filter(|file| file.exists()) {
            let bytes = fs::read(file).map_err(|error| error.to_string())?;
            return json(base64::engine::general_purpose::STANDARD.encode(bytes));
        }
    }
    let found = (|| -> Result<Option<Option<String>>, String> {
        let mdds = mdict
            .get("mdds")
            .and_then(Value::as_array)
            .ok_or("mdds is not iterable")?;
        let Some(first) = mdds.first() else {
            return Ok(None);
        };
        let path = first.as_str().ok_or("mdd path must be a string")?;
        let resource_key = mdd_key(key);
        Ok(Some(
            readers
                .open(Path::new(path))?
                .locate(&resource_key)?
                .definition,
        ))
    })();
    match found {
        Ok(Some(definition)) => json(definition),
        Ok(None) => Ok(Value::Null),
        Err(error) => {
            eprintln!("[mdict] Failed to read resource {key}: {error}");
            json("")
        }
    }
}

/// `"\\" + key.replace(/(^[/\\])|([/]$)/, "").replace(/\//g, "\\")`: the first match only,
/// so a key with a leading separator keeps a trailing one.
fn mdd_key(key: &str) -> String {
    let trimmed = match key.chars().next() {
        Some('/' | '\\') => &key[1..],
        _ => key.strip_suffix('/').unwrap_or(key),
    };
    format!("\\{}", trimmed.replace('/', "\\"))
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::ipc::dispatch_backend;
    use crate::settings::SettingsStore;

    const CASES: &str = "../rust/app-cases/mdict";

    fn fixture(name: &str) -> String {
        fs::canonicalize(format!("{CASES}/fixtures/{name}"))
            .unwrap()
            .display()
            .to_string()
    }

    async fn call(backend: &Backend, channel: &str, args: Vec<Value>) -> IpcResult {
        dispatch_backend(backend, channel, &args).await.unwrap()
    }

    /// Imports the recorded fixtures into a temporary library and replays the handler cases
    /// `scripts/mdict-record.mjs` recorded from `src/main/mdict.ts`'s logic over js-mdict.
    #[tokio::test]
    async fn handler_equals_the_recorded_electron_logic() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Backend::new(
            SettingsStore::new(&dir.path().join("userData")),
            dir.path().join("Documents"),
            Box::new(|_, _| {}),
        );
        let cases: Value =
            serde_json::from_str(&fs::read_to_string(format!("{CASES}/cases.json")).unwrap())
                .unwrap();
        let handler = &cases["handler"];
        let mdx = fixture(handler["mdxFile"].as_str().unwrap());
        let mdd = fixture(handler["mddFile"].as_str().unwrap());
        let imported = call(
            &backend,
            "mdict-import",
            vec![json!([mdx, mdd, fixture("theme.css"), fixture("extra.js")])],
        )
        .await
        .unwrap();
        assert_eq!(imported["title"], "basic");
        assert_eq!(imported["mdx"], json!(mdx));
        assert_eq!(imported["mdds"], json!([mdd]));
        let hash = imported["hash"].as_str().unwrap();
        assert_eq!(hash.len(), 32);
        let folder = dictionaries_dir(&backend).unwrap().join(hash);
        for name in ["basic.mdx", "resources.mdd", "theme.css", "extra.js"] {
            assert!(folder.join(name).is_file(), "{name} copied");
        }

        assert_eq!(cases["addition"], ADDITION);
        for case in handler["lookups"].as_array().unwrap() {
            let word = case["word"].as_str().unwrap();
            let got = call(
                &backend,
                "mdict-lookup",
                vec![json!(word), imported.clone()],
            )
            .await;
            compare(case, got, &format!("lookup {word:?}"));
        }
        for case in handler["resources"].as_array().unwrap() {
            let key = case["key"].as_str().unwrap();
            let mut dict = imported.clone();
            if case.get("mdds").is_some() {
                dict["mdds"] = json!([]);
            }
            let got = call(&backend, "mdict-read-file", vec![json!(key), dict]).await;
            compare(case, got, &format!("read-file {key:?}"));
        }

        call(&backend, "mdict-remove", vec![imported.clone()])
            .await
            .unwrap();
        assert!(!folder.exists());
        let broken = json!({"hash": "../escape"});
        assert!(call(&backend, "mdict-remove", vec![broken]).await.is_err());
    }

    fn compare(case: &Value, got: IpcResult, what: &str) {
        match (case.get("ok"), got) {
            (Some(expected), Ok(value)) => assert_eq!(*expected, value, "{what}"),
            (None, Err(_)) => {}
            (expected, got) => panic!(
                "{what}: electron {expected:?} / {:?}, rust {got:?}",
                case.get("error")
            ),
        }
    }

    #[tokio::test]
    async fn import_validates_its_files_like_electron() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Backend::new(
            SettingsStore::new(&dir.path().join("userData")),
            dir.path().join("Documents"),
            Box::new(|_, _| {}),
        );
        let basic = fixture("basic.mdx");
        let error = call(&backend, "mdict-import", vec![json!([basic, basic])])
            .await
            .unwrap_err();
        assert_eq!(error, "Multi mdx file found, only one is allowed");
        let error = call(
            &backend,
            "mdict-import",
            vec![json!([fixture("resources.mdd")])],
        )
        .await
        .unwrap_err();
        assert_eq!(error, "No mdx file found");
    }

    #[test]
    fn resource_keys_map_to_mdd_keys() {
        assert_eq!(mdd_key("img/logo.png"), "\\img\\logo.png");
        assert_eq!(mdd_key("/style.css"), "\\style.css");
        assert_eq!(mdd_key("style.css/"), "\\style.css");
        assert_eq!(mdd_key("/dir/"), "\\dir\\");
    }
}
