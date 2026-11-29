//! `LearningAssetStore` (`src/main/learning/asset-store.ts`, the audio half; image import
//! arrives with the image generation of W6.2) and `LearningAssetProtocol`
//! (`asset-protocol.ts`): immutable `<uuid>.<ext>` files under `learning-assets`, served
//! only to the connection that owns them at `enjoy://library/learning-assets/<connectionId>/`.

use super::storage::{self, GENERATED_ASSET, str_of};
use crate::backend::Connected;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tauri::http::{Response, StatusCode};

pub const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_AUDIO_DURATION_MS: i64 = 2 * 60 * 60 * 1000;
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const EXTENSIONS: [&str; 8] = ["png", "jpg", "jpeg", "webp", "wav", "mp3", "ogg", "webm"];
const URL_PREFIX: &str = "enjoy://library/learning-assets/";
/// What the protocol serves: extension, kind and MIME type (`jpeg` is stored but never served).
const SERVED: [(&str, &str, &str); 7] = [
    ("png", "image", "image/png"),
    ("jpg", "image", "image/jpeg"),
    ("webp", "image", "image/webp"),
    ("wav", "audio", "audio/wav"),
    ("mp3", "audio", "audio/mpeg"),
    ("ogg", "audio", "audio/ogg"),
    ("webm", "audio", "audio/webm"),
];

pub struct AssetMetadata {
    pub id: String,
    pub relative_path: String,
    pub mime_type: &'static str,
    pub sha256: String,
    pub size_bytes: usize,
    pub duration_ms: i64,
}

fn fail<T>(code: &str) -> Result<T, String> {
    Err(code.to_string())
}

fn is_uuid_lower(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(index, c)| {
            if [8, 13, 18, 23].contains(&index) {
                c == '-'
            } else {
                c.is_ascii_digit() || ('a'..='f').contains(&c)
            }
        })
}

/// `RELATIVE_PATH_PATTERN` of the store, or of the protocol when `served` (no `jpeg`).
fn is_relative_path(name: &str, served: bool) -> bool {
    name.split_once('.').is_some_and(|(id, extension)| {
        is_uuid_lower(id)
            && if served {
                SERVED.iter().any(|(ext, _, _)| *ext == extension)
            } else {
                EXTENSIONS.contains(&extension)
            }
    })
}

/// `ensureDirectoryPath`: every component from the filesystem root is a real directory.
fn ensure_directory_path(target: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in target.components() {
        current.push(component);
        if !matches!(component, Component::Normal(_)) {
            continue;
        }
        if fs::symlink_metadata(&current).is_err() {
            match fs::create_dir(&current) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        let meta = fs::symlink_metadata(&current).map_err(|error| error.to_string())?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return fail("invalid_root");
        }
    }
    Ok(())
}

fn staging(root: &Path) -> PathBuf {
    root.join(".staging")
}

pub fn initialize(root: &Path) -> Result<(), String> {
    ensure_directory_path(root)?;
    ensure_directory_path(&staging(root))
}

/// `cleanupStaging`: staged files from an interrupted publish are removed; a directory is not expected.
pub fn cleanup_staging(root: &Path) -> Result<(), String> {
    initialize(root)?;
    for entry in fs::read_dir(staging(root)).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        let meta = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        if meta.is_dir() {
            return fail("staging_invalid");
        }
        fs::remove_file(&path).map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub async fn referenced_paths(c: &Connected) -> Result<Vec<String>, String> {
    let conn = c.db.conn()?;
    Ok(storage::find_all(&conn, c, &GENERATED_ASSET, &[], &[])
        .await?
        .iter()
        .filter_map(|asset| str_of(asset, "relativePath").map(str::to_string))
        .collect())
}

/// `cleanupUnreferenced`: asset files no row points at (left by a crash between publish and commit).
pub fn cleanup_unreferenced(root: &Path, referenced: &[String]) -> Result<Vec<String>, String> {
    initialize(root)?;
    let mut removed = Vec::new();
    for entry in fs::read_dir(root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_relative_path(&name, false) || referenced.contains(&name) {
            continue;
        }
        let meta = match fs::symlink_metadata(entry.path()) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        fs::remove_file(entry.path()).map_err(|error| error.to_string())?;
        removed.push(name);
    }
    Ok(removed)
}

pub fn resolve(root: &Path, relative_path: &str) -> Result<PathBuf, String> {
    if is_relative_path(relative_path, false) {
        Ok(root.join(relative_path))
    } else {
        fail("asset_path_invalid")
    }
}

/// `read`: a regular file of at most 64 MiB, not empty.
pub fn read(root: &Path, relative_path: &str) -> Result<Vec<u8>, String> {
    let path = resolve(root, relative_path)?;
    let meta = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return fail("asset_path_invalid");
    }
    if meta.len() > MAX_BYTES as u64 {
        return fail("asset_too_large");
    }
    let bytes = fs::read(&path).map_err(|error| error.to_string())?;
    if bytes.is_empty() {
        return fail("invalid_input");
    }
    Ok(bytes)
}

