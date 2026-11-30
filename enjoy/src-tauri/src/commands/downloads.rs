//! `download` namespace (`src/main/downloader.ts`): HTTP downloads that report to the
//! renderer with `download-on-state` events of `{ name, state, received, total }`.
//!
//! Electron's `DownloadItem` states carry over: `progressing` (also while paused, as in
//! Electron), `completed`, `cancelled` and `interrupted`. A pause drops the connection and
//! a resume asks for `Range: bytes=<received>-`; a server that answers 200 instead restarts
//! the file. Tasks are named by their file name and stay in the dashboard until removed.
//! An interrupted download is final: its partial file is deleted, as Electron's `done`
//! handler does, so resume only continues a paused task.

use super::youtube;
use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use crate::media::paths::MediaPaths;
use crate::network_policy::{assert_allowed_network_url, is_retired_enjoy_hostname};
use reqwest::header::{CONTENT_DISPOSITION, ETAG, IF_RANGE, LAST_MODIFIED, RANGE};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde_json::{Value, json as value};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

const EMIT_EVERY: Duration = Duration::from_millis(100);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq)]
enum Control {
    Run,
    Pause,
    Cancel,
}

struct Task {
    id: u64,
    name: String,
    state: &'static str,
    received: u64,
    total: u64,
    control: watch::Sender<Control>,
}

impl Task {
    fn report(&self) -> Value {
        value!({ "name": self.name, "state": self.state, "received": self.received, "total": self.total })
    }
}

#[derive(Clone, Default)]
pub struct Downloads(Arc<Mutex<Vec<Task>>>);

