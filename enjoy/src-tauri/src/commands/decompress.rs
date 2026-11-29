//! `decompress` namespace (`src/main/decompresser.ts`): unzip a file into `<dest>.depressing`
//! and rename it to `<dest>`, reporting progress to the renderer once a second with
//! `decompress-tasks-update` and finishing with `decompress-task-done`.

use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use serde_json::Value;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TICK: Duration = Duration::from_secs(1);

type Events = crate::backend::SharedEventSink;

/// The tasks in flight. Each is the `DecompressTask` object the renderer sent: id, type,
/// title, filePath, destPath, plus `progress` once the first update ran.
#[derive(Clone, Default)]
pub struct Tasks(Arc<Mutex<Vec<Value>>>);

impl Tasks {
    fn with<T>(&self, work: impl FnOnce(&mut Vec<Value>) -> T) -> T {
        work(
            &mut self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    pub fn snapshot(&self) -> Value {
        self.with(|tasks| Value::Array(tasks.clone()))
    }

    fn has(&self, id: &Value) -> bool {
        self.with(|tasks| tasks.iter().any(|task| task["id"] == *id))
    }
}

fn notify(events: &Events, tasks: &Tasks) {
    events("decompress-tasks-update", vec![tasks.snapshot()]);
}

pub async fn handle(backend: &Backend, channel: &str, _args: &[Value]) -> Option<IpcResult> {
    match channel {
        "decompress-tasks" => Some(json(backend.decompress.snapshot())),
        _ => None,
    }
}

/// `Decompresser.depress`: start the extraction and return at once. A task whose id is
/// already running is ignored. A failed extraction drops its task (Electron leaves it in
/// the list for good) so the same dictionary can be imported again.
pub fn depress(backend: &Backend, task: Value) {
    let tasks = backend.decompress.clone();
    let events = backend.events.clone();
    let id = task["id"].clone();
    if tasks.has(&id) {
        return;
    }
    tasks.with(|list| list.push(task.clone()));
    notify(&events, &tasks);
    tauri::async_runtime::spawn(async move {
        if let Err(error) = run(&tasks, &events, &task).await {
            eprintln!("[decompress] {id} failed: {error}");
            tasks.with(|list| list.retain(|other| other["id"] != id));
            notify(&events, &tasks);
        }
    });
}

async fn run(tasks: &Tasks, events: &Events, task: &Value) -> Result<(), String> {
    let text = |key: &str| {
        task[key]
            .as_str()
            .map(PathBuf::from)
            .ok_or(format!("task.{key} must be a string"))
    };
    let (file_path, dest) = (text("filePath")?, text("destPath")?);
    let temp = PathBuf::from(format!("{}.depressing", dest.display()));
    let id = task["id"].clone();

    let open_temp = temp.clone();
    let mut archive = blocking(move || {
        if open_temp.exists() {
            crate::commands::dict::remove_path(&open_temp)?;
        }
        let file = File::open(&file_path).map_err(|error| error.to_string())?;
        zip::ZipArchive::new(file).map_err(|error| error.to_string())
    })
    .await??;
    let total = archive.len();

    report(tasks, events, &id, &temp, total).await;
    let ticker = {
        let (tasks, events, temp, id) = (tasks.clone(), events.clone(), temp.clone(), id.clone());
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(TICK).await;
                if !tasks.has(&id) {
                    break;
                }
                report(&tasks, &events, &id, &temp, total).await;
            }
        })
    };

    let (extract_to, move_to) = (temp.clone(), dest.clone());
    let result = blocking(move || {
        archive
            .extract(&extract_to)
            .map_err(|error| error.to_string())?;
        fs::rename(&extract_to, &move_to).map_err(|error| error.to_string())
    })
    .await
    .and_then(|result| result);

    ticker.abort();
    result?;
    events("decompress-task-done", vec![task.clone()]);
    tasks.with(|list| list.retain(|other| other["id"] != id));
    notify(events, tasks);
    Ok(())
}

