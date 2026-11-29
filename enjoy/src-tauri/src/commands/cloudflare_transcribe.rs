//! `cloudflareTranscribe` namespace (`src/main/cloudflare-transcribe/ipc.ts` and `config.ts`).
//! Inference goes through `learning-asr`; this namespace only manages the Worker config.
//!
//! `cloudflare-transcribe-config-get` is ported: base URL and whether a token is saved, never
//! the token. `cloudflare-transcribe-config-set` is not ported: it stores the token encrypted
//! with Electron `safeStorage` (Chromium's macOS format: AES-128-CBC under a key derived from
//! the "Safe Storage" Keychain item of the Electron app), and the Tauri app has no such item
//! of its own; writing a blob the Electron app cannot read, or reading its Keychain item,
//! needs its own decision (see `research/tauri-electron-apis.md`).

use crate::backend::Backend;
use crate::commands::user_settings;
use crate::ipc::{IpcResult, not_ported};
use serde_json::Value;

pub async fn handle(backend: &Backend, channel: &str, _args: &[Value]) -> Option<IpcResult> {
    Some(match channel {
        "cloudflare-transcribe-config-get" => match backend.connected().await {
            Ok(connected) => user_settings::cloudflare_transcribe_config(&connected).await,
            Err(error) => Err(error),
        },
        "cloudflare-transcribe-config-set" => Err(not_ported("cloudflare-transcribe-config-set")),
        _ => return None,
    })
}
