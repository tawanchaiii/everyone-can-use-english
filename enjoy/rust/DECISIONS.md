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

## ADR-015: How eSpeak-ng ships for word alignment
Status: accepted (2026-11-29)
Context: The echogarden port (`src-tauri/src/alignment`, W5.1) synthesizes its reference speech with eSpeak-ng through the C API, because only the library gives the mark and phoneme events the timeline needs; the `espeak-ng` CLI does not. Echogarden ran its own WASM build (`@echogarden/espeak-ng-emscripten` 0.3.3, eSpeak-ng 1.52). The Homebrew library on this machine is 1.52.0 and gives identical output on every recorded clip. eSpeak carries synthesis state (wave phase, pitch flutter) from one utterance into the next. That moves word times by up to about 10 ms and then shifts the DTW path, so a result depends on what was synthesized before it. eSpeak-ng is GPL-3.0, like echogarden.
Decision: Open the library at run time with `libloading` instead of linking it, so a checkout without eSpeak still builds and tests everything else. Look for it in this order: `ENJOY_ESPEAK_NG_LIB`, `libespeak-ng.1.dylib` next to the executable, `../Frameworks/libespeak-ng.1.dylib`, then, in debug builds only, `/opt/homebrew/lib` and `/usr/local/lib`. Take the data from `ENJOY_ESPEAK_NG_DATA` (the folder holding `espeak-ng-data`), else from `../Resources/espeak-ng-data` when the bundle has it, else from the library's compiled-in default (Homebrew's share folder in dev). Load a fresh library instance for every alignment, behind one lock, so each alignment starts from the state echogarden's first synthesis after launch sees. The recorder records each case in a fresh Node process for the same reason.
Consequences: Dev builds work after `brew install espeak-ng`; the alignment tests need it. A release build without the library answers "eSpeak-ng was not found". W7.1 must bundle `libespeak-ng.1.dylib` into `Contents/Frameworks` (install name rewritten to `@rpath`; its `libpcaudio` dependency bundled too or removed, since synchronous output never plays audio) and `espeak-ng-data` into `Contents/Resources` (about 20 MB for all voices; the English voices and `en_dict` are enough for English), then sign both. Resolve the repository license inconsistency (`LICENSE` GPL-3.0, `enjoy/package.json` MIT) before shipping binaries.
