//! Where the ffmpeg and ffprobe executables come from (ADR-014).

use std::env;
use std::path::PathBuf;

/// `ENJOY_FFMPEG`, then a sidecar next to the executable, then (debug builds) the
/// binary the Electron app ships from `node_modules`.
pub fn ffmpeg() -> Result<PathBuf, String> {
    locate(
        "ENJOY_FFMPEG",
        "ffmpeg",
        Some("node_modules/ffmpeg-static/ffmpeg"),
    )
}

pub fn ffprobe() -> Result<PathBuf, String> {
    locate(
        "ENJOY_FFPROBE",
        "ffprobe",
        Some("node_modules/@andrkrn/ffprobe-static/ffprobe"),
    )
}

/// `ENJOY_YT_DLP`, then a sidecar. Electron finds yt-dlp on `PATH` only, so the caller
/// searches there when this fails.
pub fn yt_dlp() -> Result<PathBuf, String> {
    locate("ENJOY_YT_DLP", "yt-dlp", None)
}

/// The youtubedr binary the Electron app ships under `lib/youtubedr/<arch>/<os>/`.
pub fn youtubedr() -> Result<PathBuf, String> {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "win32"
    } else {
        "linux"
    };
    let dev = format!("lib/youtubedr/{arch}/{os}/youtubedr");
    locate("ENJOY_YOUTUBEDR", "youtubedr", Some(&dev))
}

fn locate(variable: &str, name: &str, dev_path: Option<&str>) -> Result<PathBuf, String> {
    if let Some(path) = env::var_os(variable).filter(|value| !value.is_empty()) {
        return Ok(path.into());
    }
    let file = format!("{name}{}", env::consts::EXE_SUFFIX);
    let sidecar = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(&file)))
        .filter(|path| path.is_file());
    if let Some(path) = sidecar {
        return Ok(path);
    }
    #[cfg(debug_assertions)]
    if let Some(dev_path) = dev_path {
        let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(format!("{dev_path}{}", env::consts::EXE_SUFFIX));
        if dev.is_file() {
            return Ok(dev);
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = dev_path;
    Err(format!(
        "{name} was not found: set {variable} or place {file} next to the app"
    ))
}
