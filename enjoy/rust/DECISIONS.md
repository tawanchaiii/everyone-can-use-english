# Decisions: Enjoy to Tauri and Rust

Source of truth for the port. Numbered in order, never renumbered. A changed decision gets a new ADR that supersedes the old one.

## ADR-001: Tauri 2 stable
Status: accepted (2026-11-29)
Context: crates.io on 2026-11-29 lists tauri 2.13.0 as the latest stable release and 3.0.0-alpha.6 as a pre-release. Rust 1.100.0 is installed.
Decision: Use tauri 2.13 and the matching official plugins. Do not use 3.0 alphas.
Consequences: Upgrading to Tauri 3 is a separate change after the port.

## ADR-002: Rust backend, React frontend, same renderer contract
Status: accepted (2026-11-29)
Context: The user asked to move "everything" to Rust, "mainly Tauri". In Tauri the frontend is a webview, so the React renderer (292 UI files) stays TypeScript. The renderer reaches the backend only through `window.__ENJOY_APP__` (42 namespaces in `src/preload.ts`). The user requires the UI to stay the same.
Decision: Rust replaces the Node main process (`src/main`, `src/main.ts`, `src/preload.ts`). A TypeScript bridge builds `window.__ENJOY_APP__` over Tauri `invoke` and events, with the same method names, arguments and results, so the renderer does not change.
Consequences: Code under `src/renderer`, and the parts of `src/lib`, `src/commands` and `src/constants` the renderer uses, stay TypeScript. LLM calls the renderer makes itself (`src/lib/chat-model.ts`) stay in the renderer.

## ADR-003: Feature by feature, no Node sidecar
Status: accepted (2026-11-29)
Context: User answer: "ทีละฟีเจอร์ ไม่มี Node". The Electron app on branch `feat/thai-localization` keeps working for daily use.
Decision: The Tauri app gains IPC domains one at a time. A bridge method whose Rust command does not exist yet rejects with `not_ported:<namespace>.<method>`. No Node process runs beside Tauri. Electron and Tauri entry points share the renderer until cut-over.
Consequences: The Tauri app is partly usable during the port. Cut-over deletes Electron, forge and the Node main process in one change.

## ADR-004: Features dropped, not ported
Status: accepted (2026-11-29)
Context: User answer: "whisper.cpp, Azure Speech SDK, พจนานุกรม อังกฤษ-เวียดนาม, Codex/Claude ที่ฝังมาในแอป".
Decision: Do not port whisper.cpp, the Azure Speech SDK providers (TTS, STT, pronunciation), the bundled en-vi/vi-en dictionaries, or the bundled Codex and Claude ACP agent binaries. Agent features stay and use agent CLIs installed on the machine.
Consequences: Azure-only code paths answer as "not configured" in Rust. The bilingual lookup returns no entries, which Thai learners already get today.

## ADR-005: Existing data keeps working
Status: accepted (2026-11-29)
Context: User answer: "ข้อมูลเดิมใช้ต่อได้". Data lives in the Electron userData folder (`settings.json`) and the library folder (`~/Documents/EnjoyLibrary/<user>/`: SQLite databases, media, recordings).
Decision: The Rust app reads and writes the same files in the same formats and folders: `settings.json` keys, SQLite schemas, file names, and `enjoy://` URLs stored in rows.
Consequences: No import step. Schema changes keep going through migrations both apps understand until cut-over.

## ADR-006: Turso for SQLite
Status: accepted (2026-11-29)
Context: User request: "sqlite ก็ขอให้ใช้ https://github.com/tursodatabase/turso นะ". `research/turso.md` measured turso 0.8.4 on copies of the real database: it opens the files, matches sqlite3 type affinity row for row, and supports every SQL feature the app uses. It does not compile on rustc 1.100.0.
Decision: Use the `turso` crate 0.8.4 as the only database layer. Pin `src-tauri/rust-toolchain.toml` to 1.99.0. Set a 5 s busy timeout on every connection, use one connection per task, and do not enable MVCC. Keep the `SequelizeMeta` table so existing files count as migrated, and write dates, booleans and JSON in the formats the rows already hold.
Consequences: Unpin the toolchain once a turso release builds on current stable. See ADR-012 for the file-format change.