impl Downloads {
    fn with<T>(&self, work: impl FnOnce(&mut Vec<Task>) -> T) -> T {
        work(&mut self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// `dashboard`
    fn dashboard(&self) -> Value {
        self.with(|tasks| Value::Array(tasks.iter().map(Task::report).collect()))
    }

    /// Send `control` to the live tasks of `name`.
    fn signal(&self, name: &str, control: Control) {
        self.with(|tasks| {
            for task in tasks
                .iter()
                .filter(|task| task.name == name && task.state == "progressing")
            {
                task.control.send_replace(control);
            }
        });
    }

    fn cancel_all(&self) {
        self.with(|tasks| {
            for task in tasks.iter().filter(|task| task.state == "progressing") {
                task.control.send_replace(Control::Cancel);
            }
        });
    }

    /// `remove`: cancel, then forget every task of that name.
    fn remove(&self, name: &str) {
        self.signal(name, Control::Cancel);
        self.with(|tasks| tasks.retain(|task| task.name != name));
    }

    /// Update the task and return its report.
    fn update(&self, id: u64, change: impl FnOnce(&mut Task)) -> Option<Value> {
        self.with(|tasks| {
            let task = tasks.iter_mut().find(|task| task.id == id)?;
            change(task);
            Some(task.report())
        })
    }
}

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let name = || args.first().and_then(Value::as_str).unwrap_or_default();
    let downloads = &backend.downloads;
    Some(match channel {
        "download-start" => {
            let url = args.first().and_then(Value::as_str).unwrap_or_default();
            let save_path = args.get(1).and_then(Value::as_str);
            download(backend, url, save_path)
                .await
                .and_then(|path| json(path.map(|path| path.display().to_string())))
        }
        "download-pause" => {
            downloads.signal(name(), Control::Pause);
            json(())
        }
        "download-resume" => {
            downloads.signal(name(), Control::Run);
            json(())
        }
        "download-cancel" => {
            downloads.signal(name(), Control::Cancel);
            json(())
        }
        "download-remove" => {
            downloads.remove(name());
            json(())
        }
        "download-cancel-all" => {
            downloads.cancel_all();
            json(())
        }
        "download-dashboard" => Ok(downloads.dashboard()),
        _ => return None,
    })
}

/// `audios-create` and `videos-create` with an `http` URI: YouTube links go to yt-dlp,
/// anything else to the downloader. A YouTube download also gives the video's title, the
/// name when the caller passes none (Electron named such a video after `video.mp4`).
pub async fn fetch_media(
    backend: &Backend,
    uri: &str,
) -> Result<(PathBuf, Option<String>), String> {
    if youtube::is_youtube_url(uri) {
        let (file, title) = youtube::auto_download(backend, uri).await?;
        return Ok((file, Some(title).filter(|title| !title.trim().is_empty())));
    }
    Ok((fetch_file(backend, uri).await?, None))
}

/// `downloader.download` for a caller that needs the file: `Failed to download file` when
/// the download did not complete.
pub async fn fetch_file(backend: &Backend, uri: &str) -> Result<PathBuf, String> {
    download(backend, uri, None)
        .await?
        .ok_or_else(|| "Failed to download file".to_string())
}

fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(concat!(
            "Mozilla/5.0 (compatible; Enjoy/",
            env!("CARGO_PKG_VERSION"),
            ")"
        ))
        // Each redirect hop passes the retired-host check, like the first URL.
        .redirect(Policy::custom(|attempt| {
            let retired = attempt
                .url()
                .host_str()
                .is_some_and(is_retired_enjoy_hostname);
            if retired {
                attempt.error("Blocked retired Enjoy host")
            } else if attempt.previous().len() >= 10 {
                attempt.error("Too many redirects")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|error| error.to_string())
}

/// `downloader.download`: resolves with the saved path, or `None` when the download was
/// cancelled or interrupted.
pub async fn download(
    backend: &Backend,
    url: &str,
    save_path: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    let url = assert_allowed_network_url(url, "electron-download", "download")?;
    let client = client()?;
    let first = client
        .get(url.clone())
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let name = file_name(
        first
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok()),
        first.url().path(),
    );
    let path = match save_path {
        Some(save) if Path::new(save).is_dir() => Path::new(save).join(&name),
        Some(save) => PathBuf::from(save),
        None => MediaPaths::from_backend(backend)?.cache()?.join(&name),
    };

    let (control, mut commands) = watch::channel(Control::Run);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let total = first.content_length().unwrap_or(0);
    let downloads = &backend.downloads;
    downloads.with(|tasks| {
        tasks.push(Task {
            id,
            name,
            state: "progressing",
            received: 0,
            total,
            control,
        });
    });
    let emit = |report: Option<Value>| {
        if let Some(report) = report {
            (backend.events)("download-on-state", vec![report]);
        }
    };
    let finish = |state: &'static str, delete: bool| {
        if delete {
            let _ = fs::remove_file(&path);
        }
        emit(downloads.update(id, |task| task.state = state));
    };

    if !first.status().is_success() {
        finish("interrupted", false);
        return Ok(None);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut file = File::create(&path).map_err(|error| error.to_string())?;
    let validator = first
        .headers()
        .get(ETAG)
        .or_else(|| first.headers().get(LAST_MODIFIED))
        .cloned();
    let (mut received, mut last_emit) = (0u64, Instant::now());
    let mut response = Some(first);
    let state = loop {
        let Some(live) = response.as_mut() else {
            // Paused: nothing is open. Wait for the next command.
            if commands.changed().await.is_err() {
                break "interrupted";
            }
            match *commands.borrow_and_update() {
                Control::Cancel => break "cancelled",
                Control::Pause => continue,
                Control::Run => {}
            }
            let mut request = client
                .get(url.clone())
                .header(RANGE, format!("bytes={received}-"));
            if let Some(validator) = &validator {
                request = request.header(IF_RANGE, validator);
            }
            match request.send().await {
                Ok(resumed) if resumed.status() == StatusCode::PARTIAL_CONTENT => {
                    file = match OpenOptions::new().append(true).open(&path) {
                        Ok(file) => file,
                        Err(_) => break "interrupted",
                    };
                    response = Some(resumed);
                }
                Ok(resumed) if resumed.status() == StatusCode::OK => {
                    // No range support: start the file again.
                    file = match File::create(&path) {
                        Ok(file) => file,
                        Err(_) => break "interrupted",
                    };
                    received = 0;
                    response = Some(resumed);
                }
                _ => break "interrupted",
            }
            continue;
        };
        tokio::select! {
            chunk = live.chunk() => match chunk {
                Ok(Some(bytes)) => {
                    if file.write_all(&bytes).is_err() {
                        break "interrupted";
                    }
                    received += bytes.len() as u64;
                    if last_emit.elapsed() >= EMIT_EVERY {
                        last_emit = Instant::now();
                        emit(downloads.update(id, |task| task.received = received));
                    }
                }
                Ok(None) => break "completed",
                Err(_) => break "interrupted",
            },
            changed = commands.changed() => {
                if changed.is_err() {
                    break "interrupted";
                }
                match *commands.borrow_and_update() {
                    Control::Cancel => break "cancelled",
                    Control::Pause => {
                        response = None;
                        emit(downloads.update(id, |task| task.received = received));
                    }
                    Control::Run => {}
                }
            }
        }
    };
    drop(file);
    downloads.update(id, |task| {
        task.received = received;
        if task.total == 0 {
            task.total = received;
        }
    });
    finish(state, state != "completed");
    Ok((state == "completed").then_some(path))
}

/// The name Chromium gives a download: `Content-Disposition`, else the last path segment.
fn file_name(disposition: Option<&str>, path: &str) -> String {
    let from_header = disposition.and_then(|header| {
        let parameter = |key: &str| {
            header.split(';').skip(1).find_map(|part| {
                let (name, value) = part.split_once('=')?;
                name.trim().eq_ignore_ascii_case(key).then(|| value.trim())
            })
        };
        parameter("filename*")
            .and_then(|value| {
                let (_, rest) = value.split_once('\'')?;
                Some(percent_decode(rest.split_once('\'')?.1))
            })
            .or_else(|| parameter("filename").map(|value| value.trim_matches('"').to_string()))
    });
    let name =
        from_header.unwrap_or_else(|| percent_decode(path.rsplit('/').next().unwrap_or_default()));
    // Never let a header or URL pick a directory.
    Path::new(&name)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "download".into())
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = bytes
            .get(index + 1..index + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match (bytes[index], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                index += 3;
            }
            (byte, _) => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use crate::settings::SettingsStore;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const BODY_LEN: usize = 300_000;

    fn body() -> Vec<u8> {
        (0..BODY_LEN).map(|i| (i % 251) as u8).collect()
    }

    /// A loopback file server: `GET /file.bin` honours `Range`, `/missing` is a 404 and
    /// `/slow` trickles so a test can pause it. Every request line and Range header is logged.
    async fn serve(data: Vec<u8>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        let data = Arc::new(data);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let (log, data) = (seen.clone(), data.clone());
                tokio::spawn(async move {
                    let mut request = vec![0u8; 4096];
                    let read = socket.read(&mut request).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..read]).to_string();
                    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let range = request.lines().find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("range: bytes=")
                            .and_then(|r| r.trim_end_matches('-').parse::<usize>().ok())
                    });
                    log.lock().unwrap().push(format!("{path} {range:?}"));
                    if path == "/missing" {
                        let _ = socket
                            .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    let start = range.unwrap_or(0);
                    let named = path.ends_with(".bin") || path == "/slow";
                    let disposition = if named {
                        "content-disposition: attachment; filename=\"served name.bin\"\r\n"
                    } else {
                        ""
                    };
                    let status = if range.is_some() {
                        "206 Partial Content"
                    } else {
                        "200 OK"
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\ncontent-length: {}\r\n{disposition}etag: \"v1\"\r\nconnection: close\r\n\r\n",
                        data.len() - start
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    for chunk in data[start..].chunks(10_000) {
                        if socket.write_all(chunk).await.is_err() {
                            return;
                        }
                        if path == "/slow" {
                            tokio::time::sleep(Duration::from_millis(30)).await;
                        }
                    }
                });
            }
        });
        (base, log)
    }

    fn backend(dir: &Path) -> (Arc<Backend>, Arc<Mutex<Vec<Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let backend = Backend::new(
            SettingsStore::new(&dir.join("userData")),
            dir.join("Documents"),
            Box::new(move |channel, mut args| {
                if channel == "download-on-state" {
                    sink.lock().unwrap().push(args.remove(0));
                }
            }),
        );
        (Arc::new(backend), events)
    }

    #[tokio::test]
    async fn downloads_to_the_cache_with_a_header_name_and_reports_states() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, events) = backend(dir.path());
        let (base, _) = serve(body()).await;
        let path = download(&backend, &format!("{base}/file.bin"), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            path,
            dir.path()
                .join("Documents/EnjoyLibrary/cache/served name.bin")
        );
        assert_eq!(fs::read(&path).unwrap(), body());
        let last = events.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            last,
            value!({"name": "served name.bin", "state": "completed", "received": BODY_LEN, "total": BODY_LEN})
        );
        assert_eq!(backend.downloads.dashboard(), value!([last]));
        // remove forgets the task
        backend.downloads.remove("served name.bin");
        assert_eq!(backend.downloads.dashboard(), value!([]));
    }

    #[tokio::test]
    async fn save_path_is_a_file_or_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, _) = backend(dir.path());
        let (base, _) = serve(body()).await;
        let url = format!("{base}/file.bin");
        let target = dir.path().join("out.bin");
        let saved = download(&backend, &url, target.to_str()).await.unwrap();
        assert_eq!(saved, Some(target.clone()));
        let saved = download(&backend, &url, dir.path().to_str()).await.unwrap();
        assert_eq!(saved, Some(dir.path().join("served name.bin")));
    }

    #[tokio::test]
    async fn an_http_error_is_interrupted_and_retired_hosts_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, events) = backend(dir.path());
        let (base, _) = serve(body()).await;
        let saved = download(&backend, &format!("{base}/missing"), None)
            .await
            .unwrap();
        assert_eq!(saved, None);
        assert_eq!(events.lock().unwrap()[0]["state"], "interrupted");
        assert_eq!(events.lock().unwrap()[0]["name"], "missing");
        assert_eq!(
            download(&backend, "https://enjoy.bot/file", None)
                .await
                .unwrap_err(),
            "Blocked retired Enjoy host enjoy.bot."
        );
    }

    #[tokio::test]
    async fn pause_resumes_with_a_range_request_and_cancel_deletes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let (backend, events) = backend(dir.path());
        let (base, log) = serve(body()).await;
        let url = format!("{base}/slow");

        let running = {
            let (backend, url) = (backend.clone(), url.clone());
            tokio::spawn(async move { download(&backend, &url, None).await })
        };
        while events.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        backend.downloads.signal("served name.bin", Control::Pause);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let paused = backend.downloads.dashboard()[0]["received"]
            .as_u64()
            .unwrap();
        assert!(
            paused > 0 && (paused as usize) < BODY_LEN,
            "paused at {paused}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(backend.downloads.dashboard()[0]["received"], paused);
        backend.downloads.signal("served name.bin", Control::Run);

        let path = running.await.unwrap().unwrap().unwrap();
        assert_eq!(fs::read(&path).unwrap(), body());
        let log = log.lock().unwrap().clone();
        assert_eq!(log[0], "/slow None");
        assert_eq!(log[1], format!("/slow Some({paused})"));

        // cancel a second run
        let cancelled = dir.path().join("cancelled.bin");
        let running = {
            let (backend, url, target) = (backend.clone(), url.clone(), cancelled.clone());
            tokio::spawn(async move { download(&backend, &url, target.to_str()).await })
        };
        while backend.downloads.dashboard().as_array().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        backend.downloads.cancel_all();
        assert_eq!(running.await.unwrap().unwrap(), None);
        assert!(!cancelled.exists());
        assert_eq!(events.lock().unwrap().last().unwrap()["state"], "cancelled");
    }

    /// `audios-create`, `videos-create` and `documents-create` with an http URI download
    /// into the cache, then import the file and keep the URL as its source.
    #[tokio::test]
    async fn create_handlers_download_http_uris() {
        use crate::ipc::dispatch_backend;
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/ipc/fixtures");
        let dir = tempfile::tempdir().unwrap();
        let (backend, _) = backend(dir.path());
        backend
            .settings
            .set(
                "library",
                value!(dir.path().join("library").display().to_string()),
            )
            .unwrap();
        backend
            .settings
            .set("user", value!({"id": "local", "name": "Local"}))
            .unwrap();
        fs::create_dir_all(dir.path().join("library/local/backup")).unwrap();
        let connect = dispatch_backend(&backend, "db-connect", &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(connect["state"], "connected", "{connect}");

        let (wav, _) = serve(fs::read(fixtures.join("one-second.wav")).unwrap()).await;
        let audio = dispatch_backend(
            &backend,
            "audios-create",
            &[
                value!(format!("{wav}/tone.wav")),
                value!({"name": "Tone", "compressing": false}),
            ],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(audio["name"], "Tone");
        assert_eq!(audio["source"], format!("{wav}/tone.wav"));
        assert!(
            dir.path()
                .join("library/EnjoyLibrary/cache/tone.wav")
                .is_file()
        );

        let (mp4, _) = serve(fs::read(fixtures.join("tiny.mp4")).unwrap()).await;
        let video = dispatch_backend(
            &backend,
            "videos-create",
            &[
                value!(format!("{mp4}/tiny.mp4")),
                value!({"compressing": false}),
            ],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(video["source"], format!("{mp4}/tiny.mp4"));

        let (txt, _) = serve(fs::read(fixtures.join("sample.txt")).unwrap()).await;
        let document = dispatch_backend(
            &backend,
            "documents-create",
            &[value!({"uri": format!("{txt}/sample.txt"), "title": "Sample"})],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(document["title"], "Sample");

        // A 404 is the handlers' failure, not a hang.
        let missing = format!("{txt}/missing");
        let failed = dispatch_backend(&backend, "documents-create", &[value!({"uri": missing})])
            .await
            .unwrap();
        assert_eq!(failed.unwrap_err(), "Failed to download file");
        let failed = dispatch_backend(
            &backend,
            "videos-create",
            &[value!(format!("{txt}/missing"))],
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(failed.contains(&format!("{txt}/missing")), "{failed}");
    }

    #[test]
    fn names_come_from_the_header_then_the_url_and_never_pick_a_directory() {
        let name = |header, path| file_name(header, path);
        assert_eq!(
            name(Some("attachment; filename=\"a b.mp3\""), "/x"),
            "a b.mp3"
        );
        assert_eq!(
            name(Some("attachment; filename*=UTF-8''%E2%9C%93.txt"), "/x"),
            "\u{2713}.txt"
        );
        assert_eq!(
            name(Some("attachment; filename=\"../../etc/passwd\""), "/x"),
            "passwd"
        );
        assert_eq!(name(None, "/media/Some%20Talk.mp4"), "Some Talk.mp4");
        assert_eq!(name(None, "/"), "download");
    }
}
