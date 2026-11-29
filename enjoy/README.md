# Enjoy App

A Tauri 2 desktop app: a Rust backend (`src-tauri/`) behind the React renderer (`src/renderer/`). The Electron app it replaces stays in `src/main/` as the reference until it is deleted (`rust/DECISIONS.md` ADR-022).

```bash
yarn install
yarn start        # tauri dev against your library
yarn dev          # tauri dev against ./tmp
yarn make         # Enjoy.app and a dmg in src-tauri/target/release/bundle
yarn test         # Rust tests (incl. the replay of recorded Electron results) and the localization check
```

Requirements on macOS (Apple Silicon first, ADR-008): Rust from `rustup` (the toolchain is pinned in `src-tauri/rust-toolchain.toml`), `espeak-ng` for word alignment (`brew install espeak-ng`, ADR-017), and optionally `yt-dlp` for YouTube links (otherwise it is downloaded on first use, ADR-020).

The Tauri app and the Electron app must not have the same profile open at once (ADR-012). The Electron commands are kept as `yarn electron:start`, `electron:make` and `electron:test`.
