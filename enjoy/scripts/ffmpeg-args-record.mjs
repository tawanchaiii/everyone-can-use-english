// Records what the REAL src/main/ffmpeg.ts (fluent-ffmpeg) spawns, so the Rust port can be tested for argument equality.
// Usage: node scripts/ffmpeg-args-record.mjs
// Output: rust/app-cases/ffmpeg/args.jsonl      {"name","method","args","calls":[{"bin","argv"}],"result"|"error"}
//         rust/app-cases/ffmpeg/metadata.jsonl  {"name","input","metadata"}  (the FfprobeData object stored in the database)
// Paths: the run's temp dir is written as "$TMP" and the binaries as "ffmpeg"/"ffprobe".
//   Fixtures: $TMP/fixtures/{one-second,two-seconds}.wav (from rust/app-cases/ipc/fixtures) and tiny.mp4.
import { mkdtemp, mkdir, copyFile, writeFile, rm, realpath, access } from "node:fs/promises";
import { execFileSync } from "node:child_process";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { createRequire } from "node:module";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
const outDir = path.join(root, "rust/app-cases/ffmpeg");
const ipcFixtures = path.join(root, "rust/app-cases/ipc/fixtures");
const require = createRequire(import.meta.url);
const ffmpegBin = require("ffmpeg-static");

// Electron-only modules the wrapper imports; the wrapper itself runs unchanged.
const stubs = {
  // CommonJS so any named import (utils.ts pulls in half the main process) resolves without a static export list.
  electron: `const make = () => new Proxy(function () {}, { get: (t, k) => (k === "then" || k === "__esModule" ? undefined : make()), apply: () => undefined, construct: () => make() });
    module.exports = new Proxy({}, { get: (t, k) => (k === "__esModule" ? undefined : k === "ipcMain" ? { handle() {} } : make()) });`,
  logger: `const log = { info() {}, error() {}, warn() {}, debug() {}, verbose() {}, silly() {} }; log.scope = () => log; export default log;`,
  settings: `const s = globalThis.__rec; export default { cachePath: () => s.cache, libraryPath: () => s.library, userDataPath: () => s.userData };`,
};
const stubPlugin = {
  name: "stubs",
  setup(b) {
    b.onResolve({ filter: /^electron$/ }, () => ({ path: "electron", namespace: "stub" }));
    b.onResolve({ filter: /^(@main\/|\.\.?\/)+(main\/)?(logger|settings)$/ }, (a) => ({ path: a.path.split("/").pop(), namespace: "stub" }));
    b.onResolve({ filter: /^electron-(settings|log\/main)$/ }, () => ({ path: "logger", namespace: "stub" }));
    // Plain Node ESM needs file extensions on package subpaths (lodash/startCase); resolve them like require() does.
    b.onResolve({ filter: /^(@[^/]+\/[^/]+|[^@/.][^/]*)\/.+/ }, (a) => {
      if (/^(@\/|@main\/|@renderer\/|@commands)/.test(a.path)) return undefined;
      try { return { path: require.resolve(a.path), external: true }; } catch { return undefined; }
    });
    b.onLoad({ filter: /.*/, namespace: "stub" }, (a) => ({ contents: stubs[a.path], loader: "js" }));
  },
};

const exists = (p) => access(p).then(() => true, () => false);

