# Handoff

For a fresh session continuing the Enjoy to Tauri and Rust port. Points to files; read them, do not trust this summary over them.

## Where the port stands (2026-11-29)

- Plan, units and states: [MAP.md](MAP.md). Decisions: [DECISIONS.md](DECISIONS.md) ADR-001 to ADR-013 (ADR-014 may be added by the ffmpeg unit).
- The Tauri app (`enjoy/src-tauri`) runs the unchanged renderer: `enjoy/src/tauri-renderer.ts` loads `src/preload.ts` with `electron` aliased to `src/renderer/platform/electron-shim.ts`, so every IPC channel reaches `ipc_invoke` in `src-tauri/src/ipc.rs`.
- Working in Rust: settings.json and local profiles, app basics, proxy settings, the Turso database (open, backup, restore, schema, SequelizeMeta check), userSettings, `enjoy://` media with byte ranges (seek verified on macOS).
- Proof harness: `node scripts/ipc-record.mjs [namespace...]` records Electron results into `rust/app-cases/ipc/`; `cargo test` in `src-tauri` replays the namespaces listed in `REPLAYED` (`src-tauri/src/replay.rs`).

## In progress when this was written

Five units ran as subagents in their own git worktrees and must be merged one at a time, running `cargo test` after each merge:
cacheObjects/transcriptions/segments/notes, conversations/messages, chats/chatAgents/chatMembers/chatMessages, documents, and ffmpeg/waveform. Conflicts are expected only in `src-tauri/src/commands/mod.rs`, the `dispatch_backend` chain in `src-tauri/src/ipc.rs`, `REPLAYED` in `replay.rs`, and MAP.md rows.

## How to run

- Rust: `cd enjoy/src-tauri && cargo test && cargo clippy --all-targets -- -D warnings` (toolchain pinned to 1.99.0 for turso).
- App: start the Tauri Vite server `cd enjoy && yarn vite --config vite.tauri.config.ts` (port 1420), then `cd src-tauri && cargo build && ./target/debug/enjoy`. Debug builds print `[ipc] not ported: <channel>` for each channel the renderer still needs.
- Never point the Tauri app at the real library while testing: set `SETTINGS_PATH` to a folder whose `settings.json` has `library` on a copy (ADR-012: Turso converts the database to WAL for good).

## Next

1. Merge the five worktree commits; ask the user about any case the agents left failing as a proposed known difference (ADR-007).
2. Port audios, videos, recordings, speeches, pronunciationAssessments on top of the ffmpeg module (W2.3, W2.4).
3. Wave 1 leftovers: window/shell/dialog (W1.2), appSettings set-library/set-user.

Skill to load next: rust-anything (whole-app guide), with poteto-mode.
