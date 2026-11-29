// Runs Electron's real createLearningAsrService on a 16 kHz WAV against a local ASR server, to compare with the
// Rust port (`cargo test live_windowed -- --ignored`). Windows path only: no prepareWhole and no speech-coverage
// check. Logs the progress, every seam merge that fails, and the result or the error with its range.
// Usage: node scripts/learning-asr-electron-run.mjs <wav> [model] [baseUrl]
import { readFileSync, rmSync, mkdtempSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
// Bundled inside enjoy/ so the external packages (echogarden) resolve from node_modules.
const bundle = path.join(root, ".learning-asr-electron.bundle.mjs");
await build({
  stdin: {
    contents: `
      export { createLearningAsrService } from "./src/main/learning-asr/service.ts";
      export { createLearningAsrProvider } from "./src/main/learning-asr/providers.ts";
      export { alignStudyWindow, buildStudyTimeline, validateStudyWords } from "./src/main/learning-asr/alignment.ts";
      export { hasDetectedSpeech } from "./src/main/learning-asr/speech-coverage.ts";
      export { planAudioWindows, parsePcmWav } from "./src/main/learning-asr/audio-windows.ts";
    `,
    resolveDir: root,
    loader: "ts",
  },
  bundle: true, platform: "node", format: "esm", outfile: bundle, logLevel: "error", packages: "external",
  tsconfig: path.join(root, "tsconfig.json"),
  plugins: [{
    name: "electron-free",
    setup(b) {
      b.onResolve({ filter: /^\.\.\/echogarden$/ }, () => ({ path: "echogarden-shim", namespace: "shim" }));
      b.onLoad({ filter: /.*/, namespace: "shim" }, () => ({
        contents: `
          import * as Echogarden from "echogarden/dist/api/API.js";
          import { createRequire } from "node:module";
          Echogarden.setGlobalOption("ffmpegPath", createRequire(${JSON.stringify(path.join(root, "package.json"))})("ffmpeg-static"));
          export default { align: (input, transcript, options) => Echogarden.align(input, transcript, options) };
        `,
        resolveDir: root, loader: "js",
      }));
      b.onLoad({ filter: /learning-asr[\\/]seams\.ts$/ }, (args) => ({
        contents: readFileSync(args.path, "utf8").replace("export function mergeAlignedWindows(", "function mergeAlignedWindowsInner(") + `
          export function mergeAlignedWindows(left, right, bounds) {
            const result = mergeAlignedWindowsInner(left, right, bounds);
            if (!result.consistent) {
              const near = (words) => words.filter(w => w.endTime >= bounds.overlapStartTime - 1 && w.startTime <= bounds.overlapEndTime + 1).map(w => w.text + "@" + w.startTime.toFixed(2) + "-" + w.endTime.toFixed(2)).join(" ");
              console.log("SEAM " + bounds.overlapStartTime.toFixed(2) + "-" + bounds.overlapEndTime.toFixed(2) + " boundary " + bounds.boundaryTime.toFixed(2) + " " + result.reason + " silence=" + bounds.silenceVerified);
              console.log("  left:  " + near(left));
              console.log("  right: " + near(right));
            }
            return result;
          }`,
        loader: "ts",
      }));
    },
  }],
});
const ts = await import(pathToFileURL(bundle).href);
rmSync(bundle);

const [wavPath, model = "mlx-community/nemotron-3.5-asr-streaming-0.6b", baseUrl = "http://127.0.0.1:15001/v1"] = process.argv.slice(2);
const wav = readFileSync(wavPath);
const pcm = ts.parsePcmWav(wav);
for (const w of ts.planAudioWindows(pcm)) console.log(`window ${w.index} ${(w.startSample / 16000).toFixed(2)}-${(w.endSample / 16000).toFixed(2)} ${w.cutKind}`);
const checkpointRoot = mkdtempSync(path.join(os.tmpdir(), "electron-ref-"));
const provider = ts.createLearningAsrProvider("local_server", { localServer: { baseUrl, model } });
const service = ts.createLearningAsrService({
  checkpointRoot, align: ts.alignStudyWindow, buildTimeline: ts.buildStudyTimeline, validateWords: ts.validateStudyWords,
  findSpeechGaps: async () => [], hasSpeech: ts.hasDetectedSpeech,
});
const started = Date.now();
try {
  const result = await service.transcribe({
    jobId: "electron-ref-0001", wav, language: "en-US", provider,
    onProgress: (p) => console.log(`${((Date.now() - started) / 1000).toFixed(1)} s ${p.stage} ${p.completed}/${p.total} ${p.percent.toFixed(1)}%`),
  });
  const words = result.timeline.flatMap((s) => s.timeline);
  console.log(`OK transport ${result.validation.transport} words ${words.length} validation ${JSON.stringify(result.validation)}`);
} catch (error) {
  console.log(`ERROR ${error.code} ${error.message} ${JSON.stringify(error.range)}`);
} finally {
  rmSync(checkpointRoot, { recursive: true, force: true });
}
