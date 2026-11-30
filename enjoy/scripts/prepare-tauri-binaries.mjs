// Copies the binaries the Rust backend runs into src-tauri/binaries/ with the
// target-triple suffix Tauri's `bundle.externalBin` expects (ADR-014). Release
// builds run it through `yarn tauri:build`. ffmpeg and ffprobe come from
// scripts/build-ffmpeg.sh (ADR-025); dev builds find the same files in
// .ffmpeg-build/out without this copy. eSpeak-ng for word alignment (ADR-017)
// comes from Homebrew: the library and its pcaudio dependency go to
// Contents/Frameworks, linked through @loader_path, and the data to Resources.
import { access, chmod, copyFile, cp, mkdir, realpath, rm } from "node:fs/promises";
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

const brew = (() => {
  try {
    return execFileSync("brew", ["--prefix"]).toString().trim();
  } catch {
    throw new Error("Homebrew is missing: install it, then run brew install espeak-ng");
  }
})();
const espeak = path.join(brew, "opt/espeak-ng/lib/libespeak-ng.1.dylib");
const pcaudio = path.join(brew, "opt/pcaudiolib/lib/libpcaudio.0.dylib");
await access(espeak).catch(() => {
  throw new Error(`${espeak} is missing: run brew install espeak-ng`);
});
for (const [source, change] of [
  [espeak, ["-change", pcaudio, "@loader_path/libpcaudio.0.dylib"]],
  [pcaudio, []],
]) {
  const name = path.basename(source);
  const target = path.join(out, name);
  await copyFile(source, target);
  await chmod(target, 0o755);
  execFileSync("install_name_tool", ["-id", `@rpath/${name}`, ...change, target], { stdio: "ignore" });
  execFileSync("codesign", ["--force", "--sign", "-", target], { stdio: "ignore" });
  const links = execFileSync("otool", ["-L", target]).toString();
  if (links.includes(brew)) throw new Error(`${target} still links into ${brew}:\n${links}`);
  console.log(`${name} -> ${path.relative(root, target)}`);
}
const data = path.join(out, "espeak-ng-data");
await rm(data, { recursive: true, force: true });
await cp(await realpath(path.join(brew, "share/espeak-ng-data")), data, { recursive: true });
console.log(`espeak-ng-data -> ${path.relative(root, data)}`);