## ADR-007: Same behavior first, then bug fixes in their own commits
Status: accepted (2026-11-29)
Context: User answers: "พฤติกรรมเหมือนเดิมทุกจุด" and "แก้บั๊กที่รู้แล้วไปพร้อมกัน".
Decision: Port each unit with its current behavior, bugs included. Fix each known bug in a separate commit after the unit passes its checks, and list the changed cases in that unit's `known-diffs.jsonl` where a recording exists.
Consequences: Known bugs to fix after their unit lands: re-creating a recording identical to a deleted one fails; a full reload sometimes lands on the profile chooser.

## ADR-008: macOS Apple Silicon first
Status: accepted (2026-11-29)
Context: User answer: "macOS Apple Silicon ก่อน".
Decision: Build, test and package for `aarch64-apple-darwin` only. Keep code portable, but do not test other targets yet.
Consequences: Windows and Linux packaging is a later change.

## ADR-009: Layout
Status: accepted (2026-11-29)
Decision: The Tauri app crate lives in `enjoy/src-tauri` (Tauri convention) and reuses the Vite renderer. Port documents (`MAP.md`, `DECISIONS.md`, `GLOSSARY.md`, `HANDOFF.md`, `RULES.md`, `research/`) live in `enjoy/rust/`. rust-anything unit crates, when a unit is a pure function worth recording, live in `enjoy/rust/<unit>`.
Consequences: `enjoy/package.json` gains `tauri:dev` and `tauri:build` scripts beside the Electron ones until cut-over.

## ADR-010: Checkpoints
Status: accepted (2026-11-29)
Context: The user expects the port to run to completion with little supervision.
Decision: Work continues unit by unit without waiting for approval. Each unit ends in one commit with its checks passing. A short report goes to the user at the end of each wave. Work pauses only for irreversible actions or decisions that belong to the user.
Consequences: `MAP.md` and `HANDOFF.md` are updated at each wave so a fresh session can continue.

## ADR-011: How a domain proves it works
Status: accepted (2026-11-29)
Context: rust-anything records CLIs, HTTP servers and pure functions. This app is a desktop app whose backend is an IPC surface, and most handlers do I/O.
Decision: Two kinds of proof. Pure-function units (parsers, scoring, policies) go through rust-anything `bridge`, `record`, `diff` and `gate`. IPC domains are proved by replay: the Electron app records `(channel, args, result)` pairs against a copy of a real library, and a Rust test runs the same calls against the Rust commands on another copy, comparing results after normalizing ids and timestamps. A domain also gets one check in the running Tauri app.
Consequences: Wave 1 builds the IPC recorder and replay harness before porting data handlers.

## ADR-012: One app per profile at a time, backup before the first Rust open
Status: accepted (2026-11-29)
Context: `research/turso.md` section 1: opening a database read-write with turso converts it from rollback journal to WAL, one way. sqlite3 (and so the Electron app) still opens the converted file, but turso's COMPAT.md does not support another process writing the same file at the same time.
Decision: The Tauri app takes a `VACUUM INTO` backup of each database before it first opens it read-write, next to the existing migration backups. The Electron and Tauri apps must not have the same profile open at once; the Tauri app refuses to connect while the Electron app holds the database.
Consequences: Users switching between the two apps during the port close one before opening the other. Backups of a profile include the `-wal` and `-shm` files.

## ADR-013: Migrations are not ported
Status: accepted (2026-11-29)
Context: The Electron app runs 21 Umzug migrations written against Sequelize's QueryInterface. Every database this fork has in use already carries all 21 in `SequelizeMeta`.
Decision: The Rust app creates a new database from `src-tauri/src/db/schema.sql` (the final schema, dumped from a migrated database) and records all 21 names. An existing database with pending migrations is refused with a message to open it once in the Electron app.
Consequences: A schema change after this point needs a Rust migration and a matching Electron migration until cut-over.

