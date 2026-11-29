//! Where the ffmpeg and ffprobe executables come from (ADR-014).

use std::env;
use std::path::PathBuf;

/// `ENJOY_FFMPEG`, then a sidecar next to the executable, then (debug builds) the
/// binary the Electron app ships from `node_modules`.
pub fn ffmpeg() -> Result<PathBuf, String> {
    locate("ENJOY_FFMPEG", "ffmpeg", "ffmpeg-static/ffmpeg")
}

pub fn ffprobe() -> Result<PathBuf, String> {
    locate(
        "ENJOY_FFPROBE",
        "ffprobe",
        "@andrkrn/ffprobe-static/ffprobe",
    )
}

fn locate(variable: &str, name: &str, dev_path: &str) -> Result<PathBuf, String> {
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
    {
        let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../node_modules")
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
