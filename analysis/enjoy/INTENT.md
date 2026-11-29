# Intent: enjoy

Date: 2026-11-29. Branch: `feat/rust-anything`.

## Goal

**transform**: rewrite the app on a different technology, one piece at a time.

User request, verbatim: "เราเปลี่ยนแผน เราจะเริ่ม การ migrate ทุกอย่างมาเป็น rust ให้หมด โดยเราเข้าใจว่าหลักๆ คือ tauri"

## From and to

- From: Electron 34 desktop app. Node main process (`enjoy/src/main`, about 30k lines), preload bridge `window.__ENJOY_APP__`, React renderer built with Vite.
- To: Tauri v2 desktop app. Rust backend (Tauri commands) replaces the Node main process. The React renderer stays as the Tauri frontend.

## Answers, verbatim

- How to move: "ทีละฟีเจอร์ ไม่มี Node (Recommended)". The Tauri app gains features one at a time. Until it covers everything, the user keeps using the Electron app. No Node sidecar.
- Features to drop: "whisper.cpp (Recommended), Azure Speech SDK (Recommended), พจนานุกรม อังกฤษ-เวียดนาม (Recommended), Codex/Claude ที่ฝังมาในแอป"
- Must stay true: "ข้อมูลเดิมใช้ต่อได้ (Recommended), หน้าตา UI เหมือนเดิม (Recommended), พฤติกรรมเหมือนเดิมทุกจุด, แก้บั๊กที่รู้แล้วไปพร้อมกัน"
- Platforms: "macOS Apple Silicon ก่อน (Recommended)"

## Target versions

Not checked yet. `brief` or the first Tauri scaffold checks the current Tauri v2 and Rust releases from primary sources.

## Notes

- "Behavior the same" and "fix known bugs" both hold: each unit is ported with its bugs first, then each fix lands in its own commit (rust-anything known-diffs rule).
- Prior assessment: `docs/research/2026-11-29-electron-to-tauri-assessment.md` (recommended option C; the user has now chosen a full Rust port).
