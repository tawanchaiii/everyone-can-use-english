// Copies the binaries the Rust backend runs into src-tauri/binaries/ with the
// target-triple suffix Tauri's `bundle.externalBin` expects (ADR-014). Release
// builds run it through `yarn tauri:build`; dev builds find the same binaries in
// node_modules and lib/ without it.
import { chmod, copyFile, mkdir } from "node:fs/promises";
import { execFileSync } from "node:child_process";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const triple = execFileSync("rustc", ["-vV"], { cwd: path.join(root, "src-tauri") })
  .toString()
  .match(/^host: (.+)$/m)[1];
const arch = { "aarch64-apple-darwin": "arm64", "x86_64-apple-darwin": "x64" }[triple];
if (!arch) throw new Error(`No bundled binaries for ${triple} yet (ADR-008: macOS first)`);

const binaries = {
  ffmpeg: "node_modules/ffmpeg-static/ffmpeg",
  ffprobe: "node_modules/@andrkrn/ffprobe-static/ffprobe",
  youtubedr: `lib/youtubedr/${arch}/darwin/youtubedr`,
};

const out = path.join(root, "src-tauri/binaries");
await mkdir(out, { recursive: true });
for (const [name, source] of Object.entries(binaries)) {
  const target = path.join(out, `${name}-${triple}`);
  await copyFile(path.join(root, source), target);
  await chmod(target, 0o755);
  console.log(`${name} -> ${path.relative(root, target)}`);
}