## ADR-014: How ffmpeg and ffprobe ship
Status: accepted (2026-11-29)
Context: Electron runs the `ffmpeg-static` (ffmpeg 6.0) and `@andrkrn/ffprobe-static` binaries from `node_modules`, unpacked from the asar. `media::ffmpeg` runs both as child processes. Tauri `bundle.externalBin` makes `tauri-build` fail when `binaries/<name>-<target-triple>` is missing, so wiring it now would break `cargo test` and the dev build for every checkout that has not copied the binaries.
Decision: `media::binaries` resolves each binary in this order: env `ENJOY_FFMPEG` / `ENJOY_FFPROBE`, a file named `ffmpeg` / `ffprobe` next to the executable (where Tauri puts `externalBin` sidecars), then, in debug builds only, the `node_modules` binary. `bundle.externalBin` is not set yet; W7.1 copies the two binaries to `src-tauri/binaries/<name>-aarch64-apple-darwin` and adds `externalBin` with the packaging.
Consequences: Dev builds and tests work from a checkout with `yarn install`. A release build without the sidecar answers "ffmpeg was not found". `prepareForWhisper` is not ported: its only reason was whisper.cpp (ADR-004) and nothing else calls it. The `audiowaveform` bridge namespace has no handler in the Electron main process, so its channels stay `not_ported`.

## ADR-015: MDX and MDD reader ported from js-mdict
Status: accepted (2026-11-29)
Context: crates.io on 2026-11-29: `mdict-rs` 0.1.4 (AGPL-3.0-only, 654 downloads, published 2026-04, docs.rs/mdict-rs), `mdict` 0.1.8 (GPL-2.0-only, 12k downloads, last release 2024-01), `mdict-parser` 0.1.1 (MIT, 2023-02, 3k downloads), `mdx` 0.0.4 (MIT, 2021-01). None is mature, and the two newest carry copyleft licences while this project is MIT. Only licence and release metadata were checked, not the code of the MIT ones. Electron answers with `@divisey/js-mdict` 5.0.0, whose behaviour is not what a spec reader gives: linear key scan with stripped keys (case sensitive, the key list is never sorted because the sort function is missing), first duplicate wins, `Encrypted=1` refused, `Encrypted=2` key info decrypted, TextDecoder semantics (BOM dropped).
Decision: `src-tauri/src/mdict` ports the parts `src/main/mdict.ts` uses: header, key index, record blocks (stored, zlib through `flate2`, LZO1X written for this), RIPEMD-128 key-info decryption (`ripemd`), `StyleSheet` substitution, and the lookup and locate key matching. Encodings come from `encoding_rs`. `scripts/mdict-record.mjs` writes MDX 2.0 and 1.2, UTF-8 and UTF-16, stored, zlib and LZO blocks, `Encrypted=2` and a StyleSheet, records js-mdict's answers, and Rust tests compare them.
Consequences: The LZO fixtures hold literal-only LZO streams, since no LZO compressor was available; the match paths of the decoder are covered by two hand-built vectors, not by a real dictionary. No `.mdx` exists on this machine, so a real-file comparison is open. `mdict-import` returns the source path as `mdx`, as Electron does, so lookups keep reading the original file. Gone: js-mdict's per-call full re-parse (the reader is cached by path, mtime and size) and its unbounded `@@@LINK=` recursion (error after 1000 links).


## ADR-016: The embedded browser of `view-load` is a child webview (Tauri `unstable`)
Status: accepted (2026-11-29)
Context: `research/tauri-electron-apis.md` section 3. `view-load` shows a page inside the main window at bounds the renderer sends (`view-resize`, `-hide`, `-show` follow window layout and title-bar menus). Tauri's child webviews (`Window::add_child`) exist only behind the crate feature `unstable`. The stable alternative is a separate visible window placed over the main window, which would need its own move, resize, focus and z-order tracking.
Decision: enable `tauri/unstable` and implement `view-*` as one child webview labelled `enjoy-view` (`commands/views.rs`). Scraping (`view-scrape` and the TED, Audible and YouTube providers) uses a hidden top-level `WebviewWindow` that is closed after one read of `document.documentElement.innerHTML`, which is stable API. Neither kind of window is in a capability file, so pages loaded there cannot call the IPC bridge.
Consequences: `unstable` APIs can break in a minor release, so `Cargo.lock` pins tauri 2.13 and an upgrade re-checks `commands/views.rs` (only `add_child`, `WebviewBuilder`, `set_bounds`, `hide`, `show`, `close` are used). Tauri reports no load failures and no separate redirect event: `did-fail-load` becomes a 30 s timeout ("Request timed out"), and `will-redirect` is any navigation before the first page finished loading, `will-navigate` any later one (refused unless `navigatable`). A second `view-load` replaces the view, where Electron stacked views and resized the first. The providers' Chromium error codes (`ERR_INTERNET_DISCONNECTED`) cannot occur; an unreachable page is the same timeout and answers an empty page. Checked on this machine by a throwaway run of the debug app: the hidden window read a local page and ran a script, the child webview loaded it and sent the events, and resize, hide, show and remove succeeded. The pixel placement of the child webview was not looked at.

