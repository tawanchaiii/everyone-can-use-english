//! `audiowaveform` namespace of `src/preload.ts`. Electron registered no handler for it; the
//! renderer's waveform used `decodeAudioData` instead (ADR-024).

use crate::backend::Backend;
use crate::ipc::IpcResult;
use crate::media::{ffmpeg::Ffmpeg, paths::MediaPaths, pitch, waveform};
use serde_json::Value;

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if channel != "audiowaveform-generate" {
        return None;
    }
    let Some(file) = args.first().and_then(Value::as_str).map(str::to_owned) else {
        return Some(Err("audiowaveform-generate: file must be a string".into()));
    };
    let ffmpeg = match MediaPaths::from_backend(backend).and_then(Ffmpeg::new) {
        Ok(ffmpeg) => ffmpeg,
        Err(error) => return Some(Err(error)),
    };
    let work = move || {
        let pcm = ffmpeg.decode_pcm(&file, pitch::SAMPLE_RATE)?;
        Ok(waveform::generate(&pcm.samples))
    };
    Some(
        tauri::async_runtime::spawn_blocking(work)
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result),
    )
}
