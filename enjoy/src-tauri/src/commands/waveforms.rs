//! `waveforms` namespace (`Waveform.registerIpcHandlers` in `src/main/waveform.ts`).

use crate::backend::Backend;
use crate::ipc::IpcResult;
use crate::media::waveform;
use serde_json::Value;

pub fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    let id = args.first().and_then(Value::as_str).unwrap_or_default();
    Some(match channel {
        "waveforms-find" => backend
            .library_path()
            .and_then(|library| waveform::find(&library, id)),
        "waveforms-save" => backend.library_path().and_then(|library| {
            waveform::save(&library, id, args.get(1).unwrap_or(&Value::Null)).map(|()| Value::Null)
        }),
        _ => return None,
    })
}
