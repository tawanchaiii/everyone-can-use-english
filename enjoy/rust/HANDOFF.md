# Handoff

For a fresh session continuing the Enjoy to Tauri and Rust port. Points to files; read them, do not trust this summary over them.

## Where the port stands (2026-11-30)

- Tauri is the primary app (ADR-022): `yarn start`, `dev`, `make`, `test`. Electron stays as the reference under `electron:*` until the user asks to delete it.
- 189 of 190 Electron IPC channels answer in Rust; `rust/app-cases/unported-channels.txt` lists the rest (print-as-pdf) and the coverage test in `src-tauri/src/ipc.rs` fails if routing regresses.
- Proof: replay of recorded Electron results for 18 database namespaces plus learning (`src-tauri/src/replay.rs`), recorded ffmpeg argv, echogarden alignment (within 0.001 ms), mdict, providers, learning contract (2036 cases), learning ASR windows (4685 cases, 42 voice activity clips), pronunciation (rust-anything gate 718/718), and a debug smoke run over 13 routes (`ENJOY_SMOKE_ROUTES`).
- `yarn make` builds Enjoy.app (163 MiB before ADR-025, about 65 MiB less after) with ffmpeg/ffprobe sidecars; it ran on a copy of the real library. The sidecars are built by `yarn ffmpeg:build` (ADR-025): run it once before `yarn make` and before `cargo test`. `yarn make` also copies eSpeak-ng from Homebrew into the bundle (ADR-017), so it needs `brew install espeak-ng`.
- Decisions: [DECISIONS.md](DECISIONS.md) ADR-001 to ADR-027 (ADR-018 is unused). Open questions and unit states: [MAP.md](MAP.md).

## How to run

- `cd enjoy && yarn test`: Rust tests (toolchain pinned to 1.99.0 for turso) and the localization check. Clippy: `cd src-tauri && cargo clippy --all-targets -- -D warnings`.
- `yarn dev` runs the app against `enjoy/tmp`; `yarn start` against the real library. While testing, point `SETTINGS_PATH` at a folder whose `settings.json` has `library` on a copy: Turso converts a database to WAL for good (ADR-012). Debug builds print `[ipc] not ported: <channel>`.
- Parallel units: give each its own worktree, merge one at a time, then run `python3 enjoy/scripts/resolve-port-merge.py` for the registry conflicts. Incremental builds are off (`src-tauri/.cargo/config.toml`) because their caches filled the disk.

## Next

1. Ship yt-dlp inside the bundle (ADR-020), code signing and notarization, print-as-pdf.
2. Delete Electron only when the user asks (`src/preload.ts` must stay: the Tauri bridge is built from it; the recorders under `scripts/*-record.mjs` need `src/main` to re-record).

Skill to load next: rust-anything (whole-app guide), with poteto-mode.
