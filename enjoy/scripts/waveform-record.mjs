// Records the REAL audiowaveform CLI (https://codeberg.org/chrisn/audiowaveform) for the Rust port in
// src-tauri/src/media/audiowaveform.rs (ADR-024). Needs `brew install audiowaveform` and ffmpeg on PATH.
// Usage: node scripts/waveform-record.mjs
// Output: rust/app-cases/waveform/cases.json   {"oracle","cases":[{"name","wav","zoom","bits"}]}
//         rust/app-cases/waveform/<name>.dat    audiowaveform -i <wav> -o <name>.dat -z <zoom> -b <bits>
//         rust/app-cases/waveform/<name>.json   the same run with a .json output
// Fixtures (kept when they exist, so recorded cases stay stable):
//   jfk-3s.wav / jfk-3s-8k.wav  the first 3 s of samples/jfk.wav at 16 kHz and at 8 kHz
//   edge-8k.wav                 synthetic: 8 kHz, 8137 frames, full-scale clipping, -32768, silence, a ramp
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const dir = path.join(root, "rust/app-cases/waveform");
mkdirSync(dir, { recursive: true });
const at = (name) => path.join(dir, name);

function ffmpeg(args) {
  execFileSync("ffmpeg", ["-v", "error", "-y", ...args], { stdio: ["ignore", "ignore", "inherit"] });
}

function writeWav(file, rate, samples) {
  const data = Buffer.alloc(samples.length * 2);
  samples.forEach((s, i) => data.writeInt16LE(s, i * 2));
  const head = Buffer.alloc(44);
  head.write("RIFF", 0);
  head.writeUInt32LE(36 + data.length, 4);
  head.write("WAVEfmt ", 8);
  head.writeUInt32LE(16, 16);
  head.writeUInt16LE(1, 20); // PCM
  head.writeUInt16LE(1, 22); // mono
  head.writeUInt32LE(rate, 24);
  head.writeUInt32LE(rate * 2, 28);
  head.writeUInt16LE(2, 32);
  head.writeUInt16LE(16, 34);
  head.write("data", 36);
  head.writeUInt32LE(data.length, 40);
  writeFileSync(file, Buffer.concat([head, data]));
}

const jfk = path.join(root, "samples/jfk.wav");
if (!existsSync(at("jfk-3s.wav"))) ffmpeg(["-i", jfk, "-t", "3", "-ac", "1", "-c:a", "pcm_s16le", at("jfk-3s.wav")]);
if (!existsSync(at("jfk-3s-8k.wav"))) ffmpeg(["-i", jfk, "-t", "3", "-ac", "1", "-ar", "8000", "-c:a", "pcm_s16le", at("jfk-3s-8k.wav")]);
if (!existsSync(at("edge-8k.wav"))) {
  const samples = [];
  for (let i = 0; i < 8137; i++) {
    if (i < 1500) samples.push(Math.round(32767 * Math.sin(i * 0.05) * (i / 1500))); // fade in
    else if (i < 2500) samples.push(i % 2 ? 32767 : -32768); // full-scale square
    else if (i < 3500) samples.push(0); // digital silence
    else if (i < 6000) samples.push(((i * 37) % 65536) - 32768); // ramp with wraps
    else samples.push(Math.round(-300 + 600 * Math.sin(i * 0.3))); // small signal around zero
  }
  writeWav(at("edge-8k.wav"), 8000, samples);
}

const cases = [
  { name: "jfk16-z256-b16", wav: "jfk-3s.wav", zoom: 256, bits: 16 },
  { name: "jfk16-z64-b16", wav: "jfk-3s.wav", zoom: 64, bits: 16 },
  { name: "jfk16-z100-b8", wav: "jfk-3s.wav", zoom: 100, bits: 8 },
  { name: "jfk8-z16-b16", wav: "jfk-3s-8k.wav", zoom: 16, bits: 16 },
  { name: "jfk8-z2-b8", wav: "jfk-3s-8k.wav", zoom: 2, bits: 8 },
  { name: "edge-z256-b16", wav: "edge-8k.wav", zoom: 256, bits: 16 },
  { name: "edge-z3-b8", wav: "edge-8k.wav", zoom: 3, bits: 8 },
  { name: "edge-z7-b16", wav: "edge-8k.wav", zoom: 7, bits: 16 },
  { name: "edge-z100-b8", wav: "edge-8k.wav", zoom: 100, bits: 8 },
  { name: "edge-z100000-b16", wav: "edge-8k.wav", zoom: 100000, bits: 16 },
];
for (const c of cases) {
  for (const ext of ["dat", "json"]) {
    execFileSync("audiowaveform", ["-q", "-i", at(c.wav), "-o", at(`${c.name}.${ext}`), "-z", String(c.zoom), "-b", String(c.bits)]);
  }
}
const oracle = execFileSync("audiowaveform", ["--version"]).toString().trim();
writeFileSync(at("cases.json"), JSON.stringify({ oracle, cases }, null, 2) + "\n");
console.log(`recorded ${cases.length} cases with ${oracle}`);