/// `remove`: a missing file is already removed.
pub fn remove(root: &Path, relative_path: &str) -> Result<(), String> {
    let path = resolve(root, relative_path)?;
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => fail("asset_path_invalid"),
        Ok(_) => fs::remove_file(&path).map_err(|error| error.to_string()),
    }
}

fn is_mp3(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"ID3") {
        return bytes.len() >= 10
            && bytes[3] < 0xff
            && bytes[4] < 0xff
            && bytes[6..10].iter().all(|byte| *byte < 0x80);
    }
    if bytes.len() < 3 || bytes[0] != 0xff || (bytes[1] & 0xe0) != 0xe0 {
        return false;
    }
    let version = (bytes[1] >> 3) & 0x03;
    let layer = (bytes[1] >> 1) & 0x03;
    let bitrate = (bytes[2] >> 4) & 0x0f;
    let sample_rate = (bytes[2] >> 2) & 0x03;
    version != 1 && layer != 0 && bitrate != 0 && bitrate != 0x0f && sample_rate != 3
}

/// `detectAudio`: the container from its magic bytes.
fn detect_audio(bytes: &[u8]) -> Result<(&'static str, &'static str), String> {
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        Ok(("wav", "audio/wav"))
    } else if is_mp3(bytes) {
        Ok(("mp3", "audio/mpeg"))
    } else if bytes.starts_with(b"OggS") {
        Ok(("ogg", "audio/ogg"))
    } else if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        Ok(("webm", "audio/webm"))
    } else {
        fail("invalid_audio")
    }
}

fn random_hex(bytes: usize) -> String {
    let mut out = String::new();
    while out.len() < bytes * 2 {
        out.push_str(&uuid::Uuid::new_v4().simple().to_string());
    }
    out.truncate(bytes * 2);
    out
}

/// `writeExclusive`: create-new, owner-only, synced.
fn write_exclusive(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| error.to_string())?;
    file.write_all(bytes).map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())
}

/// ffprobe with the store's locked-down environment and a 30 s limit.
fn run_ffprobe(args: &[&str], file: &Path) -> Result<Value, String> {
    let probe = crate::media::binaries::ffprobe().map_err(|_| "audio_probe_unavailable")?;
    let mut child = Command::new(probe)
        .args(["-v", "error", "-protocol_whitelist", "file,pipe"])
        .args(args)
        .arg(file)
        .env_clear()
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .env("PATH", "/usr/bin:/bin")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "audio_probe_unavailable")?;
    let started = Instant::now();
    loop {
        match child.try_wait().map_err(|error| error.to_string())? {
            Some(_) => break,
            None if started.elapsed() > PROBE_TIMEOUT => {
                let _ = child.kill();
                return fail("invalid_audio");
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return fail("invalid_audio");
    }
    serde_json::from_slice(&output.stdout).map_err(|_| "invalid_audio".to_string())
}

/// `parseDurationMs`: seconds (number or numeric string) to rounded milliseconds.
fn duration_ms(value: &Value) -> Option<f64> {
    let seconds = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(text) => js_number(text)?,
        _ => return None,
    };
    (seconds.is_finite() && seconds >= 0.0).then(|| (seconds * 1000.0).round())
}

/// `Number(text)` for the decimal spellings ffprobe prints.
fn js_number(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() {
        Some(0.0)
    } else {
        text.parse().ok()
    }
}

