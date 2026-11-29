// Records what the REAL extractFrequencies (src/utils.ts: pitchfinder AMDF, then removeNoise) returns for the
// 8 kHz fixtures of rust/app-cases/waveform, for the Rust port in src-tauri/src/media/pitch.rs (ADR-024).
// Usage: node scripts/frequencies-record.mjs    (run scripts/waveform-record.mjs first for the fixtures)
// Output: rust/app-cases/waveform/frequencies.json   [{"wav","frequencies":[string|null]}]
// Each number is written as the string JS prints it, so Rust parses it exactly (serde_json's own float parse is off by one bit at times).
// The samples are the WAV's 16-bit values divided by 32768, the Float32Array decodeAudioData hands the renderer.
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
const dir = path.join(root, "rust/app-cases/waveform");
const require = createRequire(import.meta.url);

// utils.ts is bundled as it is, with the pitchfinder in node_modules.
const bundle = path.join(dir, ".utils.bundle.cjs");
await build({
  entryPoints: [path.join(root, "src/utils.ts")],
  bundle: true,
  platform: "node",
  format: "cjs",
  outfile: bundle,
  logLevel: "error",
});
const { extractFrequencies } = require(bundle);
(await import("node:fs")).rmSync(bundle);

function samplesOf(file) {
  const bytes = readFileSync(file);
  for (let at = 12; at + 8 <= bytes.length; ) {
    const size = bytes.readUInt32LE(at + 4);
    if (bytes.toString("ascii", at, at + 4) === "data") {
      const out = new Float32Array(size / 2);
      for (let i = 0; i < out.length; i++) out[i] = bytes.readInt16LE(at + 8 + i * 2) / 32768;
      return out;
    }
    at += 8 + size;
  }
  throw new Error(`no data chunk in ${file}`);
}

const out = ["jfk-3s-8k.wav", "edge-8k.wav"].map((wav) => ({
  wav,
  frequencies: extractFrequencies({ peaks: samplesOf(path.join(dir, wav)), sampleRate: 8000 }),
}));
writeFileSync(path.join(dir, "frequencies.json"), JSON.stringify(out.map(({ wav, frequencies }) => ({ wav, frequencies: frequencies.map((f) => (f === null ? null : String(f))) }))) + "\n");
for (const { wav, frequencies } of out) {
  console.log(`${wav}: ${frequencies.length} frames, ${frequencies.filter((f) => f !== null).length} pitched`);
}
