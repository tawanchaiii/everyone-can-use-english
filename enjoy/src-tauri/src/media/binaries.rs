//! Where the ffmpeg and ffprobe executables come from (ADR-014).

use std::env;
use std::path::PathBuf;

/// `ENJOY_FFMPEG`, then a sidecar next to the executable, then (debug builds) the binary
/// `scripts/build-ffmpeg.sh` wrote (ADR-025), the same one the bundle ships, and last the
/// `ffmpeg-static` binary of the Electron app so a checkout without the build still runs.
pub fn ffmpeg() -> Result<PathBuf, String> {
    locate(
        "ENJOY_FFMPEG",
        "ffmpeg",
        &[
            ".ffmpeg-build/out/ffmpeg",
            "node_modules/ffmpeg-static/ffmpeg",
        ],
    )
}

pub fn ffprobe() -> Result<PathBuf, String> {
    locate(
        "ENJOY_FFPROBE",
        "ffprobe",
        &[
            ".ffmpeg-build/out/ffprobe",
            "node_modules/@andrkrn/ffprobe-static/ffprobe",
        ],
    )
}

/// `ENJOY_YT_DLP`, then a sidecar. The caller then searches `PATH`, then the managed
/// install (ADR-020).
pub fn yt_dlp() -> Result<PathBuf, String> {
    locate("ENJOY_YT_DLP", "yt-dlp", &[])
}

fn locate(variable: &str, name: &str, dev_paths: &[&str]) -> Result<PathBuf, String> {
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
    for dev_path in dev_paths {
        let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(format!("{dev_path}{}", env::consts::EXE_SUFFIX));
        if dev.is_file() {
            return Ok(dev);
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = dev_paths;
    Err(format!(
        "{name} was not found: set {variable} or place {file} next to the app"
    ))
}
