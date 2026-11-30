// Records what the REAL Electron learning-asr window code returns, for the Rust port in
// src-tauri/src/commands/learning_asr/{windows,seams}.rs (replayed by `cargo test learning_asr`).
// Usage: node scripts/learning-asr-windows-record.mjs
// Output: rust/app-cases/learning-asr-windows/cases.jsonl, one {"fn","args","result"|"error"} per line, and vad.json,
// echogarden's voice activity frames and hasDetectedSpeech (speech-coverage.ts) for src-tauri/.../learning_asr/speech.rs.
//
// Bundles audio-windows.ts, seams.ts, service.ts and providers.ts with esbuild. seams.ts gets one appended line that
// exports its private englishIntegerToken and seamComparisonKey, so the comparison keys are recorded on their own.
//
// Audio is a recipe both sides build exactly (integers only): {rate, channels, seed, parts}, each part one of
// ["zero", frames], ["noise", frames, amp] (xorshift32), ["square", frames, amp, period] or ["clip", name, num, den]
// (a WAV of rust/app-cases/alignment, each sample times num/den, truncated). Channel c > 0 holds sample/(c+1).
// mergeAlignedWindows words are recorded as [text, startTime, endTime] (type "word"), and its result names each word
// by where it came from ("L3" is left[3]), not by its value.
import { readFileSync, writeFileSync, mkdirSync, readdirSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { createHash } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
const outDir = path.join(root, "rust/app-cases/learning-asr-windows");
const clipDir = path.join(root, "rust/app-cases/alignment");

const tmp = await mkdtemp(path.join(os.tmpdir(), "learning-asr-windows-record-"));
let ts;
try {
  const bundle = path.join(tmp, "subject.mjs");
  await build({
    stdin: {
      contents: `
        export { parsePcmWav, planAudioWindows, slicePcmWindow, encodePcmWindow } from "./src/main/learning-asr/audio-windows.ts";
        export { mergeAlignedWindows, englishIntegerToken, seamComparisonKey } from "./src/main/learning-asr/seams.ts";
        export { planSeamGeometry, planTranscriptAlignment } from "./src/main/learning-asr/service.ts";
        export { createLearningAsrProvider } from "./src/main/learning-asr/providers.ts";
      `,
      resolveDir: root,
      loader: "ts",
    },
    bundle: true,
    platform: "node",
    format: "esm",
    outfile: bundle,
    logLevel: "error",
    tsconfig: path.join(root, "tsconfig.json"),
    plugins: [{
      name: "export-seam-keys",
      setup(b) {
        b.onLoad({ filter: /learning-asr[\\/]seams\.ts$/ }, (args) => ({
          contents: readFileSync(args.path, "utf8") + "\nexport { englishIntegerToken, seamComparisonKey };\n",
          loader: "ts",
        }));
      },
    }],
  });
  ts = await import(pathToFileURL(bundle).href);
} finally {
  await rm(tmp, { recursive: true, force: true });
}

// ---------------------------------------------------------------------------------------------------------------
// Audio recipes
// ---------------------------------------------------------------------------------------------------------------
const clips = Object.fromEntries(readdirSync(clipDir).filter((f) => f.endsWith(".wav")).map((f) => {
  const wav = ts.parsePcmWav(readFileSync(path.join(clipDir, f)));
  const samples = new Int16Array(wav.frameCount);
  for (let i = 0; i < wav.frameCount; i++) samples[i] = wav.pcm.readInt16LE(i * wav.blockAlign);
  return [f.replace(/\.wav$/, ""), samples];
}));

function synth({ rate, channels, seed, parts }) {
  let x = seed >>> 0 || 1;
  const next = () => { x = (x ^ (x << 13)) >>> 0; x = (x ^ (x >>> 17)) >>> 0; x = (x ^ (x << 5)) >>> 0; return x; };
  const mono = [];
  for (const [kind, a, b, c] of parts) {
    if (kind === "zero") for (let i = 0; i < a; i++) mono.push(0);
    else if (kind === "noise") for (let i = 0; i < a; i++) mono.push((next() % (2 * b + 1)) - b);
    else if (kind === "square") for (let i = 0; i < a; i++) mono.push(Math.floor(i / Math.floor(c / 2)) % 2 === 0 ? b : -b);
    else if (kind === "clip") for (const s of clips[a]) mono.push(Math.trunc((s * b) / c));
    else throw new Error(`unknown part ${kind}`);
  }
  const pcm = Buffer.alloc(mono.length * channels * 2);
  mono.forEach((s, i) => {
    for (let ch = 0; ch < channels; ch++) pcm.writeInt16LE(ch === 0 ? s : Math.trunc(s / (ch + 1)), (i * channels + ch) * 2);
  });
  return { sampleRate: rate, channels, frameCount: mono.length, pcm, blockAlign: channels * 2 };
}

// mulberry32: only picks the generated inputs; Rust reads them from the recording.
function prng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

// ---------------------------------------------------------------------------------------------------------------
// Recording
// ---------------------------------------------------------------------------------------------------------------
const lines = [];
const counts = {};
function record(fn, args, run) {
  let entry;
  try { entry = { fn, args, result: run() }; }
  catch (error) { entry = { fn, args, error: String(error?.message ?? error) }; }
  lines.push(JSON.stringify(entry));
  counts[fn] = (counts[fn] || 0) + 1;
}

const frames = (rate, seconds) => Math.round(rate * seconds);
const recipes = [];
const addRecipe = (recipe) => { recipes.push(recipe); return recipe; };

// Lengths around the 60 s single-window limit and the 45 s target, for each content kind.
const LENGTHS = [0.001, 1, 15, 45, 59.99, 60, 60.0000625, 61, 62, 64, 75, 76, 77, 90, 104, 105, 106, 120, 150, 200, 270];
for (const [index, seconds] of LENGTHS.entries()) {
  const n = frames(16000, seconds);
  addRecipe({ rate: 16000, channels: 1, seed: 1 + index, parts: [["noise", n, 3000]] });
  addRecipe({ rate: 16000, channels: 1, seed: 1, parts: [["zero", n]] });
}
// Speech clips with silent, noisy and quiet gaps of several lengths.
const clipNames = Object.keys(clips).sort();
for (const [gapIndex, gap] of [0.05, 0.14, 0.15, 0.2, 0.5, 2].entries()) {
  for (const [floorIndex, floor] of [0, 20, 80, 400].entries()) {
    const parts = [];
    for (let round = 0; parts.length < 40; round++) {
      for (const name of clipNames) {
        parts.push(["clip", name, 1, 1]);
        parts.push(floor === 0 ? ["zero", frames(16000, gap)] : ["noise", frames(16000, gap), floor]);
      }
    }
    addRecipe({ rate: 16000, channels: 1, seed: 7 + gapIndex * 4 + floorIndex, parts });
  }
}
// Quiet runs placed around the 45 s target and inside or just outside the 6 s search span.
for (const [index, at] of [38.9, 39, 39.1, 42, 44.5, 45, 45.5, 48, 50.9, 51, 51.1, 56].entries()) {
  for (const width of [0.1, 0.15, 0.16, 0.3, 1.5]) {
    addRecipe({ rate: 16000, channels: 1, seed: 100 + index, parts: [
      ["noise", frames(16000, at), 2500], ["noise", frames(16000, width), 10], ["noise", frames(16000, 130 - at - width), 2500],
    ] });
  }
}
// Two candidate quiet runs at equal distance from the target, and runs near a later cut.
addRecipe({ rate: 16000, channels: 1, seed: 300, parts: [
  ["noise", frames(16000, 42), 2000], ["zero", frames(16000, 0.4)], ["noise", frames(16000, 5.6), 2000],
  ["zero", frames(16000, 0.4)], ["noise", frames(16000, 100), 2000],
] });
addRecipe({ rate: 16000, channels: 1, seed: 301, parts: [
  ["square", frames(16000, 30), 9000, 160], ["zero", frames(16000, 20)], ["square", frames(16000, 70), 9000, 37],
  ["noise", frames(16000, 0.2), 30], ["square", frames(16000, 33), 12000, 80],
] });
// Other sample rates and channel counts, including tiny rates where rounding dominates.
for (const [rate, channels, seconds] of [
  [8000, 1, 130], [22050, 1, 95], [44100, 2, 70], [48000, 2, 125], [11025, 3, 61], [1, 1, 3601], [3, 1, 200],
  [7, 1, 61], [100, 1, 3600], [1000, 1, 3601], [16000, 2, 61], [16000, 1, 0.0000625],
]) {
  addRecipe({ rate, channels, seed: rate + channels, parts: [["noise", frames(rate, seconds * 0.4), 4000], ["zero", frames(rate, 0.3)], ["noise", frames(rate, seconds * 0.6), 4000]] });
}
addRecipe({ rate: 16000, channels: 2, seed: 9, parts: [["clip", "video-horse", 3, 4], ["zero", frames(16000, 0.6)], ["clip", "video-scores", 1, 2], ["zero", frames(16000, 0.6)], ["clip", "video-date", 5, 4], ["noise", frames(16000, 40), 5]] });

const audioOf = new Map(recipes.map((r) => [r, synth(r)]));
const windowsOf = new Map();
for (const recipe of recipes) {
  record("plan_audio_windows", [recipe], () => {
    const windows = ts.planAudioWindows(audioOf.get(recipe));
    windowsOf.set(recipe, windows);
    return windows;
  });
}

// slicePcmWindow and encodePcmWindow: the bytes as a sha256, and every range check.
const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");
const sliceRecipes = [
  addRecipe({ rate: 16000, channels: 1, seed: 5, parts: [["clip", "kokoro-morning", 1, 1]] }),
  addRecipe({ rate: 44100, channels: 2, seed: 6, parts: [["noise", 1000, 30000]] }),
  addRecipe({ rate: 8000, channels: 3, seed: 7, parts: [["square", 99, 32767, 10]] }),
];
for (const recipe of sliceRecipes) {
  const audio = synth(recipe);
  const n = audio.frameCount;
  for (const [start, end] of [[0, n], [0, 1], [n - 1, n], [1, n - 1], [17, 4000], [0, 0], [5, 5], [6, 5], [0, n + 1], [n, n + 1], [n + 3, n + 9], [Math.floor(n / 3), Math.floor((2 * n) / 3)]]) {
    if (end > start && end <= n && end - start > 50_000 && recipe.rate !== 16000) continue;
    record("slice_pcm_window", [recipe, { startSample: start, endSample: end }], () => {
      const bytes = ts.slicePcmWindow(audio, { startSample: start, endSample: end });
      return { length: bytes.length, sha256: sha(bytes) };
    });
    record("encode_pcm_window", [recipe, { startSample: start, endSample: end }], () => {
      const bytes = ts.encodePcmWindow(audio, { startSample: start, endSample: end });
      return { length: bytes.length, sha256: sha(bytes) };
    });
  }
}

// planSeamGeometry over real window plans, as the loop calls it, and over arbitrary ranges.
{
  const random = prng(11);
  const int = (lo, hi) => lo + Math.floor(random() * (hi - lo + 1));
  for (const windows of windowsOf.values()) {
    for (let i = 1; i < windows.length; i++) {
      record("plan_seam_geometry", [windows[i - 1], windows[i], false], () => ts.planSeamGeometry(windows[i - 1], windows[i], false));
      const prefixEnd = int(windows[i].startSample - 20, windows[i].endSample + 20);
      record("plan_seam_geometry", [{ startSample: 0, endSample: prefixEnd }, windows[i], true], () => ts.planSeamGeometry({ startSample: 0, endSample: prefixEnd }, windows[i], true));
    }
  }
  for (let k = 0; k < 400; k++) {
    const scale = [3, 40, 16000 * 60][k % 3];
    const ws = int(0, scale), cs = ws + int(0, Math.max(1, scale / 10)), ce = cs + int(0, scale), we = ce + int(0, Math.max(1, scale / 10));
    const ps = int(0, ws + scale / 5), pe = Math.max(0, ps + int(-2, scale));
    const window = { index: 1, startSample: ws, endSample: we, coreStartSample: cs, coreEndSample: ce, sampleRate: 16000, cutKind: "silence" };
    const previous = { startSample: ps, endSample: pe };
    const resumed = k % 4 !== 0;
    record("plan_seam_geometry", [previous, window, resumed], () => ts.planSeamGeometry(previous, window, resumed));
  }
}

// englishIntegerToken and seamComparisonKey, with the JavaScript text traps.
const TOKENS = [
  "zero", "one", "nine", "ten", "eleven", "nineteen", "twenty", "ninety", "twenty-one", "ninety-nine", "seventy-seven",
  "twenty-zero", "twenty-ten", "twenty-eleven", "one-twenty", "twenty-twenty", "a-b", "hundred", "thousand", "twentyone",
  "0", "1", "9", "10", "42", "99", "100", "007", "07", "00", "1.5", "1,000", "-1", "+1", "1st", "21st", "2nd",
  "Twenty-One", "TWENTY", "Seven.", "seven,", "seven;", "seven:", "seven!", "seven?", "(seven)", "\"seven\"", "'seven'",
  "“seven”", "‘seven’", "[seven]", "{seven}", "((seven))", "seven).", "seven”.", "seven’s", "seven's", "seven-",
  "-seven", "seven--one", "twenty–one", "twenty—one", "twenty_one", "twenty one", " seven ", "\tseven\n", " seven",
  "﻿seven", "​seven", "seven ", "ＴＷＥＮＴＹ", "ｔｗｅｎｔｙ－ｏｎｅ", "１２", "²", "①", "ﬁve", "ⅰ", "Ⅻ",
  "İ", "K", "Kelvin", "ΣΟΦΟΣ", "ß", "trente", "vingt-et-un", "dix-sept", "cinq", "", " ", ".", "...", "'", "–",
  "constructor", "twenty-constructor", "constructor-one", "constructor-constructor", "constructor-zero", "constructor-ten", "tostring", "twenty-__proto__", "prototype", "valueof",
  "hello", "Hello,", "don't", "don’t", "rock'n'roll", "co-op", "U.S.", "e.g.", "naïve", "café", "日本", "٣", "๓", "๑๒",
  "x²", "3½", "½", "AI", "GPT-4", "4o", "COVID-19", "2026", "1995", "$5", "5%", "5,", "(5)", "[5]", "“5”", "#5",
];
for (const token of TOKENS) {
  record("english_integer_token", [token], () => ts.englishIntegerToken(token) ?? null);
  for (const language of ["en", "en-US", "EN", "en_US", "eng", "fr", "", null]) {
    record("seam_comparison_key", [token, language], () => ts.seamComparisonKey(token, language ?? undefined));
  }
}

// mergeAlignedWindows: two aligned views of one utterance around a seam, then perturbed.
{
  const random = prng(29);
  const pick = (items) => items[Math.floor(random() * items.length)];
  const round = (value) => Math.round(value * 1e6) / 1e6;
  const VOCAB = ["the", "model", "scores", "sixty", "one", "which", "is", "point", "above", "and", "Google", "released",
    "Gemini", "four", "Neon,", "a", "mid", "tier", "model.", "It", "twenty-one", "21", "twenty", "1", "seven", "7", "(7)",
    "seven,", "don't", "don’t", "“quoted”", "U.S.", "—", "...", "well", "well,", "Well.", "ok", "café", "naïve", "١", "ＯＫ"];
  const NUMBER_SWAPS = { "twenty-one": "21", "21": "twenty-one", "one": "1", "1": "one", "seven": "7", "7": "seven", "(7)": "seven", "four": "4" };
  const word = (text, startTime, endTime) => ({ type: "word", text, startTime: round(startTime), endTime: round(endTime) });
  const triples = (words) => words.map((w) => [w.text, w.startTime, w.endTime]);
  const mergeCase = (left, right, bounds) => {
    const args = [triples(left), triples(right), bounds];
    record("merge_aligned_windows", args, () => {
      const merged = ts.mergeAlignedWindows(left, right, bounds);
      return { ...merged, words: merged.words.map((w) => { const l = left.indexOf(w); return l >= 0 ? `L${l}` : `R${right.indexOf(w)}`; }) };
    });
  };
  for (let k = 0; k < 1200; k++) {
    // The utterance.
    const count = 6 + Math.floor(random() * 24);
    const truth = [];
    let t = random() * 3;
    for (let i = 0; i < count; i++) {
      const length = 0.08 + random() * 0.6;
      truth.push(word(pick(VOCAB), t, t + length));
      t += length + (random() < 0.2 ? random() * 1.5 : random() * 0.12);
    }
    const total = t;
    const width = pick([0.5, 1.5, 2, 3, 4, 4, 4, 4, 6, 12]);
    const start = round(random() * Math.max(0.1, total - width));
    const end = round(start + width);
    const boundaryTime = random() < 0.08
      ? pick([start, end, round(start - 0.01), round(end + 0.5)])
      : pick([round((start + end) / 2), round(start + random() * width)]);
    const reach = () => (random() < 0.8 ? 0 : random() * 1.5);
    let left = truth.filter((w) => (w.startTime + w.endTime) / 2 <= end + reach()).map((w) => ({ ...w }));
    let right = truth.filter((w) => (w.startTime + w.endTime) / 2 >= start - reach()).map((w) => ({ ...w }));
    // Perturbations, several per case.
    const jitter = pick([0, 0, 0, 0.01, 0.02, 0.05, 0.1, 0.2, 0.3, 0.7]);
    right = right.map((w) => { const d = (random() - 0.5) * 2 * jitter; return word(w.text, Math.max(0, w.startTime + d), Math.max(0, w.endTime + d)); });
    const edits = random() < 0.4 ? 0 : Math.floor(random() * 4);
    for (let e = 0; e < edits; e++) {
      const side = random() < 0.5 ? left : right;
      if (!side.length) continue;
      const at = Math.floor(random() * side.length);
      const op = pick(["drop", "swap", "substitute", "duplicate", "number", "stretch", "shift"]);
      if (op === "drop") side.splice(at, 1);
      else if (op === "swap" && at + 1 < side.length) [side[at].text, side[at + 1].text] = [side[at + 1].text, side[at].text];
      else if (op === "substitute") side[at] = word(pick(VOCAB), side[at].startTime, side[at].endTime);
      else if (op === "duplicate") side.splice(at, 0, word(side[at].text, side[at].startTime, side[at].endTime));
      else if (op === "number") side[at] = word(NUMBER_SWAPS[side[at].text] ?? side[at].text, side[at].startTime, side[at].endTime);
      else if (op === "stretch") side[at] = word(side[at].text, side[at].startTime, side[at].endTime + random() * 0.9);
      else if (op === "shift") side[at] = word(side[at].text, side[at].startTime + 0.3, side[at].endTime + 0.3);
    }
    if (random() < 0.02) left = [];
    if (random() < 0.02) right = [];
    const bounds = { overlapStartTime: start, overlapEndTime: end, boundaryTime };
    const roll = random();
    if (roll < 0.15) bounds.silenceVerified = true;
    else if (roll < 0.2) bounds.silenceVerified = false;
    const languageRoll = random();
    if (languageRoll < 0.6) bounds.language = "en";
    else if (languageRoll < 0.7) bounds.language = "en-GB";
    else if (languageRoll < 0.8) bounds.language = "fr";
    mergeCase(left, right, bounds);
  }
  // Hand-made seams: silence, invalid bounds, the 300-word cap, splice-gap choice and right continuation.
  const ws = (texts, from, step = 0.4, length = 0.3) => texts.map((text, i) => word(text, from + i * step, from + i * step + length));
  const L = ws(["we", "went", "to", "the", "park", "today"], 0);
  const R = ws(["to", "the", "park", "today", "and", "played"], 0.8);
  for (const bounds of [
    { overlapStartTime: 0.7, overlapEndTime: 2.4, boundaryTime: 1.5, language: "en" },
    { overlapStartTime: 2.4, overlapEndTime: 0.7, boundaryTime: 1.5 },
    { overlapStartTime: 0.7, overlapEndTime: 0.7, boundaryTime: 0.7 },
    { overlapStartTime: 0.7, overlapEndTime: 2.4, boundaryTime: 2.41 },
    { overlapStartTime: 0.7, overlapEndTime: 2.4, boundaryTime: 0.69 },
    { overlapStartTime: 0.7, overlapEndTime: 2.4, boundaryTime: 0.7 },
    { overlapStartTime: 0.7, overlapEndTime: 2.4, boundaryTime: 2.4 },
    { overlapStartTime: 0.7, overlapEndTime: 2.4, boundaryTime: 1e308 * 10 },
  ]) {
    if (!Number.isFinite(bounds.boundaryTime)) continue;
    mergeCase(L, R, bounds);
  }
  for (const silenceVerified of [true, false, undefined]) {
    for (const [left, right] of [
      [ws(["a", "b"], 0), ws(["c", "d"], 5)],
      [ws(["a", "b"], 0, 0.4, 2.5), ws(["c", "d"], 5)],
      [ws(["a", "b"], 0), ws(["c", "d"], 2.5)],
      [[], ws(["c", "d"], 5)],
      [ws(["a", "b"], 0), []],
      [[], []],
      [ws(["...", "—"], 2.6), ws(["!", "?"], 3)],
    ]) {
      const bounds = { overlapStartTime: 2, overlapEndTime: 4.5, boundaryTime: 3 };
      if (silenceVerified !== undefined) bounds.silenceVerified = silenceVerified;
      mergeCase(left, right, bounds);
    }
  }
  const many = (n, from) => Array.from({ length: n }, (_, i) => word(`w${i % 7}`, from + i * 0.01, from + i * 0.01 + 0.005));
  for (const n of [299, 300, 301]) mergeCase(many(n, 0), many(n, 0), { overlapStartTime: 0, overlapEndTime: n * 0.01, boundaryTime: n * 0.005 });
  // Matching words whose alignments overlap, so the nearest anchor is not a compatible splice.
  mergeCase(
    [word("one", 0, 0.5), word("two", 0.6, 1.4), word("three", 1.5, 2), word("four", 2.1, 2.6)],
    [word("one", 0.05, 0.5), word("two", 0.62, 1.2), word("three", 1.2, 2.1), word("four", 2.1, 2.5), word("five", 2.6, 3)],
    { overlapStartTime: 0, overlapEndTime: 2.7, boundaryTime: 1.3, language: "en" },
  );
  // A wide gap after the nearest anchor, where a farther anchor gives a coverage-safe splice.
  mergeCase(
    [word("a", 0, 0.2), word("b", 0.3, 0.5), word("c", 0.6, 0.8), word("d", 2.5, 2.7)],
    [word("a", 0, 0.2), word("b", 0.3, 0.5), word("c", 0.6, 0.8), word("d", 2.5, 2.7), word("e", 2.8, 3)],
    { overlapStartTime: 0, overlapEndTime: 2.8, boundaryTime: 0.7, language: "fr" },
  );
}

// planTranscriptAlignment, already ported in learning_asr.rs.
{
  const random = prng(41);
  const words = ["Good", "morning.", "Let", "us", "practice", "speaking", "English", "together.", "It's", "twenty-one", "1995", "$5"];
  for (let k = 0; k < 500; k++) {
    const sampleRate = [16000, 16000, 8000, 44100][k % 4];
    const duration = [5, 30, 59, 61, 90, 200, 600][Math.floor(random() * 7)];
    const frameCount = Math.round(duration * sampleRate) + Math.floor(random() * 3) - 1;
    const segments = [];
    let t = random() * 2;
    const count = Math.floor(random() * 30);
    for (let i = 0; i < count && t < duration + 1; i++) {
      const length = [0.5, 3, 8, 8, 8, 20, 20, 44, 59.9, 60.1, 70][Math.floor(random() * 11)] * random();
      const text = Array.from({ length: 1 + Math.floor(random() * 6) }, () => words[Math.floor(random() * words.length)]).join(" ");
      const start = Math.round(Math.max(0, t + (random() < 0.06 ? -random() * 2 : 0)) * 1000) / 1000;
      segments.push({ text, start, end: Math.round((start + Math.max(0.01, length)) * 1000) / 1000 });
      t = start + length + (random() < 0.3 ? random() * 3 : random() * 0.2);
    }
    const joined = segments.map((s) => s.text).join(" ");
    const transcript = random() < 0.05 ? `${joined} extra` : random() < 0.1 ? joined.toUpperCase().replace(/\s+/g, "  ") : joined;
    const args = [{ transcript, segments }, { sampleRate, frameCount }];
    record("plan_transcript_alignment", args, () => ts.planTranscriptAlignment(args[0], { ...args[1], channels: 1, blockAlign: 2, pcm: Buffer.alloc(0) }) ?? null);
  }
  for (const [segments, frameCount] of [
    [[{ text: "Long talk", start: 0, end: 270 }], 270 * 16000],
    [[{ text: "a", start: 0, end: 60 }], 60 * 16000],
    [[{ text: "a", start: 0, end: 60.0001 }], 61 * 16000],
    [[{ text: "a", start: 0, end: 30 }, { text: "b", start: 29.96, end: 60.01 }], 61 * 16000],
    [[{ text: "a", start: 0, end: 30 }, { text: "b", start: 29.98, end: 45 }], 61 * 16000],
    [[{ text: "a", start: 1, end: 2 }, { text: "b", start: 0.96, end: 3 }], 4 * 16000],
    [[{ text: "a", start: 1, end: 2 }, { text: "b", start: 0.97, end: 3 }], 4 * 16000],
    [[{ text: "a", start: 1, end: 5.06 }], 5 * 16000],
    [[{ text: "a", start: 1, end: 5.05 }], 5 * 16000],
    [[], 5 * 16000],
  ]) {
    const transcript = segments.map((s) => s.text).join(" ");
    const args = [{ transcript, segments }, { sampleRate: 16000, frameCount }];
    record("plan_transcript_alignment", args, () => ts.planTranscriptAlignment(args[0], { ...args[1], channels: 1, blockAlign: 2, pcm: Buffer.alloc(0) }) ?? null);
  }
}

// The whole-audio gate: provider.preferWhole && prepareWhole && duration <= 3601 (ipc.ts always passes prepareWhole).
{
  const configs = {
    local_server: (model) => ({ localServer: { baseUrl: "http://127.0.0.1:15001/v1", model } }),
    openai: (model) => ({ openai: { key: "k", model } }),
    mai_transcribe: () => ({ mai: { key: "k" } }),
    cloudflare_workers_ai: () => ({ cloudflare: { baseUrl: "https://example.workers.dev", token: "t" } }),
  };
  const models = {
    local_server: ["mlx-community/nemotron-3.5-asr-streaming-0.6b", "whisper-1", "nemotron-asr"],
    openai: ["whisper-1", "gpt-transcribe", "", "WHISPER-1", " Whisper-1 "],
    mai_transcribe: [""],
    cloudflare_workers_ai: [""],
  };
  for (const [service, list] of Object.entries(models)) {
    for (const model of list) {
      const provider = ts.createLearningAsrProvider(service, configs[service](model));
      for (const duration of [0.5, 60, 270.876, 3600, 3601, 3601.0000625, 7200]) {
        record("prefer_whole", [service, model, duration], () => provider.preferWhole && duration <= 3601);
      }
    }
  }
}

mkdirSync(outDir, { recursive: true });
writeFileSync(path.join(outDir, "cases.jsonl"), lines.join("\n") + "\n");
console.log(Object.entries(counts).map(([fn, n]) => `${fn}: ${n}`).join("\n"));
console.log(`total: ${lines.length}`);

// ---------------------------------------------------------------------------------------------------------------
// hasDetectedSpeech: echogarden's own webrtc flags and Silero probabilities per frame, and the real speech-coverage.ts
// answer, for 16 kHz mono recipe clips cut with encodePcmWindow. Output: vad.json [{recipe, range, webrtc, silero,
// hasDetectedSpeech}], webrtc as a string of 0/1 per 30 ms frame, silero one probability per 90 ms frame.
// ---------------------------------------------------------------------------------------------------------------
{
  const eg = (file) => pathToFileURL(path.join(root, "node_modules/echogarden/dist", file)).href;
  const { setGlobalOption } = await import(eg("api/GlobalOptions.js"));
  const { ensureRawAudio } = await import(eg("audio/AudioUtilities.js"));
  const { loadPackage } = await import(eg("utilities/PackageManager.js"));
  const WebRtcVAD = await import(eg("voice-activity-detection/WebRtcVAD.js"));
  const SileroVAD = await import(eg("voice-activity-detection/SileroVAD.js"));
  // The ffmpeg Electron gives echogarden (src/main/echogarden.ts).
  const { createRequire } = await import("node:module");
  setGlobalOption("ffmpegPath", createRequire(import.meta.url)(path.join(root, "node_modules/ffmpeg-static")));
  const modelPath = path.join(await loadPackage("silero-vad"), "silero-vad.onnx");
  // speech-coverage.ts bundled with echogarden left external, written inside enjoy/ so it resolves node_modules.
  const bundle = path.join(root, ".learning-asr-vad.bundle.mjs");
  let hasDetectedSpeech;
  try {
    await build({ entryPoints: [path.join(root, "src/main/learning-asr/speech-coverage.ts")], outfile: bundle, bundle: true, platform: "node", format: "esm", packages: "external", logLevel: "error" });
    ({ hasDetectedSpeech } = await import(pathToFileURL(bundle).href));
  } finally {
    await rm(bundle, { force: true });
  }
  const s = (seconds) => frames(16000, seconds);
  const clip = (name, num = 1, den = 1) => ({ rate: 16000, channels: 1, seed: 3, parts: [["clip", name, num, den]] });
  const vadCases = [];
  for (const name of clipNames) vadCases.push([clip(name), null]);
  for (const den of [20, 100, 200, 500]) vadCases.push([clip("kokoro-morning", 1, den), null]);
  vadCases.push([clip("video-scores", 1, 100), null]);
  for (const recipe of [
    { rate: 16000, channels: 1, seed: 1, parts: [["zero", s(2)]] },
    { rate: 16000, channels: 1, seed: 2, parts: [["noise", s(2), 300]] },
    { rate: 16000, channels: 1, seed: 4, parts: [["noise", s(2), 3000]] },
    { rate: 16000, channels: 1, seed: 5, parts: [["square", s(2), 8000, 36]] },
    { rate: 16000, channels: 1, seed: 6, parts: [["zero", s(2)], ["clip", "video-intro", 1, 1], ["noise", s(1.5), 200]] },
    { rate: 16000, channels: 1, seed: 7, parts: [["noise", s(1), 40], ["clip", "kokoro-questions", 1, 3], ["zero", s(0.95)]] },
  ]) vadCases.push([recipe, null]);
  for (const [name, at] of [["video-intro", 2.5], ["video-horse", 6], ["kokoro-questions", 1.2], ["video-date", 0]]) {
    for (const seconds of [4, 0.3, 0.25, 0.1, 0.03, 0.01]) {
      vadCases.push([clip(name), { startSample: s(at), endSample: s(at) + s(seconds) }]);
    }
  }
  const out = [];
  for (const [recipe, range] of vadCases) {
    const audio = synth(recipe);
    const wav = ts.encodePcmWindow(audio, range ?? { startSample: 0, endSample: audio.frameCount });
    const bytes = new Uint8Array(wav);
    const duration = (wav.length - 44) / 2 / 16000;
    const raw = await ensureRawAudio(await ensureRawAudio(bytes), 16000, 1);
    const webrtc = await WebRtcVAD.detectVoiceActivity(raw, 30);
    const silero = await SileroVAD.detectVoiceActivity(raw, modelPath, 90, []);
    out.push({ recipe, range, webrtc: webrtc.join(""), silero: Array.from(silero), hasDetectedSpeech: await hasDetectedSpeech(bytes, duration) });
  }
  writeFileSync(path.join(outDir, "vad.json"), JSON.stringify(out) + "\n");
  console.log(`vad: ${out.length} clips, ${out.filter((c) => c.hasDetectedSpeech).length} with speech`);
}
