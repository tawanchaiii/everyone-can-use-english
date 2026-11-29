# Preflight: enjoy

Date: 2026-11-29. Target: Tauri 2 with a Rust backend (see `INTENT.md`). `legacy/enjoy` is a symlink to `/Users/champ/dev/github/everyone-can-use-english/enjoy` (ignored by git).

## Answers

1. Scope: "ไม่รู้". Open item for the user. From the source (Check 6): `enjoy/` is one workspace of a Yarn monorepo (`enjoy`, `1000-hours`, `1000h-portal`).
2. Build and test locally: "ได้ ไม่มี CI (Recommended)". The repo does contain `.github/workflows/test-enjoy-app.yml` and per-platform build workflows; the user does not run them.
3. Bespoke build infrastructure: "ไม่รู้". Open item for the user. From the source: Yarn 4.6 with `nodeLinker: node-modules`, electron-forge with the Vite plugin, and `yarn run download` fetching binaries (dictionaries, ffmpeg, yt-dlp) before start. Nothing organization-specific found.
4. Prior attempts: "มีแค่รายงานประเมิน (Recommended)". The report is `docs/research/2026-11-29-electron-to-tauri-assessment.md`.
5. Off limits: "ไม่มี (Recommended)".

## Check 6: scope boundary

`enjoy/` sits inside a monorepo.
- Inbound: `1000h-portal/utils/distribution-links.ts:1` imports `enjoy/src/lib/network-policy`. That module is shared TypeScript the renderer also uses; ADR-002 keeps it TypeScript, so this consumer does not break. `services/enjoy-workers-ai/test/worker.test.js:242` reads a test asset under `enjoy/tmp`, untouched by the port.
- Outbound: the root `package.json` workspaces and `resolutions`; `enjoy` builds on its own.

This run modifies `enjoy/` in place (the Tauri crate is `enjoy/src-tauri`, ADR-009) because the renderer is shared. The reference copy of the original is branch `feat/thai-localization`, not a read-only `legacy/` tree.

## Checks

| Check | Status | Found | Fix |
|---|---|---|---|
| 1 Stack | ✅ | TypeScript and React, Electron 34, electron-forge + Vite, Yarn 4.6; 368 source files, 113k lines (rust-anything analyze) | |
| 2 Tooling | ⚠️ | python3 3.11.8 present; `scc`, `cloc`, `lizard` missing | `brew install scc lizard` (optional; rust-anything analyze already gives LOC) |
| 3 Build toolchain | ✅ legacy, ⏳ target | Node 24.22, Yarn 4.6; the dev app builds and runs, `tsc` and `scripts/check-*.mjs` pass on this branch. Target: Rust 1.100.0, cargo; tauri 2.13.0 and turso 0.8.4 are current stable on crates.io. Target build proven by unit W0.1 | |
| 4 Source completeness | ✅ | 21 database migrations, models and handlers in tree; binaries come from `yarn run download` | |
| 5 Optional context | ✅ | git history present; no telemetry | |
| 6 Scope | ⚠️ | monorepo workspace; one inbound import of shared TS that stays TS | none needed |
| 7 Source protection | ⚠️ | no `Edit(legacy/**)` deny rule | not applicable: this port edits `enjoy/` in place by design |

## Verdicts

- assess, map, extract-rules: Ready-with-gaps (no scc). rust-anything `analyze --whole-app` covers the inventory.
- brief: Ready. The plan and decisions live in `enjoy/rust/MAP.md` and `enjoy/rust/DECISIONS.md`.
- transform: Ready once W0.1 proves the Tauri build on this machine.
- harden: Ready-with-gaps (no SAST tool beyond clippy and the existing scripts).

Next step: build the Tauri shell (W0.1), then port wave 1.