/// `packetDurationMs`: last packet end minus first timestamp, for WebM without a duration.
fn packet_duration_ms(packets: &[Value]) -> Option<f64> {
    let timestamp = |value: &Value| {
        match value {
            Value::Number(n) => n.as_f64(),
            Value::String(text) => js_number(text),
            _ => None,
        }
        .filter(|value| value.is_finite())
    };
    let (mut first, mut last, mut end) = (f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for packet in packets {
        let Some(at) = timestamp(&packet["pts_time"]).or_else(|| timestamp(&packet["dts_time"]))
        else {
            continue;
        };
        first = first.min(at);
        last = last.max(at);
        if let Some(duration) = timestamp(&packet["duration_time"]).filter(|d| *d >= 0.0) {
            end = end.max(at + duration);
        }
    }
    (first.is_finite() && last.is_finite()).then(|| ((last.max(end) - first) * 1000.0).round())
}

fn format_matches(extension: &str, format_name: &str) -> bool {
    let names: Vec<String> = format_name
        .split(',')
        .map(|name| name.trim().to_lowercase())
        .collect();
    let has = |name: &str| names.iter().any(|candidate| candidate == name);
    match extension {
        "wav" => has("wav"),
        "mp3" => has("mp3"),
        "ogg" => has("ogg") || has("oga"),
        _ => has("webm") || has("matroska"),
    }
}

/// `inspectAudioFile`: the container must match its signature and hold 1 ms to 2 h of audio.
fn inspect_audio(file: &Path, extension: &str) -> Result<i64, String> {
    let probed = run_ffprobe(
        &[
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-select_streams",
            "a:0",
            "-show_entries",
            "format=format_name,duration:stream=codec_type,duration",
        ],
        file,
    )?;
    if !format_matches(
        extension,
        probed["format"]["format_name"].as_str().unwrap_or(""),
    ) {
        return fail("invalid_audio");
    }
    let Some(stream) = probed["streams"].as_array().and_then(|streams| {
        streams
            .iter()
            .find(|stream| stream["codec_type"] == "audio")
    }) else {
        return fail("invalid_audio");
    };
    let mut duration =
        duration_ms(&stream["duration"]).or_else(|| duration_ms(&probed["format"]["duration"]));
    if duration.is_none() && extension == "webm" {
        let packets = run_ffprobe(
            &[
                "-print_format",
                "json",
                "-show_packets",
                "-select_streams",
                "a:0",
                "-show_entries",
                "packet=pts_time,dts_time,duration_time",
            ],
            file,
        )?;
        duration = packet_duration_ms(packets["packets"].as_array().map_or(&[], Vec::as_slice));
    }
    match duration {
        Some(ms) if ms > 0.0 && ms <= MAX_AUDIO_DURATION_MS as f64 => Ok(ms as i64),
        _ => fail("invalid_audio"),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `importBytes` for `kind: "audio"`: probe a staged copy, then publish `<id>.<ext>` without
/// replacing an existing file (an identical file under the id is reused).
pub fn import_audio(root: &Path, id: &str, bytes: &[u8]) -> Result<AssetMetadata, String> {
    if bytes.is_empty() {
        return fail("invalid_input");
    }
    if bytes.len() > MAX_BYTES {
        return fail("asset_too_large");
    }
    let id = id.to_lowercase();
    initialize(root)?;
    let (extension, mime_type) = detect_audio(bytes)?;
    let probe = staging(root).join(format!(".probe-{id}-{}.tmp", random_hex(12)));
    let inspected = write_exclusive(&probe, bytes).and_then(|()| inspect_audio(&probe, extension));
    let _ = fs::remove_file(&probe);
    let duration_ms = inspected?;
    let sha256 = sha256_hex(bytes);
    let metadata = |relative_path: String| AssetMetadata {
        id: id.clone(),
        relative_path,
        mime_type,
        sha256: sha256.clone(),
        size_bytes: bytes.len(),
        duration_ms,
    };
    for existing in EXTENSIONS {
        let relative_path = format!("{id}.{existing}");
        if fs::symlink_metadata(root.join(&relative_path)).is_ok() {
            return if read(root, &relative_path)? == bytes {
                Ok(metadata(relative_path))
            } else {
                fail("asset_conflict")
            };
        }
    }
    let relative_path = format!("{id}.{extension}");
    let stage = staging(root).join(format!(".{relative_path}.{}.stage", random_hex(12)));
    write_exclusive(&stage, bytes)?;
    // link() publishes without replacing; removing the staged name completes the move.
    let linked = fs::hard_link(&stage, root.join(&relative_path));
    let _ = fs::remove_file(&stage);
    match linked {
        Ok(()) => Ok(metadata(relative_path)),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if read(root, &relative_path)? == bytes {
                Ok(metadata(relative_path))
            } else {
                fail("asset_conflict")
            }
        }
        Err(error) => Err(error.to_string()),
    }
}

fn text_response(
    status: StatusCode,
    body: &str,
    method: &str,
    headers: &[(&str, String)],
) -> Response<Vec<u8>> {
    let mut builder = Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("Content-Length", body.len().to_string());
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let body = if method == "HEAD" {
        Vec::new()
    } else {
        body.as_bytes().to_vec()
    };
    builder.body(body).unwrap_or_default()
}

enum Denied {
    Forbidden,
    NotFound,
}

/// `parseRangeHeader`: one `bytes=a-b`, `bytes=a-` or `bytes=-n`; `Err` is 416.
fn parse_range(value: Option<&str>, length: usize) -> Result<Option<(usize, usize)>, ()> {
    let Some(value) = value else { return Ok(None) };
    let spec = value.trim().strip_prefix("bytes=").ok_or(())?;
    if spec.contains(',') {
        return Err(());
    }
    let (start, end) = spec.split_once('-').ok_or(())?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let number = |text: &str| -> Result<usize, ()> {
        text.parse::<u64>()
            .ok()
            .filter(|n| *n <= 9_007_199_254_740_991)
            .map(|n| n as usize)
            .ok_or(())
    };
    match (digits(start), digits(end)) {
        (true, true) => {
            let (start, requested_end) = (number(start)?, number(end)?);
            if start >= length || start > requested_end {
                return Err(());
            }
            Ok(Some((start, requested_end.min(length - 1))))
        }
        (true, false) if end.is_empty() => {
            let start = number(start)?;
            if start >= length {
                return Err(());
            }
            Ok(Some((start, length - 1)))
        }
        (false, true) if start.is_empty() => {
            let suffix = number(end)?;
            if suffix == 0 || length == 0 {
                return Err(());
            }
            Ok(Some((length.saturating_sub(suffix), length - 1)))
        }
        _ => Err(()),
    }
}

/// `LearningAssetProtocol.handle`, or Electron's 403 when no profile is open.
pub async fn serve(
    connected: Option<&Connected>,
    url: &str,
    method: &str,
    range: Option<&str>,
) -> Response<Vec<u8>> {
    let method = method.to_ascii_uppercase();
    let Some(c) = connected else {
        return crate::protocol::learning_asset_unavailable();
    };
    if method != "GET" && method != "HEAD" {
        return text_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "Method not allowed",
            &method,
            &[("Allow", "GET, HEAD".into())],
        );
    }
    match authorized_asset(c, url).await {
        Ok((bytes, mime_type, sha256)) => {
            let Ok(range) = parse_range(range, bytes.len()) else {
                return text_response(
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    "Range not satisfiable",
                    &method,
                    &[
                        ("Accept-Ranges", "bytes".into()),
                        ("Content-Range", format!("bytes */{}", bytes.len())),
                    ],
                );
            };
            let mut builder = Response::builder()
                .header("Accept-Ranges", "bytes")
                .header("Cache-Control", "private, no-store")
                .header("Content-Type", mime_type)
                .header("ETag", format!("\"{sha256}\""));
            let total = bytes.len();
            let body = match range {
                Some((start, end)) => {
                    builder = builder
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header("Content-Range", format!("bytes {start}-{end}/{total}"));
                    bytes[start..=end].to_vec()
                }
                None => {
                    builder = builder.status(StatusCode::OK);
                    bytes
                }
            };
            builder = builder.header("Content-Length", body.len().to_string());
            let body = if method == "HEAD" { Vec::new() } else { body };
            builder.body(body).unwrap_or_default()
        }
        Err(Denied::Forbidden) => text_response(
            StatusCode::FORBIDDEN,
            "Learning asset access denied",
            &method,
            &[],
        ),
        Err(Denied::NotFound) => text_response(
            StatusCode::NOT_FOUND,
            "Learning asset unavailable",
            &method,
            &[],
        ),
    }
}

/// `parseLearningAssetUrl`, the row lookup and the integrity checks: the bytes, MIME type and hash.
async fn authorized_asset(
    c: &Connected,
    url: &str,
) -> Result<(Vec<u8>, &'static str, String), Denied> {
    c.learning.assert_open().map_err(|_| Denied::Forbidden)?;
    // Tauri may hand the URL over as `enjoy://localhost/library/...`.
    let url = url.replacen("enjoy://localhost/library/", "enjoy://library/", 1);
    if url.len() > 1024 || !url.starts_with(&URL_PREFIX[..URL_PREFIX.len() - 1]) {
        return Err(Denied::NotFound);
    }
    let relative_path = url
        .strip_prefix(&format!("{URL_PREFIX}{}/", c.connection_id))
        .ok_or(Denied::Forbidden)?;
    if !is_relative_path(relative_path, true) {
        return Err(Denied::NotFound);
    }
    let Some((_, kind, mime_type)) = relative_path
        .rsplit_once('.')
        .and_then(|(_, ext)| SERVED.iter().find(|(served, _, _)| *served == ext))
        .copied()
    else {
        return Err(Denied::NotFound);
    };
    let conn = c.db.conn().map_err(|_| Denied::NotFound)?;
    let asset = storage::find_one(
        &conn,
        c,
        &GENERATED_ASSET,
        &[("relativePath", Value::String(relative_path.to_string()))],
    )
    .await
    .map_err(|_| Denied::NotFound)?
    .ok_or(Denied::NotFound)?;
    c.learning.assert_open().map_err(|_| Denied::Forbidden)?;
    let sha256 = str_of(&asset, "sha256").unwrap_or_default().to_string();
    let size = asset["sizeBytes"].as_i64().unwrap_or(-1);
    let hex = sha256.len() == 64
        && sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if asset["kind"] != kind
        || asset["mimeType"] != mime_type
        || !hex
        || !(0..=MAX_BYTES as i64).contains(&size)
    {
        return Err(Denied::NotFound);
    }
    let bytes = read(&c.learning.asset_root, relative_path).map_err(|_| Denied::NotFound)?;
    c.learning.assert_open().map_err(|_| Denied::Forbidden)?;
    if bytes.len() as i64 != size || sha256_hex(&bytes) != sha256 {
        return Err(Denied::NotFound);
    }
    Ok((bytes, mime_type, sha256))
}

/// `scripts/check-learning-asset-protocol.mjs`, against the Rust protocol.
#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::commands::learning::runtime::tests::{open_profile, sql};

    const ID: &str = "0f0e0d0c-0b0a-4900-8800-112233445566";
    const PAYLOAD: &[u8] = b"\x89PNG\r\n\x1a\nnot really an image";

    async fn served() -> (tempfile::TempDir, std::sync::Arc<Connected>, String) {
        let dir = tempfile::tempdir().unwrap();
        let c = open_profile(dir.path()).await;
        let name = format!("{ID}.png");
        fs::write(c.learning.asset_root.join(&name), PAYLOAD).unwrap();
        let date = "'2026-01-01 00:00:00.000 +00:00'";
        let row = format!(
            "INSERT INTO generated_assets (id, profile_id, created_at, updated_at, slot_id, relative_path, kind, mime_type, sha256, size_bytes) VALUES ('{ID}', 'local', {date}, {date}, '{ID}', '{name}', 'image', 'image/png', '{}', {})",
            sha256_hex(PAYLOAD),
            PAYLOAD.len()
        );
        sql(&c, &row).await;
        let url = format!("{URL_PREFIX}{}/{name}", c.connection_id);
        (dir, c, url)
    }

    fn header<'a>(response: &'a Response<Vec<u8>>, name: &str) -> &'a str {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn serves_an_authorized_file_with_cache_and_integrity_headers() {
        let (_dir, c, url) = served().await;
        let response = serve(Some(&c), &url, "GET", None).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.body(), PAYLOAD);
        assert_eq!(header(&response, "Content-Type"), "image/png");
        assert_eq!(
            header(&response, "Content-Length"),
            PAYLOAD.len().to_string()
        );
        assert_eq!(header(&response, "Accept-Ranges"), "bytes");
        assert_eq!(
            header(&response, "ETag"),
            format!("\"{}\"", sha256_hex(PAYLOAD))
        );
        assert_eq!(header(&response, "Cache-Control"), "private, no-store");
        let localhost = url.replace("enjoy://library/", "enjoy://localhost/library/");
        assert_eq!(serve(Some(&c), &localhost, "GET", None).await.status(), 200);
    }

    #[tokio::test]
    async fn serves_head_and_single_ranges_and_refuses_the_rest_with_416() {
        let (_dir, c, url) = served().await;
        let head = serve(Some(&c), &url, "HEAD", None).await;
        assert_eq!((head.status().as_u16(), head.body().len()), (200, 0));
        assert_eq!(header(&head, "Content-Length"), PAYLOAD.len().to_string());
        let range = serve(Some(&c), &url, "GET", Some("bytes=1-4")).await;
        assert_eq!(range.status(), 206);
        assert_eq!(range.body(), &PAYLOAD[1..5]);
        assert_eq!(
            header(&range, "Content-Range"),
            format!("bytes 1-4/{}", PAYLOAD.len())
        );
        let suffix = serve(Some(&c), &url, "HEAD", Some("bytes=-4")).await;
        assert_eq!((suffix.status().as_u16(), suffix.body().len()), (206, 0));
        assert_eq!(header(&suffix, "Content-Length"), "4");
        for value in [
            "bytes=0-1,3-4",
            "bytes=99-100",
            "bytes=4-1",
            "bytes=-0",
            "bytes=-1-2",
        ] {
            let invalid = serve(Some(&c), &url, "GET", Some(value)).await;
            assert_eq!(invalid.status(), 416, "{value}");
            assert_eq!(
                header(&invalid, "Content-Range"),
                format!("bytes */{}", PAYLOAD.len())
            );
        }
    }

    #[tokio::test]
    async fn requires_a_matching_row_and_checksum_and_answers_generically() {
        let (_dir, c, url) = served().await;
        let root = &c.learning.asset_root;
        let unknown = url.replace(ID, "0f0e0d0c-0b0a-4900-8800-000000000000");
        for candidate in [
            unknown,
            format!("{url}?download=1"),
            format!("{url}#fragment"),
            url.replace(".png", ".jpeg"),
            url.replace(&format!("{ID}.png"), &format!("{}.png", ID.to_uppercase())),
            url.replace(".png", "%2Epng"),
            format!("{url}/extra"),
            url.replace("enjoy://library", "enjoy://other"),
        ] {
            let response = serve(Some(&c), &candidate, "GET", None).await;
            assert_eq!(response.status(), 404, "{candidate}");
            assert_eq!(response.body(), b"Learning asset unavailable");
        }
        fs::write(root.join(format!("{ID}.png")), b"tampered!").unwrap();
        assert_eq!(serve(Some(&c), &url, "GET", None).await.status(), 404);
        fs::remove_file(root.join(format!("{ID}.png"))).unwrap();
        assert_eq!(serve(Some(&c), &url, "GET", None).await.status(), 404);
    }

    #[tokio::test]
    async fn refuses_other_connections_closed_profiles_and_other_methods() {
        let (_dir, c, url) = served().await;
        assert_eq!(serve(Some(&c), &url, "POST", None).await.status(), 405);
        let stale = url.replace(&c.connection_id, "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa");
        let denied = serve(Some(&c), &stale, "GET", None).await;
        assert_eq!(denied.status(), 403);
        assert_eq!(denied.body(), b"Learning asset access denied");
        assert_eq!(serve(None, &url, "GET", None).await.status(), 403);
        c.learning.close().await;
        assert_eq!(serve(Some(&c), &url, "GET", None).await.status(), 403);
    }

    #[test]
    fn store_paths_are_canonical_uuid_names() {
        let root = Path::new("/tmp/learning-assets");
        assert!(resolve(root, &format!("{ID}.jpeg")).is_ok());
        for bad in [
            "../x.png",
            "0F0E0D0C-0B0A-4900-8800-112233445566.png",
            "x.png",
            &format!("{ID}.gif"),
        ] {
            assert_eq!(resolve(root, bad), Err("asset_path_invalid".to_string()));
        }
    }

    #[test]
    fn audio_containers_are_detected_by_signature() {
        assert_eq!(detect_audio(b"RIFF\0\0\0\0WAVEfmt ").unwrap().0, "wav");
        assert_eq!(detect_audio(b"OggS\0").unwrap().0, "ogg");
        assert_eq!(detect_audio(&[0x1a, 0x45, 0xdf, 0xa3]).unwrap().0, "webm");
        assert_eq!(detect_audio(&[0xff, 0xfb, 0x90, 0x00]).unwrap().0, "mp3");
        assert_eq!(detect_audio(b"ID3\x04\0\0\0\0\0\x0a").unwrap().0, "mp3");
        assert_eq!(
            detect_audio(b"hello").err().as_deref(),
            Some("invalid_audio")
        );
        let packets = serde_json::json!([
            {"pts_time": "0.5", "duration_time": "0.02"},
            {"pts_time": "1.000", "duration_time": "0.02"},
            {"dts_time": "0.48"},
        ]);
        assert_eq!(packet_duration_ms(packets.as_array().unwrap()), Some(540.0));
    }
}
