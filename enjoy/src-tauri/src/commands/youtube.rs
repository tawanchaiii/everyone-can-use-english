//! YouTube downloads of `src/main/youtubedr.ts` and `src/main/yt-dlp.ts` through the `yt-dlp`
//! crate (ADR-020). The crate runs a yt-dlp binary for the video info and downloads the
//! streams itself, then merges them with our ffmpeg. Progress goes out as `download-on-state`
//! events.

use crate::backend::Backend;
use crate::media::binaries;
use crate::media::paths::MediaPaths;
use crate::network_policy::assert_allowed_network_url;
use regex::Regex;
use serde_json::{Value, json as value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use yt_dlp::Downloader;
use yt_dlp::client::deps::Libraries;
use yt_dlp::client::proxy::{ProxyConfig, ProxyType};
use yt_dlp::events::DownloadEvent;
use yt_dlp::model::{
    AudioCodecPreference, AudioQuality, Video, VideoCodecPreference, VideoQuality,
};

const TEN_MINUTES: Duration = Duration::from_secs(600);
const ONE_MINUTE: Duration = Duration::from_secs(60);
const VALID_QUERY_HOSTS: [&str; 5] = [
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "gaming.youtube.com",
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

/// The saved proxy setting as the crate's proxy, after the retired-host check. Proxy
/// variables of the environment reach yt-dlp and the crate's own client unchanged, so they
/// are only checked.
fn proxy(backend: &Backend) -> Result<Option<ProxyConfig>, String> {
    for key in PROXY_KEYS {
        if let Some(url) = std::env::var(key).ok().filter(|url| !url.is_empty()) {
            assert_allowed_network_url(&url, "youtube-subprocess", "proxy")?;
        }
    }
    let Some(proxy) = backend.settings.get("proxy")? else {
        return Ok(None);
    };
    let url = proxy.get("url").and_then(Value::as_str).unwrap_or_default();
    if !proxy.get("enabled").is_some_and(super::sequelize::truthy) || url.is_empty() {
        return Ok(None);
    }
    assert_allowed_network_url(url, "youtube-subprocess", "proxy")?;
    let kind = if url.starts_with("socks") {
        ProxyType::Socks5
    } else {
        ProxyType::Http
    };
    Ok(Some(ProxyConfig::new(kind, url)))
}

/// ADR-020's order: `ENJOY_YT_DLP` or a sidecar, a system install on `PATH` (with the
/// Homebrew directories for a Finder launch), then the crate's managed copy under the
/// app data folder, downloaded on first use.
async fn yt_dlp_binary(paths: &MediaPaths, ffmpeg: &Path) -> Result<PathBuf, String> {
    if let Ok(path) = binaries::yt_dlp() {
        return Ok(path);
    }
    let name = format!("yt-dlp{}", std::env::consts::EXE_SUFFIX);
    let extra = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let system = std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .chain(extra.into_iter().filter(|_| cfg!(target_os = "macos")))
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file());
    if let Some(system) = system {
        return Ok(system);
    }
    let user_data = paths
        .user_data
        .as_ref()
        .ok_or("The app data folder is not set")?;
    let managed = user_data.join("bin").join(name);
    Libraries::new(managed, ffmpeg.into())
        .install_youtube()
        .await
        .map_err(|error| format!("yt-dlp was not found and could not be installed: {error}"))
}

async fn downloader(
    libraries: Libraries,
    directory: &Path,
    proxy: Option<ProxyConfig>,
) -> Result<Downloader, String> {
    let mut builder = Downloader::builder(libraries, directory).with_timeout(ONE_MINUTE);
    if let Some(proxy) = proxy {
        builder = builder.with_proxy(proxy);
    }
    builder.build().await.map_err(|error| error.to_string())
}

async fn fetch(downloader: &Downloader, url: &str) -> Result<Video, String> {
    tokio::time::timeout(ONE_MINUTE, downloader.fetch_video_infos(url))
        .await
        .map_err(|_| "yt-dlp info timed out".to_string())?
        .map_err(|error| error.to_string())
}

/// `downloadWithYtDlp`: H.264 up to 720p with AAC, into a fresh `youtube-*` folder of the
/// cache, as `video.mp4`, with the video's title.
async fn download(
    libraries: Libraries,
    url: &str,
    cache: &Path,
    proxy: Option<ProxyConfig>,
    on_progress: impl Fn(f64, &str) + Send + 'static,
) -> Result<(PathBuf, String), String> {
    let directory = cache.join(format!("youtube-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let result = async {
        let downloader = downloader(libraries, &directory, proxy).await?;
        let video = fetch(&downloader, url).await?;
        let mut events = downloader.subscribe_events();
        let progress = tokio::spawn(async move {
            while let Ok(event) = events.recv().await {
                if let DownloadEvent::DownloadProgress {
                    downloaded_bytes,
                    total_bytes,
                    speed_bytes_per_sec,
                    ..
                } = &*event
                    && *total_bytes > 0
                {
                    let percent = *downloaded_bytes as f64 / *total_bytes as f64 * 100.0;
                    let speed = format!("{:.1}MiB/s", speed_bytes_per_sec / 1_048_576.0);
                    on_progress(percent.clamp(0.0, 100.0), &speed);
                }
            }
        });
        let downloaded = tokio::time::timeout(
            TEN_MINUTES,
            downloader.download_video_with_quality(
                &video,
                "video.mp4",
                VideoQuality::Medium,
                VideoCodecPreference::AVC1,
                AudioQuality::Best,
                AudioCodecPreference::AAC,
            ),
        )
        .await;
        progress.abort();
        let output = downloaded
            .map_err(|_| "yt-dlp download timed out".to_string())?
            .map_err(|error| error.to_string())?;
        if std::fs::metadata(&output).is_ok_and(|meta| meta.len() > 0) {
            Ok((output, video.title.clone()))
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

/// `autoDownload`: the downloaded file's path.
pub async fn auto_download(backend: &Backend, url: &str) -> Result<(PathBuf, String), String> {
    let video_id = assert_allowed_yt_url(url)?;
    let proxy = proxy(backend)?;
    let paths = MediaPaths::from_backend(backend)?;
    let cache = paths.cache()?;
    let ffmpeg = binaries::ffmpeg()?;
    let libraries = Libraries::new(yt_dlp_binary(&paths, &ffmpeg).await?, ffmpeg);
    let events = backend.events.clone();
    download(libraries, url, &cache, proxy, move |percent, speed| {
        events(
            "download-on-state",
            vec![value!({ "name": video_id, "state": "progressing", "received": percent, "speed": speed })],
        );
    })
    .await
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const ID: &str = "YCldrsmxi_s";

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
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

    fn backend(dir: &Path) -> crate::backend::Backend {
        crate::backend::Backend::new(
            crate::settings::SettingsStore::new(dir),
            dir.into(),
            Box::new(|_, _| {}),
        )
    }

    #[test]
    fn proxy_setting_is_checked_against_the_retired_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let backend = backend(dir.path());
        assert!(proxy(&backend).unwrap().is_none());
        backend
            .settings
            .set(
                "proxy",
                value!({"enabled": true, "url": "http://127.0.0.1:7890"}),
            )
            .unwrap();
        assert_eq!(
            proxy(&backend).unwrap().unwrap().url(),
            "http://127.0.0.1:7890"
        );
        backend
            .settings
            .set(
                "proxy",
                value!({"enabled": true, "url": "https://enjoy.bot/proxy"}),
            )
            .unwrap();
        assert!(proxy(&backend).is_err());
    }

    #[tokio::test]
    async fn info_comes_from_the_yt_dlp_binary_given_to_libraries() {
        let dir = tempfile::tempdir().unwrap();
        let fake = script(
            dir.path(),
            "yt-dlp",
            r#"echo '{"id":"YCldrsmxi_s","title":"Fake Title","formats":[],"age_limit":0,"live_status":"not_live","playable_in_embed":true,"extractor":"youtube","extractor_key":"Youtube","_version":{"version":"2026.01.01","repository":"yt-dlp/yt-dlp"}}'"#,
        );
        let libraries = Libraries::new(fake, PathBuf::from("/ffmpeg"));
        let url = format!("https://www.youtube.com/watch?v={ID}");
        let video = fetch(
            &downloader(libraries, dir.path(), None).await.unwrap(),
            &url,
        )
        .await
        .unwrap();
        assert_eq!(
            (video.id.as_str(), video.title.as_str()),
            (ID, "Fake Title")
        );

        let failing = script(dir.path(), "fail", "echo boom >&2; exit 1");
        let libraries = Libraries::new(failing, PathBuf::from("/ffmpeg"));
        let failing = downloader(libraries, dir.path(), None).await.unwrap();
        assert!(fetch(&failing, &url).await.is_err());
    }

    #[tokio::test]
    async fn failed_download_removes_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let failing = script(dir.path(), "fail", "exit 3");
        let libraries = Libraries::new(failing, PathBuf::from("/ffmpeg"));
        let result = download(libraries, "u", &cache, None, |_, _| {}).await;
        assert!(result.is_err());
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
    }

    /// `ENJOY_YT_DLP=/path/to/yt-dlp ENJOY_FFMPEG=/path/to/ffmpeg cargo test live_ -- --ignored`
    #[tokio::test]
    #[ignore = "needs the network, a yt-dlp and an ffmpeg"]
    async fn live_info_and_download_of_a_short_video() {
        let dir = tempfile::tempdir().unwrap();
        let libraries = Libraries::new(binaries::yt_dlp().unwrap(), binaries::ffmpeg().unwrap());
        let url = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
        let video = fetch(
            &downloader(libraries.clone(), dir.path(), None)
                .await
                .unwrap(),
            url,
        )
        .await
        .unwrap();
        assert_eq!(video.id, "jNQXAC9IVRw");
        println!("title: {}, duration: {:?}", video.title, video.duration);
        let (file, title) = download(libraries, url, dir.path(), None, |p, s| {
            println!("{p:.0}% {s}")
        })
        .await
        .unwrap();
        assert_eq!(title, video.title);
        println!(
            "{} bytes at {}",
            std::fs::metadata(&file).unwrap().len(),
            file.display()
        );
    }
}
