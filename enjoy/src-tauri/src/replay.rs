//! IPC replay (ADR-011): run the cases the Electron recorder ran
//! (`scripts/ipc-record.mjs`, `rust/app-cases/ipc/`) against the Rust handlers
//! on a fresh database, and compare with what Electron returned.
//!
//! Both sides are normalized the same way before comparing: the temp dir becomes
//! `$TMP`, each distinct UUID becomes `<uuid:N>` in order of first appearance,
//! timestamps become `<date>`, and `events` and `members` compare in any order
//! (`NOISE.md`). A case listed in `<namespace>.known-diffs.jsonl` must produce
//! exactly its `actual` value instead, an intended difference the user approved. That
//! value is the recorded line edited, so its UUIDs are numbered with the recording's.

#![expect(
    clippy::unwrap_used,
    reason = "a malformed case file should fail the test loudly"
)]

use crate::backend::Backend;
use crate::ipc::dispatch_backend;
use crate::settings::SettingsStore;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Namespaces whose Rust port is complete enough to replay. Add a namespace when its domain lands.
const REPLAYED: &[&str] = &[
    "userSettings",
    "documents",
    "conversations",
    "messages",
    "cacheObjects",
    "transcriptions",
    "segments",
    "notes",
    "chats",
    "chatAgents",
    "chatMembers",
    "chatMessages",
    "localStudy",
    "audios",
    "videos",
    "recordings",
    "pronunciationAssessments",
    "speeches",
    "learning",
    "learningGeneration",
];

fn cases_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/ipc")
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

struct Run {
    backend: Backend,
    events: Arc<Mutex<Vec<Value>>>,
    tmp: tempfile::TempDir,
    results: HashMap<String, Value>,
}

impl Run {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let library = tmp.path().join("library");
        let settings_dir = tmp.path().join("settings");
        std::fs::create_dir_all(library.join("local/backup")).unwrap();
        std::fs::create_dir_all(library.join("cache")).unwrap();
        let fixtures = tmp.path().join("fixtures");
        std::fs::create_dir_all(&fixtures).unwrap();
        for entry in std::fs::read_dir(cases_dir().join("fixtures"))
            .into_iter()
            .flatten()
            .flatten()
        {
            std::fs::copy(entry.path(), fixtures.join(entry.file_name())).unwrap();
        }
        let settings = SettingsStore::new(&settings_dir);
        settings
            .set("library", json!(library.display().to_string()))
            .unwrap();
        settings
            .set("user", json!({"id": "local", "name": "Local"}))
            .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let backend = Backend::new(
            settings,
            tmp.path().join("Documents"),
            Box::new(move |channel, args| {
                sink.lock()
                    .unwrap()
                    .push(json!({"channel": channel, "args": args}))
            }),
        );
        Self {
            backend,
            events,
            tmp,
            results: HashMap::new(),
        }
    }

    /// `$result:<case>:<dot.path>`, `$TMP` and `{"$base64": ...}`, as the recorder resolves them.
    fn resolve(&self, value: &Value) -> Value {
        match value {
            Value::String(text) if text.starts_with("$result:") => {
                let mut parts = text.splitn(3, ':').skip(1);
                let (case, path) = (
                    parts.next().unwrap_or_default(),
                    parts.next().unwrap_or_default(),
                );
                let mut node = self.results.get(case).cloned().unwrap_or(Value::Null);
                for part in path.split('.').filter(|part| !part.is_empty()) {
                    node = match node {
                        Value::Array(items) => part
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| items.get(i).cloned())
                            .unwrap_or(Value::Null),
                        Value::Object(map) => map.get(part).cloned().unwrap_or(Value::Null),
                        _ => Value::Null,
                    };
                }
                node
            }
            Value::String(text) => {
                Value::String(text.replace("$TMP", &self.tmp.path().display().to_string()))
            }
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.resolve(item)).collect())
            }
            Value::Object(map) if map.contains_key("$base64") => value.clone(),
            // A Uint8Array in Electron; the Tauri bridge sends every byte array as `$base64`.
            Value::Object(map) if map.contains_key("$uint8") => json!({"$base64": map["$uint8"]}),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), self.resolve(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

struct Normalizer {
    tmp: String,
    uuids: HashMap<String, usize>,
}

impl Normalizer {
    fn new(tmp: &str) -> Self {
        Self {
            tmp: tmp.to_string(),
            uuids: HashMap::new(),
        }
    }

    /// `conversations://<uuid>` and the like: each UUID inside a longer string, numbered like a whole one.
    fn embedded_uuids(&mut self, text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while !rest.is_empty() {
            match rest.get(..36).filter(|head| is_uuid(head)) {
                Some(head) => {
                    let next = self.uuids.len() + 1;
                    let n = *self.uuids.entry(head.to_string()).or_insert(next);
                    out.push_str(&format!("<uuid:{n}>"));
                    rest = &rest[36..];
                }
                None => {
                    let width = rest.chars().next().map_or(1, char::len_utf8);
                    out.push_str(&rest[..width]);
                    rest = &rest[width..];
                }
            }
        }
        out
    }

    fn normalize(&mut self, value: &Value, key: Option<&str>) -> Value {
        match value {
            Value::String(text) => {
                // The recorder's library folder is `$TMP/library`; Rust repairs it to `.../EnjoyLibrary` as Electron's settings do.
                let text = if self.tmp.is_empty() {
                    text.clone()
                } else {
                    text.replace(
                        &format!("{}/library/EnjoyLibrary", self.tmp),
                        "$TMP/library",
                    )
                    .replace(&self.tmp, "$TMP")
                };
                if !is_uuid(&text) && text.len() > 36 {
                    return Value::String(self.embedded_uuids(&text));
                }
                if is_uuid(&text) {
                    let next = self.uuids.len() + 1;
                    let n = *self.uuids.entry(text).or_insert(next);
                    Value::String(format!("<uuid:{n}>"))
                } else if is_timestamp(&text) {
                    Value::String("<date>".into())
                } else {
                    Value::String(text)
                }
            }
            Value::Array(items) => {
                // Sort by content before numbering uuids, so the numbers do not depend on the
                // order the items came back in. Each item is keyed on its own, with fresh numbers.
                let mut ordered: Vec<&Value> = items.iter().collect();
                if matches!(key, Some("events" | "members")) {
                    ordered.sort_by_cached_key(|item| {
                        Normalizer::new(&self.tmp).normalize(item, None).to_string()
                    });
                }
                Value::Array(
                    ordered
                        .into_iter()
                        .map(|item| self.normalize(item, None))
                        .collect(),
                )
            }
            // A lease deadline is wall-clock milliseconds.
            Value::Number(_) if key == Some("leaseExpiresAt") => Value::String("<ms>".into()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), self.normalize(v, Some(k))))
                    .collect::<Map<_, _>>(),
            ),
            other => other.clone(),
        }
    }
}

