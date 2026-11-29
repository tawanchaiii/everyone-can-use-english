# Handoff

For a fresh session continuing the Enjoy to Tauri and Rust port. Points to files; read them, do not trust this summary over them.

## Where the port stands (2026-11-29)

- Plan, units and states: [MAP.md](MAP.md). Decisions: [DECISIONS.md](DECISIONS.md) ADR-001 to ADR-013 (ADR-014 may be added by the ffmpeg unit).
- The Tauri app (`enjoy/src-tauri`) runs the unchanged renderer: `enjoy/src/tauri-renderer.ts` loads `src/preload.ts` with `electron` aliased to `src/renderer/platform/electron-shim.ts`, so every IPC channel reaches `ipc_invoke` in `src-tauri/src/ipc.rs`.
- Working in Rust: settings.json and local profiles, app basics, proxy settings, the Turso database (open, backup, restore, schema, SequelizeMeta check), userSettings, `enjoy://` media with byte ranges (seek verified on macOS).
- Proof harness: `node scripts/ipc-record.mjs [namespace...]` records Electron results into `rust/app-cases/ipc/`; `cargo test` in `src-tauri` replays the namespaces listed in `REPLAYED` (`src-tauri/src/replay.rs`).

## In progress when this was written

Merged and replayed against Electron (13 namespaces, 327 cases): userSettings, documents, conversations, messages, cacheObjects, transcriptions, segments, notes, chats, chatAgents, chatMembers, chatMessages, localStudy. Also ported: ffmpeg/waveform (argv proven equal to fluent-ffmpeg), window/shell/dialog, enjoy:// protocol, set-user.

Running as subagents in worktrees (merge one at a time, `cargo test` after each): audios/videos (W2.3), recordings/pronunciationAssessments/speeches (W2.4), translation/ASR/TTS providers (W4.1-4.3), dictionaries and decompress (W4.4, W3.3). Agents share `CARGO_TARGET_DIR=enjoy/src-tauri/target` because each worktree target took about 5 GB and the disk filled up.

Merge conflicts recur only in `commands/mod.rs`, the `dispatch_backend` chain in `ipc.rs`, `REPLAYED` in `replay.rs`, `Cargo.toml` and MAP.md rows. Lesson: do not mark shared helpers `expect(dead_code)` for future callers; every merge then trips `unfulfilled_lint_expectations`.

## How to run

- Rust: `cd enjoy/src-tauri && cargo test && cargo clippy --all-targets -- -D warnings` (toolchain pinned to 1.99.0 for turso).
- App: start the Tauri Vite server `cd enjoy && yarn vite --config vite.tauri.config.ts` (port 1420), then `cd src-tauri && cargo build && ./target/debug/enjoy`. Debug builds print `[ipc] not ported: <channel>` for each channel the renderer still needs.
- Never point the Tauri app at the real library while testing: set `SETTINGS_PATH` to a folder whose `settings.json` has `library` on a copy (ADR-012: Turso converts the database to WAL for good).

## Next

1. Merge the four running units; ask the user about any case left failing as a proposed known difference (ADR-007).
2. Then: downloads (W3.3 youtube/yt-dlp), providers and view (W4.5), alignment (W5.1, port echogarden DTW per research/alignment.md) and local pronunciation (W5.2), learning (W6.1), acp (W6.2), app leftovers (disk usage, reset, updater, network diagnostics, proxy refresh, media access, set-library).
3. Cut-over (W7.1): externalBin for ffmpeg (ADR-014), packaging, e2e on Tauri, delete Electron.

Skill to load next: rust-anything (whole-app guide), with poteto-mode.