## ADR-017: How eSpeak-ng ships for word alignment
Status: accepted (2026-11-29)
Context: The echogarden port (`src-tauri/src/alignment`, W5.1) synthesizes its reference speech with eSpeak-ng through the C API, because only the library gives the mark and phoneme events the timeline needs; the `espeak-ng` CLI does not. Echogarden ran its own WASM build (`@echogarden/espeak-ng-emscripten` 0.3.3, eSpeak-ng 1.52). The Homebrew library on this machine is 1.52.0 and gives identical output on every recorded clip. eSpeak carries synthesis state (wave phase, pitch flutter) from one utterance into the next. That moves word times by up to about 10 ms and then shifts the DTW path, so a result depends on what was synthesized before it. eSpeak-ng is GPL-3.0, like echogarden.
Decision: Open the library at run time with `libloading` instead of linking it, so a checkout without eSpeak still builds and tests everything else. Look for it in this order: `ENJOY_ESPEAK_NG_LIB`, `libespeak-ng.1.dylib` next to the executable, `../Frameworks/libespeak-ng.1.dylib`, then, in debug builds only, `/opt/homebrew/lib` and `/usr/local/lib`. Take the data from `ENJOY_ESPEAK_NG_DATA` (the folder holding `espeak-ng-data`), else from `../Resources/espeak-ng-data` when the bundle has it, else from the library's compiled-in default (Homebrew's share folder in dev). Load a fresh library instance for every alignment, behind one lock, so each alignment starts from the state echogarden's first synthesis after launch sees. The recorder records each case in a fresh Node process for the same reason.
Consequences: Dev builds work after `brew install espeak-ng`; the alignment tests need it. A release build without the library answers "eSpeak-ng was not found". W7.1 must bundle `libespeak-ng.1.dylib` into `Contents/Frameworks` (install name rewritten to `@rpath`; its `libpcaudio` dependency bundled too or removed, since synchronous output never plays audio) and `espeak-ng-data` into `Contents/Resources` (about 20 MB for all voices; the English voices and `en_dict` are enough for English), then sign both. Resolve the repository license inconsistency (`LICENSE` GPL-3.0, `enjoy/package.json` MIT) before shipping binaries.

## ADR-019: The project licence is GPL-3.0
Status: accepted (2026-11-29)
Context: ADR-015 excluded `mdict-rs` and `mdict` because "this project is MIT". That premise came from `enjoy/package.json`. The `LICENSE` file at the repository root is GPL-3.0, and the shipped Electron app already bundles echogarden (GPL-3.0), so the project could not be MIT in practice.
Decision: The project licence is GPL-3.0 per the root `LICENSE`. The `"license": "MIT"` field of `enjoy/package.json` is stale and is left for the owner to correct. Crates under GPL-3.0 or a more permissive licence are allowed. GPL-2.0-only and AGPL stay excluded, as in ADR-015: GPL-2.0-only cannot be combined with GPL-3.0, and AGPL adds network-use terms the project did not accept.
Consequences: The `yt-dlp` crate (GPL-3.0-only) is allowed (ADR-018). ADR-015's choice of porting js-mdict stands for its other reasons (maturity, behaviour parity), not for the licence.

