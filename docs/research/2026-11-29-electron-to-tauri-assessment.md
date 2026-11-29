# Electron to Tauri v2 assessment for `enjoy/`

Date: 2026-11-29. Read-only code review of branch `feat/thai-localization`; no build was run.
**V** = verified in code or by count. **I** = inferred.

## Verdict

Tauri is not worth it for this app now. Electron is a small share of what the app ships; the main process is 29.8k lines of Node built on Node-only libraries, and the fork's network-isolation guarantees and macOS e2e suite depend on Chromium. Recommended: **option C**, stay on Electron and slim the bundle, while adding a transport seam so a Tauri + Node sidecar (option B) stays cheap later.

## 1. Main-process surface

- **IPC (V):** 202 registrations (201 `ipcMain.handle`, 1 `ipcMain.on`) in 36 files, 187 distinct literal channels; 35 `webContents.send` push sites.
- By domain: DB CRUD ~110 (`src/main/db/handlers/*`, 2,819 lines); window/app/view/shell/dialog 39 (`window.ts`); media tools 21 (echogarden, downloader, ffmpeg, waveform); dictionaries 10; settings 6; providers 6; learning/ASR/Cloudflare/ACP 9.
- **Preload (V):** `src/preload.ts`, 818 lines, `contextBridge.exposeInMainWorld("__ENJOY_APP__")`, 41 namespaces, a pure RPC wrapper. This is the main enabler for any migration.
- **Electron APIs (V):** `BrowserWindow` (24 hits), `WebContentsView` for embedded browsing and scraping with `executeJavaScript`, a hidden window running YAMNet via LiteRT WASM, privileged `enjoy://` protocol with HTTP Range/206 (`library-file-response.ts`), `session.webRequest` network policy, `setProxy`, permission handlers, `safeStorage` (13 calls), Squirrel `autoUpdater`, `systemPreferences.askForMediaAccess`, `Menu`, `dialog`, `shell`, electron fuses, `SharedArrayBuffer` switch.

## 2. Node and native dependencies

| Dependency | Role | Tauri option |
|---|---|---|
| sequelize + sqlite3 + umzug (9,961 lines, 21 migrations) | All persistence | Rust rewrite, or keep in a Node sidecar |
| ffmpeg-static, ffprobe-static, fluent-ffmpeg | Concat, transcode, probe | `externalBin` sidecar, easy |
| echogarden (+ onnxruntime-node 212 MB) | Recognize/align | No Rust equivalent; must stay in Node |
| whisper.cpp binary | Local ASR | Binary sidecar |
| YAMNet (LiteRT WASM) | Music/speech classifier | Hidden webview |
| Azure Speech SDK | TTS, STT, pronunciation | No official Rust SDK (I); stay in Node |
| yt-dlp, youtubedr | Downloads | Sidecar binaries |
| mdict, dictionary sqlite (128 MB) | Lookup | Rust possible, Node simpler |
| langchain, openai, axios | LLM calls | Stay in Node |
| ACP SDK + bundled Codex/Claude (275 + 190 MB) | Agents | Stay in Node |

## 3. Renderer coupling

- 409 `EnjoyApp.*` call sites in 122 of 344 files (V); no Node APIs in the renderer (V).
- Breaks on WKWebView: the `webRequest` network policy (no equivalent; `e2e/no-enjoy-network.spec.ts` relies on it), `WebContentsView` scraping (Tauri multiwebview is behind `unstable`, I), MediaRecorder webm/opus (WKWebView historically mp4 only, I), `enjoy://` on Windows becomes `http://enjoy.localhost`, SharedArrayBuffer needs COOP/COEP (I).
- Keys stored with Electron `safeStorage` could not be decrypted; users would re-enter them (I).

## 4. Size

| Area | Lines | Under option B |
|---|---|---|
| `src/main` | 29,751 | ~85% kept in a sidecar, ~2.5k rewritten |
| `main.ts` + `preload.ts` + glue | 1,192 | Rewritten |
| `src/renderer` | 51,683 | Unchanged if the shim keeps `__ENJOY_APP__` |
| `src/lib`, `commands`, `constants`, `utils`, `types` | 9,006 | Unchanged |

Payload (V, `du`): `electron/dist` 244 MB versus onnxruntime-node 212 MB, Codex 275 MB, Claude SDK 190 MB, dictionaries 128 MB, ffmpeg+ffprobe 88 MB, youtubedr 60 MB. A Node sidecar adds back ~60-110 MB (I); net saving under 25%.

## 5. Options

| | A: full Rust rewrite | B: Tauri + Node sidecar | C: stay on Electron, slim |
|---|---|---|---|
| Effort (I) | 45-75 person-weeks | 16-28 person-weeks | 2-5 person-weeks |
| Main risks | Rewriting echogarden, Azure, ACP, sequelize | Lost network policy, unstable multiwebview, WKWebView recording, signing a Node sidecar with native addons, safeStorage migration, no macOS e2e (tauri-driver is Linux/Windows) | Low |
| Gains | Smallest app and RAM | ~150-200 MB disk, less RAM | 0.5 GB+ by making agents and Vietnamese dictionaries optional |

## 6. Plan for C

1. **M1 baseline:** measure packaged size per component with `scripts/check-package-guard.mjs`, `check-distribution.mjs`, `check-packaged-app.mjs`.
2. **M2 slim:** drop bundled Codex/Claude in favour of discovered CLIs (`agents/native-discovery.ts`), download en-vi/vi-en dictionaries on demand, ship one platform's onnxruntime and one downloader. Done when `e2e/local-acp*.spec.ts`, `offline-dictionary.spec.ts`, `packaged-learning-asr-fallback.spec.ts` pass and size drops at least 30%.
3. **M3 seam:** route all 202 `ipcMain` registrations through one dispatcher table (precondition for B), then upgrade from Electron 34.

Equivalence baseline (V): 61 of 102 `scripts/check-*.mjs` import `src/main` into plain Node (only 9 mock electron) and would validate a sidecar unchanged; 37 Playwright specs use `_electron` and would need WebDriver rewrites, lost on macOS.

## Open questions

- Targets: macOS only, or Windows/Linux too?
- Is the complaint bundle size or RAM?
- Must the bundled agent binaries ship?

Unverified: packaged sizes, current WKWebView MediaRecorder codecs, how strictly the network specs rely on `webRequest`, and the Tauri capability claims (check the Tauri docs before deciding).