/// The recordings hold ffprobe 6.0's JSON; the bundled ffprobe is 9.1 (ADR-025). These are
/// every field that differs on the recorded media, removed from both sides so any other
/// difference still fails: 9.1 adds `format.nb_stream_groups`, `disposition.multilayer` and
/// `non_diegetic`, `mime_codec_string`, `seek_preroll`, and an audio `level` of -99; it drops
/// `closed_captions`, `film_grain`, `refs` and `tags.vendor_id`; AAC's `initial_padding` is
/// now 1024 where 6.0 printed 0.
pub(crate) fn without_ffprobe_drift(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(without_ffprobe_drift),
        Value::Object(map) => {
            if map.contains_key("codec_type") {
                for key in [
                    "closed_captions",
                    "film_grain",
                    "refs",
                    "mime_codec_string",
                    "seek_preroll",
                    "initial_padding",
                ] {
                    map.remove(key);
                }
                if map["codec_type"] == "audio" {
                    map.remove("level");
                }
                if let Some(Value::Object(tags)) = map.get_mut("tags") {
                    tags.remove("vendor_id");
                }
                if let Some(Value::Object(disposition)) = map.get_mut("disposition") {
                    disposition.remove("multilayer");
                    disposition.remove("non_diegetic");
                }
            }
            if map.contains_key("format_name") {
                map.remove("nb_stream_groups");
            }
            map.values_mut().for_each(without_ffprobe_drift);
        }
        _ => {}
    }
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// A timestamp, or the bare `YYYY-MM-DD` that `DATE(created_at)` groups by.
fn is_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() == 10 {
        return bytes[..4].iter().all(u8::is_ascii_digit)
            && bytes[4] == b'-'
            && bytes[5..7].iter().all(u8::is_ascii_digit)
            && bytes[7] == b'-'
            && bytes[8..].iter().all(u8::is_ascii_digit);
    }
    bytes.len() >= 19
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && (bytes[10] == b'T' || bytes[10] == b' ')
        && bytes[13] == b':'
}

/// The observable outcome of one case, in the recorder's shape.
fn outcome(result: &Result<Value, String>, events: Vec<Value>) -> Value {
    match result {
        Ok(value) => json!({"ok": true, "result": value, "events": events}),
        Err(error) => json!({"ok": false, "error": error, "events": events}),
    }
}

/// The recorder's `@sql` pseudo-channel for statements that return nothing: `args[0]` runs
/// with `args[1]`'s named replacements inlined, as Sequelize's `replacements` does.
async fn run_sql(run: &Run, sql: &str, replacements: Option<&Value>) {
    let connected = run.backend.connected().await.unwrap();
    let conn = connected.db.conn().unwrap();
    let sql = inline_replacements(sql, replacements.and_then(Value::as_object));
    crate::db::rows::execute(&conn, &sql, vec![]).await.unwrap();
}

