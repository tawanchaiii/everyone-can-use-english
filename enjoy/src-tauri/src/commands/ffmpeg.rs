//! `ffmpeg` namespace (`FfmpegWrapper.registerIpcHandlers` in `src/main/ffmpeg.ts`).
//! The `audiowaveform` namespace in `src/preload.ts` has no handler in the Electron main
//! process, so its channels stay `not_ported`, as Electron's "No handler registered".

use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use crate::media::{ffmpeg::Ffmpeg, paths::MediaPaths};
use serde_json::Value;

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let paths = || MediaPaths::from_backend(backend);
    Some(match channel {
        "ffmpeg-check-command" => {
            let ok = match paths().and_then(Ffmpeg::new) {
                Ok(ffmpeg) => blocking(move || ffmpeg.check_command())
                    .await
                    .unwrap_or(false),
                Err(_) => false,
            };
            json(ok)
        }
        "ffmpeg-transcode" => {
            let text = |index: usize| args.get(index).and_then(Value::as_str).map(str::to_owned);
            let Some(input) = text(0) else {
                return Some(Err("ffmpeg-transcode: input must be a string".into()));
            };
            let output = text(1);
            let options = args.get(2).and_then(Value::as_array).map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            });
            match paths().and_then(Ffmpeg::new) {
                Ok(ffmpeg) => blocking(move || {
                    ffmpeg.transcode(&input, output.as_deref(), options.as_deref())
                })
                .await
                .and_then(|result| result)
                .and_then(json),
                Err(error) => Err(error),
            }
        }
        _ => return None,
    })
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())
}