/// `onProgress`: entries extracted so far (files and folders) over the archive's entries.
async fn report(tasks: &Tasks, events: &Events, id: &Value, temp: &Path, total: usize) {
    let temp = temp.to_path_buf();
    let counted = blocking(move || temp.exists().then(|| count_entries(&temp))).await;
    let progress = match counted {
        Ok(Some(done)) if total > 0 => format!("{}", (done as f64 / total as f64 * 100.0).round()),
        Ok(Some(_)) => "NaN".to_string(),
        _ => "0".to_string(),
    };
    let updated = tasks.with(|list| {
        list.iter_mut().find(|task| task["id"] == *id).map(|task| {
            task["progress"] = Value::String(progress);
        })
    });
    if updated.is_some() {
        notify(events, tasks);
    }
}

/// `readdirSync(dir, { recursive: true }).length`.
fn count_entries(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .map(|entry| {
                1 + if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    count_entries(&entry.path())
                } else {
                    0
                }
            })
            .sum()
    })
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::settings::SettingsStore;
    use serde_json::json;
    use std::io::Write;

    fn zip_with(path: &Path, names: &[(&str, &str)]) {
        let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in names {
            if name.ends_with('/') {
                writer.add_directory(*name, options).unwrap();
            } else {
                writer.start_file(*name, options).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    type Recorded = Arc<Mutex<Vec<(String, Vec<Value>)>>>;

    fn backend(dir: &Path) -> (Backend, Recorded) {
        let recorded: Recorded = Arc::default();
        let sink = recorded.clone();
        let backend = Backend::new(
            SettingsStore::new(&dir.join("userData")),
            dir.join("Documents"),
            Box::new(move |channel, args| sink.lock().unwrap().push((channel.to_string(), args))),
        );
        (backend, recorded)
    }

    async fn until_done(recorded: &Recorded) {
        for _ in 0..200 {
            let done = recorded
                .lock()
                .unwrap()
                .iter()
                .any(|(channel, _)| channel == "decompress-task-done");
            if done {
                // The final `[]` update follows the done event.
                tokio::time::sleep(Duration::from_millis(50)).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("extraction never finished");
    }

    #[tokio::test]
    async fn extracts_then_reports_in_electrons_order() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("demo.zip");
        zip_with(
            &zip,
            &[
                ("demo/", ""),
                ("demo/demo.sqlite", "data"),
                ("theme.css", "p{}"),
            ],
        );
        let dest = dir.path().join("dictionaries/demo");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let (backend, recorded) = backend(dir.path());
        let task = json!({"id": "dict-demo", "type": "dict", "title": "Demo",
            "filePath": zip.display().to_string(), "destPath": dest.display().to_string()});
        depress(&backend, task.clone());
        // The same id while it runs is ignored.
        depress(&backend, task.clone());
        until_done(&recorded).await;

        assert_eq!(
            fs::read_to_string(dest.join("demo/demo.sqlite")).unwrap(),
            "data"
        );
        assert_eq!(fs::read_to_string(dest.join("theme.css")).unwrap(), "p{}");
        assert!(!dir.path().join("dictionaries/demo.depressing").exists());

        let events = recorded.lock().unwrap().clone();
        let names: Vec<&str> = events.iter().map(|(channel, _)| channel.as_str()).collect();
        assert_eq!(names.first(), Some(&"decompress-tasks-update"));
        assert_eq!(events[0].1, vec![json!([task.clone()])]);
        let done_at = names
            .iter()
            .position(|name| *name == "decompress-task-done")
            .unwrap();
        assert_eq!(events[done_at].1, vec![task.clone()]);
        assert_eq!(events.last().unwrap().1, vec![json!([])]);
        // Between the add and the done there is an update carrying the starting progress.
        let with_progress = events[..done_at]
            .iter()
            .any(|(_, args)| args[0][0]["progress"].is_string());
        assert!(with_progress);
        assert_eq!(backend.decompress.snapshot(), json!([]));
    }

    #[tokio::test]
    async fn a_failed_extraction_leaves_no_task_behind() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.zip");
        fs::write(&bad, b"not a zip").unwrap();
        let (backend, recorded) = backend(dir.path());
        depress(
            &backend,
            json!({"id": "x", "type": "dict", "title": "X", "filePath": bad.display().to_string(),
                "destPath": dir.path().join("out").display().to_string()}),
        );
        for _ in 0..200 {
            if backend.decompress.snapshot() == json!([]) && recorded.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(backend.decompress.snapshot(), json!([]));
        assert!(!dir.path().join("out").exists());
    }
}