/// `:name` outside string literals becomes the value quoted as a SQL string.
fn inline_replacements(sql: &str, replacements: Option<&Map<String, Value>>) -> String {
    let Some(replacements) = replacements else {
        return sql.to_string();
    };
    let (mut out, mut in_string) = (String::new(), false);
    let mut chars = sql.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        if c == '\'' {
            in_string = !in_string;
        }
        let name: String = sql[index + c.len_utf8()..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let value = (c == ':' && !in_string && !name.starts_with(|c: char| c.is_ascii_digit()))
            .then(|| replacements.get(&name))
            .flatten();
        match value {
            Some(value) => {
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string);
                out.push_str(&format!("'{}'", text.replace('\'', "''")));
                for _ in 0..name.chars().count() {
                    chars.next();
                }
            }
            None => out.push(c),
        }
    }
    out
}

/// The recorder waits after each case for fire-and-forget model hooks. The Rust one is the
/// video cover job, which sends its event when it finishes.
async fn settle() {
    while crate::commands::media_records::covers_in_flight() > 0 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The recorder sleeps through background learning work; here it is waited for.
async fn generation_settled(run: &Run) {
    let Ok(connected) = run.backend.connected().await else {
        return;
    };
    let start = std::time::Instant::now();
    while connected.learning.generation.busy() && start.elapsed().as_secs() < 60 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn replay(namespace: &str) -> Vec<String> {
    let dir = cases_dir();
    let cases = read_jsonl(&dir.join(format!("{namespace}.cases.jsonl")));
    let recorded = read_jsonl(&dir.join(format!("{namespace}.recorded.jsonl")));
    let known: HashMap<String, Value> =
        read_jsonl(&dir.join(format!("{namespace}.known-diffs.jsonl")))
            .into_iter()
            .map(|line| {
                (
                    line["name"].as_str().unwrap_or_default().to_string(),
                    line["actual"].clone(),
                )
            })
            .collect();
    assert_eq!(
        cases.len(),
        recorded.len(),
        "{namespace}: cases and recording differ in length; record again"
    );

    let mut run = Run::new();
    if namespace == "learningGeneration" {
        // Every learning agent is the fixture ACP agent; the recorder plays the same script in process.
        run.backend.acp = crate::acp::TextService::with(
            Arc::new(|input| Box::pin(crate::acp::client::run_session(input))),
            crate::commands::learning::generation_tests::fixture_agents(),
        );
    }
    let connect = dispatch_backend(&run.backend, "db-connect", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(connect["state"], "connected", "{namespace}: {connect}");
    run.events.lock().unwrap().clear();

    let tmp = run.tmp.path().display().to_string();
    let (mut expected_norm, mut actual_norm) = (Normalizer::new(""), Normalizer::new(&tmp));
    let mut failures = Vec::new();
    for (case, expected) in cases.iter().zip(&recorded) {
        let name = case["name"].as_str().unwrap_or_default().to_string();
        let channel = case["channel"].as_str().unwrap_or_default();
        let args = match run.resolve(&case["args"]) {
            Value::Array(args) => args,
            _ => Vec::new(),
        };
        let dispatched = match channel {
            "@wait" => {
                generation_settled(&run).await;
                Some(Ok(Value::Null))
            }
            "@sql" => {
                run_sql(&run, args[0].as_str().unwrap(), args.get(1)).await;
                Some(Ok(Value::Null))
            }
            _ => dispatch_backend(&run.backend, channel, &args).await,
        };
        settle().await;
        let (result, events) = match dispatched {
            Some(result) => (result, std::mem::take(&mut *run.events.lock().unwrap())),
            None => (Err(crate::ipc::not_ported(channel)), Vec::new()),
        };
        // The recorder waits between cases, so rows ordered by `updatedAt` never tie on one millisecond.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        if let Ok(value) = &result {
            run.results.insert(name.clone(), value.clone());
        }
        let mut actual = actual_norm.normalize(&outcome(&result, events), None);
        without_ffprobe_drift(&mut actual);
        let recorded_result = if expected["ok"] == true {
            Ok(expected["result"].clone())
        } else {
            Err(expected["error"].as_str().unwrap_or_default().to_string())
        };
        let recorded_events = expected["events"].as_array().cloned().unwrap_or_default();
        // The recording's ids are numbered even when an approved value replaces it, so
        // the cases after it keep their numbers.
        let recorded = expected_norm.normalize(&outcome(&recorded_result, recorded_events), None);
        let mut wanted = match known.get(&name) {
            Some(approved) => expected_norm.normalize(approved, None),
            None => recorded,
        };
        without_ffprobe_drift(&mut wanted);
        if actual != wanted {
            failures.push(format!(
                "{namespace}/{name} ({channel})\n  expected: {wanted}\n  actual:   {actual}"
            ));
        }
    }
    failures
}

#[tokio::test]
async fn replays_recorded_electron_results() {
    let mut failures = Vec::new();
    for namespace in REPLAYED {
        failures.extend(replay(namespace).await);
    }
    assert!(
        failures.is_empty(),
        "{} case(s) differ from Electron:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
