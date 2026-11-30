//! One entry point for every IPC channel of the Electron preload (`src/preload.ts`).
//! Channel names stay exactly as Electron's `ipcMain.handle` registered them, so the
//! renderer and preload do not change. Each ported namespace claims its channels in
//! [`dispatch`]; everything else answers `not_ported:<channel>` (ADR-003).

use crate::backend::Backend;
use crate::commands;
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager};

pub type IpcResult = Result<Value, String>;

#[tauri::command]
pub async fn ipc_invoke(app: AppHandle, channel: String, args: Vec<Value>) -> IpcResult {
    dispatch(&app, &channel, &args).await
}

async fn dispatch(app: &AppHandle, channel: &str, args: &[Value]) -> IpcResult {
    if cfg!(debug_assertions) && channel == "smoke-report" {
        crate::smoke::report(args);
        return Ok(Value::Null);
    }
    if let Some(result) = commands::app::handle(app, channel, args).await {
        return result;
    }
    if let Some(result) = commands::window::handle(app, channel, args).await {
        return result;
    }
    if let Some(result) = commands::views::handle(app, channel, args).await {
        return result;
    }
    let backend = app.state::<Backend>();
    dispatch_backend(&backend, channel, args)
        .await
        .unwrap_or_else(|| {
            if cfg!(debug_assertions) {
                // The list of channels the renderer still needs, in call order, while porting.
                eprintln!("[ipc] not ported: {channel}");
            }
            Err(not_ported(channel))
        })
}

/// Every namespace that needs only the backend state, not the window. Replay
/// tests call this directly against recorded Electron results (ADR-011).
pub async fn dispatch_backend(
    backend: &Backend,
    channel: &str,
    args: &[Value],
) -> Option<IpcResult> {
    if let Some(result) = commands::app_settings::handle(backend, channel, args)
        .or_else(|| commands::system::handle(backend, channel, args))
        .or_else(|| commands::waveforms::handle(backend, channel, args))
    {
        return Some(result);
    }
    if let Some(result) = commands::app_settings::handle_async(backend, channel, args).await {
        return Some(result);
    }
    // One async namespace per line: each `handle` answers only its own channels.
    // Keep this a flat list so parallel ports merge by adding lines.
    macro_rules! route {
        ($($module:ident,)*) => {
            $(
                if let Some(result) = commands::$module::handle(backend, channel, args).await {
                    return Some(result);
                }
            )*
        };
    }
    route!(
        app_data,
        media_access,
        db,
        documents,
        conversations,
        messages,
        user_settings,
        cache_objects,
        transcriptions,
        segments,
        notes,
        chats,
        chat_agents,
        chat_members,
        chat_messages,
        audios,
        videos,
        collections,
        ffmpeg,
        audiowaveform,
        echogarden,
        local_study,
        translation_engine,
        learning_asr,
        local_ai_status,
        cloudflare_transcribe,
        recordings,
        pronunciation_assessments,
        speeches,
        downloads,
        acp,
        learning,
    );
    if let Some(result) = commands::dict::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::mdict::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::decompress::handle(backend, channel, args).await {
        return Some(result);
    }
    if let Some(result) = commands::bilingual::handle(backend, channel, args).await {
        return Some(result);
    }
    None
}

pub fn not_ported(channel: &str) -> String {
    format!("not_ported:{channel}")
}

/// Serialize a handler's result the way Electron's structured clone would hand it over.
pub fn json(value: impl Serialize) -> IpcResult {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod coverage {
    //! Which Electron IPC channels reach a Rust handler (rust-anything's fallback rate).
    //! `rust/app-cases/unported-channels.txt` lists the ones that still answer
    //! `not_ported`; the test fails when a listed channel becomes routed (shrink the
    //! list) or a routed one stops being routed (a regression, e.g. a bad merge).

    use super::*;
    use crate::settings::SettingsStore;
    use std::collections::BTreeSet;
    use std::path::Path;

    fn quoted_after(text: &str, marker: &str) -> BTreeSet<String> {
        text.split(marker)
            .skip(1)
            .filter_map(|rest| {
                let rest = rest.trim_start();
                let quote = rest
                    .chars()
                    .next()
                    .filter(|c| *c == '"' || *c == '\'' || *c == '`')?;
                rest[1..].split(quote).next().map(str::to_string)
            })
            .collect()
    }

    /// Channels the preload invokes that the Electron main process actually handles.
    fn electron_channels(root: &Path) -> BTreeSet<String> {
        let preload = std::fs::read_to_string(root.join("src/preload.ts")).unwrap();
        let invoked = quoted_after(&preload, "ipcRenderer.invoke(");
        let mut handled = BTreeSet::new();
        let mut stack = vec![root.join("src/main"), root.join("src/main.ts")];
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                stack.extend(
                    std::fs::read_dir(&path)
                        .unwrap()
                        .map(|entry| entry.unwrap().path()),
                );
            } else if path.extension().is_some_and(|ext| ext == "ts") {
                let text = std::fs::read_to_string(&path).unwrap();
                handled.extend(quoted_after(&text, "ipcMain.handle("));
                handled.extend(quoted_after(&text, "ipcMain.handle(\n"));
            }
        }
        invoked.intersection(&handled).cloned().collect()
    }

    /// Channels answered by the window-level handlers, read from their match arms.
    fn window_channels(root: &Path) -> BTreeSet<String> {
        [
            "src-tauri/src/commands/app.rs",
            "src-tauri/src/commands/window.rs",
            "src-tauri/src/commands/views.rs",
        ]
        .iter()
        .flat_map(|file| {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            text.lines()
                .filter_map(|line| {
                    line.trim_start()
                        .strip_prefix('"')?
                        .split_once("\" =>")
                        .map(|(name, _)| name.to_string())
                })
                .collect::<Vec<_>>()
        })
        .collect()
    }

    #[tokio::test]
    async fn every_routed_channel_stays_routed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let dir = tempfile::tempdir().unwrap();
        let backend = Backend::new(
            SettingsStore::new(dir.path()),
            dir.path().into(),
            Box::new(|_, _| {}),
        );
        let window = window_channels(&root);
        let mut unported = BTreeSet::new();
        for channel in electron_channels(&root) {
            if window.contains(&channel) {
                continue;
            }
            let routed = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                dispatch_backend(&backend, &channel, &[]),
            )
            .await
            .map_or(true, |result| result.is_some());
            if !routed {
                unported.insert(channel);
            }
        }
        let list = root.join("rust/app-cases/unported-channels.txt");
        if std::env::var_os("UPDATE_UNPORTED").is_some() {
            let header = "# Electron IPC channels the Rust backend does not answer yet. Regenerate with\n# UPDATE_UNPORTED=1 cargo test every_routed_channel_stays_routed\n";
            let body: String = unported
                .iter()
                .map(|channel| format!("{channel}\n"))
                .collect();
            std::fs::write(&list, format!("{header}{body}")).unwrap();
        }
        let expected: BTreeSet<String> = std::fs::read_to_string(&list)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
            .collect();
        let newly_routed: Vec<_> = expected.difference(&unported).collect();
        let regressed: Vec<_> = unported.difference(&expected).collect();
        assert!(
            newly_routed.is_empty() && regressed.is_empty(),
            "routing changed.\n  now routed (remove from {}): {newly_routed:?}\n  no longer routed: {regressed:?}",
            list.display()
        );
    }
}
