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

## ADR-025: ffmpeg and ffprobe 9.1 are built by us, with only what the app runs
Status: accepted (2026-11-30). The user approved a build of our own (ffmpeg.wasm was 25 times slower and browser only, Docker images are Linux only) and then chose the encoder: "ฝั่ง ffmpeg ใช้ h264_videotoolbox ได้เลยนะ เพราะเรา build บน apple silicon เป็นหลัก" (use h264_videotoolbox, we build mainly on Apple Silicon). Supersedes the binary source in ADR-014; its lookup order stands.
Context: The sidecars were ffmpeg 6.0 and ffprobe 6.0 from `ffmpeg-static` and `@andrkrn/ffprobe-static` (45.6 MB each, `--enable-gpl` with about 25 external libraries). `commands/segments.rs` also had its own `ffmpeg_binary()` that searched `CARGO_MANIFEST_DIR` (a path into the source checkout), so a release app on another machine could not crop a segment; it now calls `media::binaries::ffmpeg()`.
Decision: `scripts/build-ffmpeg.sh` (`yarn ffmpeg:build`) downloads ffmpeg 9.1, lame 3.100 and dav1d 1.5.1, checks pinned sha256 sums, and builds static for macOS arm64 with `--disable-everything --disable-autodetect --disable-network` and an explicit component list. It writes `enjoy/.ffmpeg-build/out/{ffmpeg,ffprobe}` (ignored by git). `prepare-tauri-binaries.mjs` bundles those two files; debug builds look there first, then fall back to `node_modules` so a checkout without the build still runs. `ffmpeg-static` stays in package.json for the Electron reference app. Dependencies are only `/usr/lib` (libSystem, libz) and the VideoToolbox, CoreMedia, CoreVideo, CoreFoundation and CoreServices frameworks.
Components, each from the argv the Rust code runs (`media/ffmpeg.rs`, `commands/{echogarden,learning_asr,learning/assets,segments,youtube}.rs`, `rust/app-cases/ffmpeg/args.jsonl`) or from the files the app takes in:
- protocols `file`, `pipe`, `fd`: every call passes `-protocol_whitelist file,pipe`, echogarden uses `-i -` (ffmpeg 9 opens `-` as `fd:`) and `-` output, learning ASR uses `pipe:0` and `pipe:1`.
- demuxers `mov` (mp4, m4a, mov), `matroska` (mkv, webm), `mp3`, `ogg`, `flac`, `wav`: the import list; the yt-dlp crate (ADR-020) downloads H.264 and AAC and merges with `-map 0:a -map 1:v -c:v copy -c:a copy|aac` into `video.mp4`, then rewrites metadata with `-c copy -map 0`. A webm or mkv download (VP9, AV1, Opus) is re-muxed to mp4 with the `aac` encoder.
- decoders `h264`, `hevc`, `vp8`, `vp9`, `libdav1d` (AV1; ffmpeg's own av1 decoder needs a hardware decoder), `aac`, `mp3float`, `opus`, `vorbis`, `flac`, `pcm_s16le`, `pcm_s24le`, `pcm_s32le`, `pcm_f32le`, `pcm_f64le`, `pcm_u8`, `mjpeg`, `png`: the formats above; the last two are for cover art inside mp3 and m4a files, because `compress_audio` to mp3 decodes the picture stream and writes it back as png (the per-format run covers an mp3 and an m4a with a picture).
- encoders `h264_videotoolbox` (compress video), `aac` (compress video, yt-dlp merge; the native encoder, the one ffmpeg already picked), `libmp3lame` (compress audio, `transcode`, crop: the app writes mp3), `pcm_s16le` (`convertToWav`, `ensureSampleRate`), `pcm_f32le` (echogarden, learning ASR), `png` and `mjpeg` (covers are `<md5>.jpg`, the mp3 muxer copies pictures as png).
- muxers `mp4`, `mp3`, `wav`, `image2`, `pcm_f32le` (`-f f32le`), `pcm_s16le` (`-f s16le`, the waveform's `decode_pcm`).
- filters `scale` and `split` (cover), `concat`, `pan` (`decode_pcm`), `aresample` (`-ar`, `-ac`), `trim` and `atrim` (output `-ss` and `-to`), `format`, `aformat`, `null`, `anull`, `buffer`, `buffersink`, `abuffer`, `abuffersink`, `asplit` (the graph plumbing ffmpeg inserts itself).
- parsers `h264`, `hevc`, `vp8`, `vp9`, `av1`, `aac`, `opus`, `vorbis`, `flac`, `mpegaudio`; bsfs `aac_adtstoasc`, `extract_extradata`.
Left out, so these fail with "not found" in the new build: lavfi and every other demuxer or decoder (avi, mpeg-ts, ac3, eac3, alac, wma, mpeg4 video, subtitles), libx264 and libx265, mp4 output without a video encoder choice (the mp4 muxer then defaults to `mpeg4`, which is not built, so `ffmpeg.crop` to `.mp4` fails; the app only crops to mp3), ffprobe on a picture file (no image demuxer), and `-preset`. Add a name to the list in the script when a new input or output is needed.
Licence: the binary has no `--enable-gpl`: ffmpeg 9.1 (LGPL 2.1 or later), lame (LGPL) and dav1d (BSD 2-clause). The libx264 plan would have made it GPL, which ADR-019 allows; VideoToolbox makes that unnecessary.
Measured, 2026-11-30, M-series Mac, ffmpeg 6.0 (old) against 9.1 (new):
- Size: ffmpeg 45,568,216 to 9,172,088 bytes, ffprobe 45,528,808 to 8,962,136 (about 5 times smaller each, 73 MB less in the bundle).
- Quality setting. `h264_videotoolbox` ignores `-crf` and `-preset`; on Apple Silicon `-q:v` (1 to 100) is constant quality. On the 270 s 1080p library video (itself a compressed copy), against libx264 `-crf 30 -preset superfast` (34.7 MB, SSIM 0.9957, VMAF 94.78; VMAF with n_subsample 10 from ffmpeg 6.0's libvmaf):

| `-q:v` | size | SSIM | VMAF |
|---|---|---|---|
| 35 | 27.2 MB | 0.9809 | 82.3 |
| 45 | 35.8 MB (+3%) | 0.9876 | 88.8 |
| 50 | 42.7 MB (+23%) | 0.9901 | 91.4 |
| 55 | 54.0 MB (+55%) | 0.9935 | 94.0 |
| 60 | 63.2 MB (+82%) | 0.9949 | 95.2 |

  No value matches both. 45 is the closest in size (and the smallest total relative distance from today's size and VMAF), so `VIDEOTOOLBOX_QUALITY` is 45; 55 gives today's quality at 1.5 times the size. Change the constant when the picture should be sharper.
- Speed on the same video, three runs each: compress 14.7 s with libx264 (all cores) against 32.8 s with VideoToolbox, so the hardware encoder is 2.2 times slower in wall time. It is limited by the encoder (about 205 frames per second at 1080p), not by decoding or the setting: ffmpeg 6.0's own `h264_videotoolbox` took 32.9 s, `-prio_speed 1` 33.2 s, every `-q:v` from 35 to 65 33 s. It leaves the CPU free. PCM decode of the same file to 16 kHz mono wav: 0.37 s old, 0.24 s new; the 8 kHz `decode_pcm` 0.35 s and 0.23 s; the echogarden f32 decode 0.41 s and 0.26 s (the cause is not measured).
- Failure: when the hardware refuses a session (a 12000x12000 frame, a bad `-profile:v`), ffmpeg exits with 187 or 234 after under a second and `compress_video` returns "The hardware H.264 encoder (h264_videotoolbox) failed: ...", so an import ends with an error. There is no libx264 fallback by decision. Nothing hangs. An out-of-range `-q:v` is clamped and not an error.
Proof: the 18 recorded argv cases and 3 metadata cases of `rust/app-cases/ffmpeg` and the IPC replay pass with the new binaries; `cargo test` 198 of 199 (the one failure is `acp::mcp_tests::rejects_bad_bearers...`, a socket write error under load that passes alone). Per-format run: one 3 s fixture per input made with ffmpeg 6.0 (mp4, mov, m4a, mp3, ogg and webm with Vorbis and Opus, flac, mka, wav 16, 24 and 32-bit float, mkv with H.264 and Opus, FLAC or Vorbis, hevc, vp8, vp9, two AV1 files, mp3 and m4a with cover art), and for each the argv of probe, `convertToWav`, echogarden decode (path and stdin), learning ASR (stdin to `f32le`), waveform `decode_pcm`, crop to mp3, `compressAudio`, `transcode` to mp3, and for video also `compressVideo`, cover jpg and png, plus the yt-dlp merge and metadata argv. Every operation succeeds on both builds except crop to `.mp4` (above). PCM from 9.1 against 6.0 as f32 at 16 kHz: lossless inputs differ by at most 3e-8, mp3 6e-7, Vorbis 6e-8, Opus 9e-8 (a 16-bit step is 3e-5), with the same length; the 8 kHz s16 waveform differs by at most 3 steps (RMS 1.0, rounding in the resampler). AAC and mp4 inputs are shorter in 9.1 by the encoder padding (3 s now decode to exactly 3.000 s, 6.0 gave 3.018 s); the samples that remain are at the same positions (cross-correlation lag 0).
Intended differences from the recording (ADR-007), each with its reason: compress-video argv (the user's choice) and compress-audio argv (`-preset` dropped), `rust/app-cases/ffmpeg/known-diffs.jsonl`; ffprobe 9.1's fields, removed from both sides in `replay::without_ffprobe_drift` (added `nb_stream_groups`, `disposition.multilayer` and `non_diegetic`, `mime_codec_string`, `seek_preroll`, an audio `level` of -99; dropped `closed_captions`, `film_grain`, `refs`, `tags.vendor_id`; AAC `initial_padding` 1024 where 6.0 printed 0); the segment clip md5, which is the md5 of the mp3 bytes and so of the `Lavf` version tag in the Xing header (`Lavf60.3.100` to `Lavf63.16.100`; the audio is the same), in `{segments,notes,recordings}.known-diffs.jsonl` (23 cases); the mp3 sample in the echogarden transcode test, whose WAV bytes differ from 6.0's by float rounding (1.5e-7) while size and header match.
Consequences: The bundle is 73 MB smaller and holds no GPL code. Video import is slower by about 18 s per 270 s of 1080p video, and the output is larger or less sharp than before depending on `-q:v`; mp4 files written before keep playing. The build needs about 5 minutes and meson and ninja; a checkout without it runs the tests on `ffmpeg-static`, where the replay's known differences do not hold, so build once with `yarn ffmpeg:build` before `cargo test`. The `-version` line of the binary names the build directory; the sources are pinned, the output is not bit-reproducible across directories. Intel macs get no binary (ADR-008: arm64 only). The sha256 of the ffmpeg 9.1 tarball was recorded from the download, because ffmpeg.org publishes only a GPG signature; lame's matches the published sum.
