# Glossary

Domain terms of the original, their meaning, and their Rust names. Add terms as units bring them.

| Term | Meaning | Rust name |
|---|---|---|
| EnjoyApp, `window.__ENJOY_APP__` | The bridge object the renderer calls for every backend action | TS bridge `src/renderer/platform/tauri-bridge.ts`; commands in `src-tauri/src/commands/<namespace>.rs` |
| namespace | A top-level key of the bridge (`audios`, `recordings`, ...) | One Rust module per namespace |
| channel | An IPC name such as `audios-find-all` | Tauri command `audios_find_all` (hyphens to underscores) |
| library | The user's folder of databases and media, `~/Documents/EnjoyLibrary/<user>` | `paths::library_path()` |
| userData | Electron's app data folder that holds `settings.json` | `paths::user_data_path()` |
| `enjoy://` | The custom protocol that serves library media to the renderer | `protocol::enjoy` |
| not ported | A bridge call whose Rust command does not exist yet | error string `not_ported:<namespace>.<method>` |
