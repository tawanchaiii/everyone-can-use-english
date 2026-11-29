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
| LearningRuntime, `db.learning` | The learning studio bound to one profile connection: storage, jobs, asset store and protocol | `commands::learning::LearningRuntime`, held by `Connected::learning` |
| connectionId (learning) | The id of one database connection; the renderer sends it with every learning request and in asset URLs | `Connected::connection_id` |
| native generation | Provider work that writes lesson text, maps, images and narration (`native-generation.ts`) | trait `commands::learning::runtime::Generation` (W6.2 implements it) |
| waveform windows | audiowaveform's data: the minimum and maximum of every N samples of 8 kHz mono audio (N = 16); the renderer cache `peaks` holds them as min,max pairs | `media::audiowaveform::Waveform`, `media::waveform::generate` |
| pitch contour, `frequencies` | `extractFrequencies`: pitchfinder AMDF over 149-sample chunks, then `removeNoise`; `null` where unvoiced | `media::pitch::extract_frequencies` |