async function main() {
  const tmp = await realpath(await mkdtemp(path.join(os.tmpdir(), "ffmpeg-record-")));
  try {
    const library = path.join(tmp, "library"), userData = path.join(library, "local"), cache = path.join(library, "cache");
    await mkdir(path.join(userData, "audios"), { recursive: true });
    await mkdir(cache, { recursive: true });
    await mkdir(path.join(tmp, "fixtures"), { recursive: true });
    await mkdir(path.join(outDir, "fixtures"), { recursive: true });
    for (const f of ["one-second.wav", "two-seconds.wav"]) await copyFile(path.join(ipcFixtures, f), path.join(tmp, "fixtures", f));
    // A 1 s 160x90 clip with audio, made once and committed so the Rust tests need no generator.
    const mp4 = path.join(outDir, "fixtures/tiny.mp4");
    if (!(await exists(mp4)))
      execFileSync(ffmpegBin, ["-v", "error", "-f", "lavfi", "-i", "testsrc=size=160x90:rate=10:duration=1", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest", "-y", mp4]);
    await copyFile(mp4, path.join(tmp, "fixtures/tiny.mp4"));
    await copyFile(path.join(tmp, "fixtures/one-second.wav"), path.join(userData, "audios/in.wav"));

    globalThis.__rec = { library, userData, cache };
    // fluent-ffmpeg keeps `require("child_process").spawn` from load time, so wrap it before the bundle loads it.
    const cp = require("node:child_process");
    const realSpawn = cp.spawn;
    let calls = [];
    const norm = (s) => String(s).replaceAll(tmp, "$TMP");
    cp.spawn = (cmd, argv, ...rest) => {
      calls.push({ bin: path.basename(cmd).replace(/\.exe$/, ""), argv: argv.map(norm) });
      return realSpawn(cmd, argv, ...rest);
    };
    const bundleFile = path.join(root, "node_modules/.cache/ffmpeg-record.mjs");
    await mkdir(path.dirname(bundleFile), { recursive: true });
    await build({
      entryPoints: [path.join(root, "src/main/ffmpeg.ts")],
      bundle: true, platform: "node", format: "esm", outfile: bundleFile, packages: "external", logLevel: "error",
      tsconfig: path.join(root, "tsconfig.json"), plugins: [stubPlugin],
    });
    const { default: FfmpegWrapper } = await import(pathToFileURL(bundleFile).href);
    const wrapper = new FfmpegWrapper();

    const T = (p) => path.join(tmp, p);
    const one = T("fixtures/one-second.wav"), two = T("fixtures/two-seconds.wav"), clip = T("fixtures/tiny.mp4");
    const cases = [
      ["check-command", "checkCommand", []],
      ["cover-video", "generateCover", [clip, T("out/cover.png")]],
      ["ensure-sample-rate-default", "ensureSampleRate", [one, T("out/sr16.wav")]],
      ["ensure-sample-rate-8000", "ensureSampleRate", [clip, T("out/sr8.wav"), 8000]],
      ["convert-to-wav", "convertToWav", [clip, T("out/conv.wav")]],
      ["convert-to-wav-options", "convertToWav", [one, T("out/conv2.wav"), ["-t", "0.5"]]],
      ["transcode-default-options", "transcode", [one, T("out/tr.wav")]],
      ["transcode-options", "transcode", [clip, T("out/tr2.mp3"), ["-vn", "-ar", "22050"]]],
      ["transcode-cache-output", "transcode", [one]],
      ["transcode-enjoy-urls", "transcode", ["enjoy://library/audios/in.wav", "enjoy://library/recordings/out.wav"]],
      ["crop", "crop", [one, { startTime: 0.25, endTime: 0.75, output: T("out/crop.mp3") }]],
      ["crop-video", "crop", [clip, { startTime: 0, endTime: 1, output: T("out/crop.mp4") }]],
      ["concat", "concat", [[one, two], T("out/concat.wav")]],
      ["compress-video", "compressVideo", [clip, T("out/cv.mp4")]],
      ["compress-audio", "compressAudio", [one, T("out/ca.mp3")]],
      ["remote-input", "transcode", ["https://example.com/a.wav", T("out/x.wav")]],
      ["unc-input", "generateMetadata", ["//host/share/a.wav"]],
      ["missing-input", "generateMetadata", [T("fixtures/missing.wav")]],
    ];

    const argsLines = [];
    const sanitize = (v) => JSON.parse(norm(JSON.stringify(v ?? null)));
    for (const [name, method, args] of cases) {
      calls = [];
      const record = { name, method, args: sanitize(args) };
      try {
        record.result = sanitize(await Promise.resolve().then(() => wrapper[method](...args)));
      } catch (e) {
        record.error = norm(e?.message ?? e);
      }
      record.calls = calls;
      argsLines.push(JSON.stringify(record));
    }
    const metadataLines = [];
    for (const [name, input] of [["wav-1s", one], ["wav-2s", two], ["mp4-tiny", clip]]) {
      const metadata = await wrapper.generateMetadata(input);
      metadataLines.push(JSON.stringify({ name, input: norm(input), metadata: sanitize(metadata) }));
    }
    await writeFile(path.join(outDir, "args.jsonl"), argsLines.join("\n") + "\n");
    await writeFile(path.join(outDir, "metadata.jsonl"), metadataLines.join("\n") + "\n");
    console.log(`recorded ${argsLines.length} command cases and ${metadataLines.length} metadata cases`);
  } finally {
    await rm(tmp, { recursive: true, force: true });
  }
}
await main();
process.exit(0);