## ADR-020: YouTube downloads use the `yt-dlp` crate, not youtubedr
Status: accepted (2026-11-29); supersedes the youtubedr part of ADR-014
Context: The user asked for the boul2gom `yt-dlp` crate (2.10.0, GPL-3.0-only, allowed by ADR-019) in place of youtubedr, which breaks against current YouTube endpoints. The crate wraps a yt-dlp executable: `Libraries::new(yt_dlp, ffmpeg)` takes existing binaries, `fetch_video_infos` runs `yt-dlp` for the JSON, and the crate downloads the selected video and audio streams with reqwest and merges them with ffmpeg. Installing yt-dlp or ffmpeg is opt-in (`LibraryInstaller`). It compiles with tauri 2.13 on toolchain 1.99.0.
Decision: `commands/youtube.rs` fetches the info, then downloads H.264 up to 720p and the best AAC into `<cache>/youtube-<uuid>/video.mp4`, and reports progress as `download-on-state`. The retired-host check (`youtube-subprocess`, `download`) runs on the URL and (`proxy`) on the saved proxy and the proxy variables of the environment before anything starts; the saved proxy goes to the crate as its proxy config. ffmpeg is ours (`media::binaries::ffmpeg`, ADR-014). The yt-dlp binary is resolved in this order: env `ENJOY_YT_DLP` or a sidecar named `yt-dlp` next to the executable, a system install on `PATH` (plus the Homebrew directories on macOS), then the crate's managed copy at `<app data>/bin/yt-dlp`, downloaded from the yt-dlp GitHub releases on first use. youtubedr is gone from `binaries.rs`, the prepare script and `externalBin`. `lib/youtubedr` and the Electron code are untouched.
Consequences: Offline with no system or sidecar yt-dlp and no earlier managed copy, a YouTube link answers "yt-dlp was not found and could not be installed: ...". Once the managed copy exists, only the video streams need the network. A release bundle ships ffmpeg and ffprobe as sidecars (ADR-014) and nothing for YouTube: the managed copy is fetched on first use, so a user who needs YouTube offline from day one must install yt-dlp or the packager adds a `yt-dlp` sidecar later. The managed copy is never updated; when YouTube changes and it breaks, deleting `<app data>/bin/yt-dlp` fetches the latest. The crate starts yt-dlp with the full process environment, where the Electron code cut it to PATH, proxy and certificate keys. yt-dlp may need a JavaScript runtime for some videos (`docs/youtube-downloads.md`). The crate decides format choice (`VideoQuality::Medium`, AVC1, AAC), so it is close to, not identical to, the old `--format` string.

## ADR-021: Repair DTW word ranges instead of the whisper fallback
Status: accepted (2026-11-29), chosen by the user ("ซ่อมใน Rust เอง")
Context: The Rust alignment matches echogarden's DTW within 0.001 ms, but on 6 of 7 recorded clips the DTW words fail the study checks (a zero-length word, or the last word ending past its block). Electron then retried with echogarden's whisper engine, which the Rust port does not have (ADR-004).
Decision: When a block's DTW words fail the checks, `alignment::study::repair_word_ranges` clamps each word into the block, makes the words monotonic, and gives a zero-length word 20 ms from a neighbour that can spare it; the result is checked again. The answer's `validation.repairedAlignmentWindows` counts the repaired blocks. This is an intended difference from Electron (ADR-007).
Consequences: 6 of the 7 clips now give a study timeline (5 repaired). A transcript whose words echogarden itself rewrites (kokoro-numbers: "$5 million") still answers `asr_review_required`, because the text check fails before timing matters.

## ADR-022: Tauri is the primary app
Status: accepted (2026-11-30), user request "ใช้ Tauri เป็นหลัก"
Context: 189 of 190 Electron IPC channels answer in Rust (only print-as-pdf is left), the release bundle runs on a copy of the real library, and a smoke run over 13 routes shows no errors.
Decision: `yarn start`, `dev`, `package`, `make` and `test` run the Tauri app; the Electron commands move to `electron:start`, `electron:dev`, `electron:package`, `electron:make`, `electron:publish` and `electron:test`. The Electron code (`src/main`, forge config, Electron dependencies) stays as the reference and as the recorder's subject until the user asks to delete it. Supersedes the part of ADR-003 that kept Electron as the daily app.
Consequences: The root `enjoy:start`, `enjoy:make` and `enjoy:package` scripts, and the CI workflows that call them, now build the Tauri app; CI targets other than macOS arm64 are untested (ADR-008).

## ADR-023: OpenCode gets the Enjoy MCP server through its config with Code Mode off

