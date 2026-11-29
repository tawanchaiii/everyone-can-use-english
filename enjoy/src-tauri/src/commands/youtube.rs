//! YouTube downloads of `src/main/youtubedr.ts` and `src/main/yt-dlp.ts`: yt-dlp when it
//! is installed, the bundled youtubedr otherwise. Both run as child processes with a
//! reduced environment, and report progress as `download-on-state` events.

use crate::backend::Backend;
use crate::media::binaries;
use crate::media::paths::MediaPaths;
use crate::network_policy::assert_allowed_network_url;
use regex::Regex;
use serde_json::{Value, json as value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

const TEN_MINUTES: Duration = Duration::from_secs(600);
const ONE_MINUTE: Duration = Duration::from_secs(60);
const VALID_QUERY_HOSTS: [&str; 5] = [
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "gaming.youtube.com",
];
const ENV_KEYS: [&str; 22] = [
    "PATH",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "SystemRoot",
    "WINDIR",
    "PATHEXT",
    "COMSPEC",
    "TEMP",
    "TMP",
    "TMPDIR",
];
const PROXY_KEYS: [&str; 6] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

/// `getYtVideoId`
pub fn video_id(url: &str) -> Result<String, String> {
    let parsed = tauri::Url::parse(url).map_err(|_| "Invalid URL".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Unsupported YouTube URL protocol".into());
    }
    let mut id = parsed
        .query_pairs()
        .find(|(key, _)| key == "v")
        .map(|(_, value)| value.into_owned());
    let path_host = Regex::new(r"^https?://(youtu\.be/|(www\.)?youtube\.com/(embed|v|shorts)/)")
        .map_err(|error| error.to_string())?;
    let host = parsed.host_str().unwrap_or_default();
    if path_host.is_match(url.trim()) && id.is_none() {
        let mut segments = parsed.path().split('/');
        let index = if host == "youtu.be" && parsed.port().is_none() {
            1
        } else {
            2
        };
        id = segments.nth(index).map(str::to_string);
    } else if !host.is_empty() && !VALID_QUERY_HOSTS.contains(&host) {
        return Err("Not a YouTube domain".into());
    }
    let id = id
        .filter(|id| !id.is_empty())
        .ok_or("No YouTube video id found")?;
    let id: String = id.chars().take(11).collect();
    let valid = id.trim().chars().count() == 11
        && id
            .trim()
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !valid {
        return Err(format!("Invalid video id: \"{id}\""));
    }
    Ok(id)
}

/// `validateYtURL`
pub fn is_youtube_url(url: &str) -> bool {
    video_id(url).is_ok()
}

/// The URL check every entry point makes: the retired-host policy, then the video id.
fn assert_allowed_yt_url(url: &str) -> Result<String, String> {
    assert_allowed_network_url(url, "youtube-subprocess", "download")?;
    video_id(url)
}

/// `proxyEnv` then `downloaderEnv`: the process environment with the saved proxy applied,
/// cut to the keys a downloader needs, with the Homebrew paths on `PATH` for a Finder launch.
fn subprocess_env(backend: &Backend) -> Result<BTreeMap<String, String>, String> {
    let mut all: BTreeMap<String, String> = std::env::vars().collect();
    if let Some(proxy) = backend.settings.get("proxy")? {
        let url = proxy.get("url").and_then(Value::as_str).unwrap_or_default();
        if proxy.get("enabled").is_some_and(super::sequelize::truthy) && !url.is_empty() {
            assert_allowed_network_url(url, "youtube-subprocess", "proxy")?;
            all.insert("HTTP_PROXY".into(), url.into());
            all.insert("HTTPS_PROXY".into(), url.into());
        }
    }
    let mut env: BTreeMap<String, String> = ENV_KEYS
        .iter()
        .filter_map(|key| Some((key.to_string(), all.get(*key)?.clone())))
        .collect();
    for key in PROXY_KEYS {
        if let Some(url) = env.get(key).filter(|url| !url.is_empty()) {
            assert_allowed_network_url(url, "youtube-subprocess", "proxy")?;
        }
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    let current = env.get("PATH").cloned().unwrap_or_default();
    let extra = if cfg!(target_os = "macos") {
        vec!["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"]
    } else {
        Vec::new()
    };
    for dir in std::env::split_paths(&current).chain(extra.into_iter().map(PathBuf::from)) {
        if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    let path = std::env::join_paths(dirs).map_err(|error| error.to_string())?;
    env.insert("PATH".into(), path.to_string_lossy().into_owned());
    Ok(env)
}

/// `findYtDlp`, with ADR-014's order first: `ENJOY_YT_DLP`, a sidecar, then the absolute
/// `PATH` entries.
fn find_yt_dlp(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    if let Ok(path) = binaries::yt_dlp() {
        return Some(path);
    }
    let name = format!("yt-dlp{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(env.get("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file())
}

/// `autoDownload`: the downloaded file's path.
pub async fn auto_download(backend: &Backend, url: &str) -> Result<PathBuf, String> {
    let video_id = assert_allowed_yt_url(url)?;
    let env = subprocess_env(backend)?;
    let cache = MediaPaths::from_backend(backend)?.cache()?;
    let events = backend.events.clone();
    if let Some(binary) = find_yt_dlp(&env) {
        let ffmpeg = binaries::ffmpeg()?;
        return run_yt_dlp(&binary, url, &cache, &ffmpeg, &env, |percent, speed| {
            events(
                "download-on-state",
                vec![value!({ "name": video_id, "state": "progressing", "received": percent, "speed": speed })],
            );
        })
        .await;
    }
    let youtubedr = binaries::youtubedr()?;
    let info = youtubedr_info(&youtubedr, url, &env).await?;
    let format = info["Formats"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|format| {
            format["AudioChannels"].as_f64().is_some_and(|n| n != 0.0)
                && format["MimeType"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("video"))
        })
        .ok_or("No suitable format found")?;
    let filename = format!(
        "{}.mp4",
        snake_case(info["Title"].as_str().unwrap_or_default())
    );
    let result = youtubedr_download(
        &youtubedr,
        url,
        &format["Itag"].to_string(),
        &filename,
        &cache,
        &env,
        |received, speed| {
            events(
                "download-on-state",
                vec![value!({ "name": filename, "state": "progressing", "received": received, "speed": speed })],
            );
        },
    )
    .await;
    if result.is_err() {
        events(
            "download-on-state",
            vec![value!({ "name": filename, "state": "interrupted" })],
        );
    }
    result
}

fn command(binary: &Path, env: &BTreeMap<String, String>) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

/// `downloadWithYtDlp`: into a fresh `youtube-*` folder of the cache, as `video.mp4`.
async fn run_yt_dlp(
    binary: &Path,
    url: &str,
    cache: &Path,
    ffmpeg: &Path,
    env: &BTreeMap<String, String>,
    on_progress: impl Fn(f64, &str),
) -> Result<PathBuf, String> {
    let directory = cache.join(format!("youtube-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let output = directory.join("video.mp4");
    let result = async {
        let mut child = command(binary, env)
            .args([
                "--ignore-config",
                "--no-playlist",
                "--newline",
                "--no-colors",
            ])
            .args([
                "--socket-timeout",
                "30",
                "--retries",
                "3",
                "--ffmpeg-location",
            ])
            .arg(ffmpeg)
            .args([
                "--format",
                "bv*[vcodec^=avc1][height<=720]+ba[ext=m4a]/b[ext=mp4]/b",
                "--merge-output-format",
                "mp4",
                "--remux-video",
                "mp4",
                "--progress-template",
                "download:ENJOY_PROGRESS %(progress._percent_str)s|%(progress._speed_str)s",
                "--output",
            ])
            .arg(directory.join("video.%(ext)s"))
            .args(["--", url])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| error.to_string())?;
        let stdout = child.stdout.take().ok_or("yt-dlp has no stdout")?;
        let progress =
            Regex::new(r"^ENJOY_PROGRESS\s+([\d.]+)%\s*\|(.*)$").map_err(|e| e.to_string())?;
        let run = async {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(found) = progress.captures(&line) {
                    let percent: f64 = found[1].parse().unwrap_or(0.0);
                    on_progress(percent.clamp(0.0, 100.0), found[2].trim());
                }
            }
            child.wait().await.map_err(|error| error.to_string())
        };
        let status = tokio::time::timeout(TEN_MINUTES, run)
            .await
            .map_err(|_| "yt-dlp download timed out".to_string())??;
        if !status.success() {
            return Err(format!(
                "yt-dlp failed with code {}",
                status.code().map_or("null".into(), |code| code.to_string())
            ));
        }
        if std::fs::metadata(&output).is_ok_and(|meta| meta.len() > 0) {
            Ok(output.clone())
        } else {
            Err("yt-dlp did not produce a non-empty MP4 file".into())
        }
    }
    .await;
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&directory);
    }
    result
}

/// `Youtubedr.info`: the video's JSON. Any stderr output counts as a failure, as in Electron.
async fn youtubedr_info(
    binary: &Path,
    url: &str,
    env: &BTreeMap<String, String>,
) -> Result<Value, String> {
    let run = async {
        let mut child = command(binary, env)
            .args(["info", url, "--format", "json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "Youtubedr info failed".to_string())?;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let read = async {
            if let Some(mut stdout) = stdout {
                stdout.read_to_end(&mut out).await.ok();
            }
            if let Some(mut stderr) = stderr {
                stderr.read_to_end(&mut err).await.ok();
            }
        };
        read.await;
        let status = child
            .wait()
            .await
            .map_err(|_| "Youtubedr info failed".to_string())?;
        if !status.success() || !err.is_empty() {
            return Err("Youtubedr info failed".to_string());
        }
        if out.is_empty() {
            return Err("Youtubedr info failed: unknown error".into());
        }
        serde_json::from_slice(&out).map_err(|_| "Youtubedr info returned invalid JSON".to_string())
    };
    tokio::time::timeout(ONE_MINUTE, run)
        .await
        .map_err(|_| "Youtubedr info failed".to_string())?
}

/// `Youtubedr.download`: progress comes from the percentage in its progress bar.
async fn youtubedr_download(
    binary: &Path,
    url: &str,
    quality: &str,
    filename: &str,
    directory: &Path,
    env: &BTreeMap<String, String>,
    on_progress: impl Fn(u64, &str),
) -> Result<PathBuf, String> {
    let mut child = command(binary, env)
        .args(["download", url])
        .arg(format!("--quality={quality}"))
        .arg(format!("--filename={filename}"))
        .arg(format!("--directory={}", directory.display()))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut stdout = child.stdout.take().ok_or("youtubedr has no stdout")?;
    let percent = Regex::new(r"iB (\d+) % \[").map_err(|e| e.to_string())?;
    let rate = Regex::new(r" \] (.*)").map_err(|e| e.to_string())?;
    let run = async {
        let (mut buffer, mut speed) = ([0u8; 4096], String::new());
        loop {
            let read = stdout.read(&mut buffer).await.map_err(|e| e.to_string())?;
            if read == 0 {
                break;
            }
            let chunk = String::from_utf8_lossy(&buffer[..read]);
            if let Some(found) = percent.captures(&chunk) {
                if let Some(found) = rate.captures(&chunk) {
                    speed = found[1].to_string();
                }
                on_progress(found[1].parse().unwrap_or(0), &speed);
            }
        }
        child.wait().await.map_err(|e| e.to_string())
    };
    let status = tokio::time::timeout(TEN_MINUTES, run)
        .await
        .map_err(|_| "Youtubedr download timed out".to_string())??;
    if !status.success() {
        return Err(format!(
            "Youtubedr download failed with code: {}",
            status.code().map_or("null".into(), |code| code.to_string())
        ));
    }
    let file = directory.join(filename);
    match std::fs::metadata(&file) {
        Ok(meta) if meta.len() == 0 => Err("Youtubedr download failed: empty file".into()),
        Ok(_) => Ok(file),
        Err(_) => Err("Youtubedr download failed: unknown error".into()),
    }
}

/// lodash `snakeCase` for the Latin titles YouTube gives: words split on anything that is
/// not a letter or digit and on lower-to-upper case changes, joined with `_` in lower case.
fn snake_case(text: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let (mut word, mut previous_lower) = (String::new(), false);
    for c in text.chars() {
        if !c.is_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            previous_lower = false;
            continue;
        }
        if c.is_uppercase() && previous_lower && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        previous_lower = c.is_lowercase() || c.is_ascii_digit();
        word.extend(c.to_lowercase());
    }
    if !word.is_empty() {
        words.push(word);
    }
    words.join("_")
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    const ID: &str = "YCldrsmxi_s";

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn env() -> BTreeMap<String, String> {
        BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())])
    }

    #[test]
    fn video_ids_follow_get_yt_video_id() {
        let ok = |url: &str| video_id(url).unwrap();
        assert_eq!(ok(&format!("https://www.youtube.com/watch?v={ID}")), ID);
        assert_eq!(ok(&format!("https://m.youtube.com/watch?v={ID}&t=3")), ID);
        assert_eq!(ok(&format!("https://youtu.be/{ID}")), ID);
        assert_eq!(
            ok(&format!("https://www.youtube.com/shorts/{ID}?feature=x")),
            ID
        );
        assert_eq!(ok(&format!("https://youtube.com/embed/{ID}")), ID);
        let err = |url: &str| video_id(url).unwrap_err();
        assert_eq!(err("https://vimeo.com/watch?v=abc"), "Not a YouTube domain");
        // youtu.be is only a path host: with ?v= the query branch refuses it, as in Electron.
        assert_eq!(
            err(&format!("https://youtu.be/{ID}?v={ID}")),
            "Not a YouTube domain"
        );
        assert_eq!(
            err("https://www.youtube.com/watch"),
            "No YouTube video id found"
        );
        assert_eq!(
            err("https://www.youtube.com/watch?v=short"),
            "Invalid video id: \"short\""
        );
        assert_eq!(
            err("ftp://www.youtube.com/watch?v=x"),
            "Unsupported YouTube URL protocol"
        );
        assert_eq!(err("nope"), "Invalid URL");
        assert!(!is_youtube_url("https://example.com/video.mp4"));
    }

    #[test]
    fn snake_case_matches_lodash_for_titles() {
        assert_eq!(snake_case("Hello, World! 2024"), "hello_world_2024");
        assert_eq!(snake_case("fooBar baz-QUX"), "foo_bar_baz_qux");
        assert_eq!(snake_case("  "), "");
    }

    #[test]
    fn subprocess_env_keeps_only_the_downloader_keys() {
        let dir = tempfile::tempdir().unwrap();
        let backend = crate::backend::Backend::new(
            crate::settings::SettingsStore::new(dir.path()),
            dir.path().into(),
            Box::new(|_, _| {}),
        );
        backend
            .settings
            .set(
                "proxy",
                value!({"enabled": true, "url": "http://127.0.0.1:7890"}),
            )
            .unwrap();
        let env = subprocess_env(&backend).unwrap();
        assert_eq!(env["HTTPS_PROXY"], "http://127.0.0.1:7890");
        assert!(env["PATH"].contains("/usr/bin"));
        assert!(env.keys().all(|key| ENV_KEYS.contains(&key.as_str())));
        backend
            .settings
            .set(
                "proxy",
                value!({"enabled": true, "url": "https://enjoy.bot/proxy"}),
            )
            .unwrap();
        assert!(subprocess_env(&backend).is_err());
    }

    #[tokio::test]
    async fn yt_dlp_progress_and_output_file() {
        let dir = tempfile::tempdir().unwrap();
        // Writes to the --output template with %(ext)s replaced, like yt-dlp does.
        let binary = script(
            dir.path(),
            "yt-dlp",
            r#"while [ $# -gt 0 ]; do case "$1" in --output) out="$2"; shift;; esac; shift; done
printf 'ENJOY_PROGRESS 25.5%%|1 MiB/s\n'
printf video > "$(printf %s "$out" | sed 's/%(ext)s/mp4/')""#,
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let url = format!("https://www.youtube.com/watch?v={ID}");
        let file = run_yt_dlp(
            &binary,
            &url,
            dir.path(),
            Path::new("/ffmpeg"),
            &env(),
            |p, s| {
                sink.lock().unwrap().push((p, s.to_string()));
            },
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"video");
        assert!(file.starts_with(dir.path()) && file.ends_with("video.mp4"));
        assert_eq!(*seen.lock().unwrap(), vec![(25.5, "1 MiB/s".to_string())]);
    }

    #[tokio::test]
    async fn yt_dlp_failure_removes_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let failing = script(dir.path(), "fail", "exit 3");
        let error = run_yt_dlp(&failing, "u", &cache, Path::new("/f"), &env(), |_, _| {})
            .await
            .unwrap_err();
        assert_eq!(error, "yt-dlp failed with code 3");
        let missing = script(dir.path(), "none", "exit 0");
        let error = run_yt_dlp(&missing, "u", &cache, Path::new("/f"), &env(), |_, _| {})
            .await
            .unwrap_err();
        assert_eq!(error, "yt-dlp did not produce a non-empty MP4 file");
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn youtubedr_info_and_download() {
        let dir = tempfile::tempdir().unwrap();
        let binary = script(
            dir.path(),
            "youtubedr",
            r#"if [ "$1" = info ]; then
  echo '{"Title":"Fake Title","Formats":[{"Itag":1,"AudioChannels":0,"MimeType":"video/mp4"},{"Itag":22,"AudioChannels":2,"MimeType":"video/mp4"}]}'
else
  for a in "$@"; do case "$a" in --filename=*) f="${a#--filename=}";; --directory=*) d="${a#--directory=}";; esac; done
  printf 'x iB 42 %% [ ] 3MB/s' ; printf data > "$d/$f"
fi"#,
        );
        let url = format!("https://www.youtube.com/watch?v={ID}");
        let info = youtubedr_info(&binary, &url, &env()).await.unwrap();
        assert_eq!(info["Title"], "Fake Title");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let file = youtubedr_download(
            &binary,
            &url,
            "22",
            "fake_title.mp4",
            dir.path(),
            &env(),
            |p, s| {
                sink.lock().unwrap().push((p, s.to_string()));
            },
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(file).unwrap(), b"data");
        assert_eq!(*seen.lock().unwrap(), vec![(42, "3MB/s".to_string())]);

        let noisy = script(dir.path(), "noisy", "echo '{}'; echo oops >&2");
        assert_eq!(
            youtubedr_info(&noisy, &url, &env()).await.unwrap_err(),
            "Youtubedr info failed"
        );
    }
}
