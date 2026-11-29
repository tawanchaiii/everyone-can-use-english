// Copies the binaries the Rust backend runs into src-tauri/binaries/ with the
// target-triple suffix Tauri's `bundle.externalBin` expects (ADR-014). Release
// builds run it through `yarn tauri:build`. ffmpeg and ffprobe come from
// scripts/build-ffmpeg.sh (ADR-025); dev builds find the same files in
// .ffmpeg-build/out without this copy.
import { access, chmod, copyFile, mkdir } from "node:fs/promises";
import { execFileSync } from "node:child_process";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const triple = execFileSync("rustc", ["-vV"], { cwd: path.join(root, "src-tauri") })
  .toString()
  .match(/^host: (.+)$/m)[1];
if (triple !== "aarch64-apple-darwin") throw new Error(`No bundled binaries for ${triple} yet (ADR-008: macOS first, ADR-025: arm64 build)`);

const built = process.env.FFMPEG_BUILD_DIR ? path.join(process.env.FFMPEG_BUILD_DIR, "out") : path.join(root, ".ffmpeg-build/out");
const binaries = {
  ffmpeg: path.join(built, "ffmpeg"),
  ffprobe: path.join(built, "ffprobe"),
};
for (const source of Object.values(binaries)) {
  await access(source).catch(() => {
    throw new Error(`${source} is missing: run scripts/build-ffmpeg.sh first`);
  });
}

const out = path.join(root, "src-tauri/binaries");
await mkdir(out, { recursive: true });
for (const [name, source] of Object.entries(binaries)) {
  const target = path.join(out, `${name}-${triple}`);
  await copyFile(source, target);
  await chmod(target, 0o755);
  console.log(`${name} -> ${path.relative(root, target)}`);
}