Context: OpenCode 2.4.2 turns every ACP `session/new` `mcpServers` entry into a remote MCP config without `codemode`, which defaults to true, so our tools are reachable only through the built-in `execute` tool. The deny-by-default policy (ADR-004) refuses `execute`, because its VM can also reach MCP servers the user configured in OpenCode, and a live generation failed with `native_foreign_tools`. The user chose to turn Code Mode off and call the tools directly. OpenCode's MCP config has a per-server `codemode: false`; the ACP path has no way to set it.
Decision: For `opencode` (`AgentSpec::mcp_via_config`) the session sends no `mcpServers`; `acp::agents::opencode_config_env` sets `OPENCODE_CONFIG_CONTENT` on the child only, declaring the session's server (`enjoy_learning_<uuid>`, URL, bearer header) as `remote` with `codemode: false` and `oauth: false`. The user's own OpenCode config is not touched. OpenCode then reports direct calls as `name` = `title` = `<server>_<tool with . as _>` (for example `enjoy_learning_<uuid>_enjoy_submit_lesson_draft`) with an empty `rawInput`. `policy::tool_identity` accepts that form as a claim only when `name` and `title` both equal our session's server prefix plus one of the six `enjoy.*` tools; every other name, `execute` included, still ends the session. Codex, Claude and Gemini are unchanged. The `submit_lesson_draft` and `submit_mindmap` tool definitions now carry the contract JSON Schemas (the files `azure.rs` uses), as Electron's Zod schemas did; with a bare `{"type":"object"}` payload the model guessed the shape and the draft was rejected as `schema_invalid`.
Consequences: Live run 2026-11-30 (`ENJOY_LIVE_WAIT=1 cargo test live_opencode -- --ignored`): job completed in about 240 s, revision `ready`, no permission request for the direct calls. The child's environment holds the MCP bearer token (same user, per-session grant). Servers the user configured in OpenCode keep their own Code Mode `execute` tool; a call to it is still denied. A later OpenCode that renames direct tools breaks the policy match and fails closed with `native_foreign_tools`.

## ADR-024: The media waveform is built in Rust with a port of audiowaveform
Status: accepted (2026-11-30), user chose a Rust port over bundling the C++ binary
Context: The renderer fetched the whole media file, ran `decodeAudioData` at 8 kHz and cached every sample plus `extractFrequencies` as `<md5>.waveform.json`: 43-46 MB and 2.75 s over IPC for a 4.5 minute video, and WebKit cut that video's AAC track 15.4 s short (255.431 s, ffprobe says 270.877 s).
Decision: `media::audiowaveform` ports audiowaveform 1.11.1 (GPL-3.0, allowed by ADR-019): min and max per window, 8 and 16 bit, `.dat` v1 header and JSON text, byte-equal on 10 cases recorded from the real CLI (`scripts/waveform-record.mjs`). `media::pitch` ports `extractFrequencies` bit for bit (`scripts/frequencies-record.mjs`). `Ffmpeg::decode_pcm` decodes channel 0 to 8 kHz s16 (the old `getChannelData(0)`), and `audiowaveform-generate` returns `{version: 2, sampleRate, samplesPerPixel: 16, duration, peaks, frequencies}`. `peaks` is min,max pairs as 16-bit ints. WaveSurfer keeps its options and gets one value per window, the larger of |min| and |max| over 32768, because it draws a bar from the largest |sample| it covers. Mono only and no amplitude scale, since the app needs neither.
Intended differences from Electron (ADR-007): (1) decoding with ffmpeg fixes the short WebKit decode (duration 270.876 s); its resampler differs from Chromium's, so window peaks are about 2.3% taller (RMS) and clip at full scale. (2) The cache is 16 samples per window, not every sample: 1.46 MB instead of 46.2 MB, small enough to cross IPC in about 0.2 s. 16 keeps a window finer than a 3 px bar at the 4x zoom (40 samples per bar); a bar edge inside a window moves that window's peak to one bar. (3) A cache without `version` is regenerated, not converted. Recordings and speeches still decode their own small files in WaveSurfer and use the JS `extractFrequencies`.
Consequences: Pixel check in the app (9 views at 0.25x, 1x and 4x zoom, WaveSurfer canvases, old Electron data against new): bars differ by 1-2 px in height from the decoder, and from window quantization in 3-8% of bar columns at 0.25x and 1x (window peaks alone) and 20-25% at 4x. Raise `SAMPLES_PER_PIXEL` resolution (8 halves the quantization, doubles the cache) if that shows.
