//! `system-preferences-media-access` (`src/main/window.ts`): macOS microphone and camera
//! permission through `AVCaptureDevice`, the same calls Electron's `systemPreferences` makes.

use crate::backend::Backend;
use crate::ipc::{IpcResult, json};
use serde_json::Value;

pub async fn handle(_backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "system-preferences-media-access" => match args.first().and_then(Value::as_str) {
            Some("microphone") => platform::access(false).await.and_then(json),
            Some("camera") => platform::access(true).await.and_then(json),
            _ => Err("Invalid media type".to_string()),
        },
        _ => return None,
    })
}

#[cfg(target_os = "macos")]
mod platform {
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_av_foundation::{
        AVAuthorizationStatus, AVCaptureDevice, AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo,
    };
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    fn media_type(camera: bool) -> Result<&'static AVMediaType, String> {
        // SAFETY: the media type constants are AVFoundation globals, valid for the process.
        unsafe {
            if camera {
                AVMediaTypeVideo
            } else {
                AVMediaTypeAudio
            }
        }
        .ok_or_else(|| "AVFoundation media type is unavailable".to_string())
    }

    pub fn status(camera: bool) -> Result<AVAuthorizationStatus, String> {
        // SAFETY: audio and video are the two media types the call accepts.
        Ok(unsafe { AVCaptureDevice::authorizationStatusForMediaType(media_type(camera)?) })
    }

    /// Shows the system prompt; the receiver gets the answer. The block is not held across
    /// an await, because it is not `Send`.
    fn prompt(camera: bool) -> Result<oneshot::Receiver<bool>, String> {
        let media = media_type(camera)?;
        let (sender, receiver) = oneshot::channel();
        let sender = Mutex::new(Some(sender));
        let handler = RcBlock::new(move |granted: Bool| {
            if let Some(sender) = sender.lock().ok().and_then(|mut slot| slot.take()) {
                let _ = sender.send(granted.as_bool());
            }
        });
        // SAFETY: AVFoundation copies the handler block and may run it on any queue.
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &handler) };
        Ok(receiver)
    }

    /// Granted: true. Not asked yet: show the system prompt and wait for the answer.
    /// Denied or restricted: false without a prompt, as `askForMediaAccess` does.
    pub async fn access(camera: bool) -> Result<bool, String> {
        let current = status(camera)?;
        if current == AVAuthorizationStatus::Authorized {
            return Ok(true);
        }
        if current != AVAuthorizationStatus::NotDetermined {
            return Ok(false);
        }
        prompt(camera)?
            .await
            .map_err(|_| "The permission prompt was dismissed".to_string())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reading_the_status_does_not_prompt() {
            // Whatever the machine's setting is, AVFoundation links and answers.
            assert!(status(false).is_ok());
            assert!(status(true).is_ok());
        }
    }
}

/// Other platforms: not a target yet (ADR-008); Electron answers `true` on Linux.
#[cfg(not(target_os = "macos"))]
mod platform {
    pub async fn access(_camera: bool) -> Result<bool, String> {
        Ok(true)
    }
}
