// Records echogarden's real DTW word alignment, with the options Enjoy passes, for the Rust port (W5.1).
// Usage: node scripts/alignment-record.mjs             record every case in rust/app-cases/alignment/cases.json
//        node scripts/alignment-record.mjs --prepare   first cut the speech clips and synthesize the clean ones
//        node scripts/alignment-record.mjs --dump DIR  also write echogarden's 16 kHz eSpeak reference WAVs to DIR
// Output: rust/app-cases/alignment/<name>.recorded.json with the word timeline `align` returns and the eSpeak
// reference timeline it aligned against (the reference explains a Rust difference before the DTW does).
// --prepare reads the local library (videos, a copy of enjoy_database_dev.sqlite) and the Kokoro server; it never writes
// the library, and keeps clips that already exist so recorded cases stay stable.
import { copyFile, mkdtemp, readFile, writeFile, rm } from "node:fs/promises";
import { existsSync } from "node:fs";
import { execFileSync } from "node:child_process";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { align } from "echogarden/dist/api/Alignment.js";
import { createAlignmentReferenceUsingEspeak } from "echogarden/dist/alignment/SpeechAlignment.js";
import { encodeRawAudioToWave } from "echogarden/dist/audio/AudioUtilities.js";

const root = path.resolve(import.meta.dirname, "..");
const casesDir = path.join(root, "rust/app-cases/alignment");
const casesFile = path.join(casesDir, "cases.json");
const library = path.join(os.homedir(), "Documents/EnjoyLibrary/local");
const KOKORO = "http://localhost:15002/v1/audio/speech";
// Same options as alignStudyWindow (src/main/learning-asr/alignment.ts) for the primary DTW pass.
const ENJOY_OPTIONS = { crop: false, engine: "dtw", dtw: { phoneAlignmentMethod: "dtw" } };

// Video windows: the first word starting at or after `from` seconds, extended to at least `seconds`.
const VIDEO_WINDOWS = [
  { name: "video-intro", from: 0, seconds: 8 },
  { name: "video-date", from: 64, seconds: 9 },
  { name: "video-horse", from: 225.4, seconds: 13 },
  { name: "video-scores", from: 101.3, seconds: 12 },
];
const SYNTHESIZED = [
  { name: "kokoro-numbers", voice: "af_heart", text: "In 1995, the company earned $5 million. Dr. Smith read the report, and she didn't like it." },
  { name: "kokoro-questions", voice: "am_michael", text: "Can you hear me now? Good morning, everyone. Let us practice speaking English together, one sentence at a time." },
  { name: "kokoro-morning", voice: "bf_emma", text: "Good morning. Let us practice speaking English together. Reading aloud every day builds confidence." },
];

function ffmpeg(args) {
  execFileSync("ffmpeg", ["-v", "error", "-y", ...args], { stdio: ["ignore", "ignore", "inherit"] });
}

async function prepare() {
  const video = path.join(library, "videos");
  const file = execFileSync("ls", [video]).toString().split("\n").find((name) => name.endsWith(".mp4"));
  if (!file) throw new Error(`no .mp4 in ${video}`);
  const md5 = file.split(".")[0];
  const tmp = await mkdtemp(path.join(os.tmpdir(), "alignment-record-"));
  const dbCopy = path.join(tmp, "db.sqlite");
  await copyFile(path.join(library, "enjoy_database_dev.sqlite"), dbCopy);
  const db = new DatabaseSync(dbCopy, { readOnly: true });
  const row = db.prepare(`select t.result from transcriptions t join videos v on t.target_id = v.id
    where v.md5 = ? and t.state = 'finished'`).get(md5);
  db.close();
  await rm(tmp, { recursive: true });
  if (!row) throw new Error(`no finished transcription for video ${md5}`);
  const words = JSON.parse(row.result).timeline.flatMap((sentence) => sentence.timeline);

  const cases = [];
  for (const window of VIDEO_WINDOWS) {
    let first = words.findIndex((word) => word.startTime >= window.from);
    let last = first;
    while (last + 1 < words.length && words[last].endTime - words[first].startTime < window.seconds) last++;
    // Cut in the middle of the pause around the words, at most 0.3 s away from them.
    const before = first > 0 ? words[first - 1].endTime : 0;
    const after = last + 1 < words.length ? words[last + 1].startTime : words[last].endTime + 0.3;
    const start = Math.max(before, words[first].startTime - 0.3, (before + words[first].startTime) / 2);
    const end = Math.min(after, words[last].endTime + 0.3, (words[last].endTime + after) / 2);
    const wav = `${window.name}.wav`;
    if (!existsSync(path.join(casesDir, wav))) ffmpeg(["-ss", start.toFixed(3), "-to", end.toFixed(3), "-i", path.join(video, file), "-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", path.join(casesDir, wav)]);
    const transcript = words.slice(first, last + 1).map((word) => word.text.trim()).join(" ");
    cases.push({ name: window.name, wav, language: "en", transcript, source: `videos/${file} ${start.toFixed(3)}-${end.toFixed(3)} s, transcript from its finished transcription` });
  }
  for (const clip of SYNTHESIZED) {
    const wav = `${clip.name}.wav`;
    if (!existsSync(path.join(casesDir, wav))) {
      const response = await fetch(KOKORO, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ model: "kokoro", voice: clip.voice, input: clip.text, response_format: "wav" }),
      });
      if (!response.ok) throw new Error(`Kokoro ${response.status}: ${await response.text()}`);
      const raw = path.join(os.tmpdir(), `${clip.name}.kokoro.wav`);
      await writeFile(raw, Buffer.from(await response.arrayBuffer()));
      ffmpeg(["-i", raw, "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", path.join(casesDir, wav)]);
      await rm(raw);
    }
    cases.push({ name: clip.name, wav, language: "en", transcript: clip.text, source: `Kokoro ${clip.voice} on the local server` });
  }
  await writeFile(casesFile, `${JSON.stringify(cases, null, 2)}\n`);
}

// Keep the Timeline shape echogarden returns; round times to the microsecond so diffs stay readable.
function timeline(entries) {
  return entries.map(({ type, text, startTime, endTime, startOffsetUtf16, endOffsetUtf16, timeline: children }) => ({
    type, text,
    startTime: Math.round(startTime * 1e6) / 1e6,
    endTime: Math.round(endTime * 1e6) / 1e6,
    ...(startOffsetUtf16 === undefined ? {} : { startOffsetUtf16, endOffsetUtf16 }),
    ...(children ? { timeline: timeline(children) } : {}),
  }));
}

// Runs one part in this (fresh) process and prints it as JSON.
async function recordPart(name, part, dumpDir) {
  const item = JSON.parse(await readFile(casesFile, "utf8")).find((c) => c.name === name);
  if (part === "align") {
    // Enjoy hands echogarden the WAV bytes (encodePcmWindow), which it decodes with ffmpeg.
    const audio = new Uint8Array(await readFile(path.join(casesDir, item.wav)));
    const result = await align(audio, item.transcript, { ...ENJOY_OPTIONS, language: item.language });
    return { language: result.language, wordTimeline: timeline(result.wordTimeline) };
  }
  const reference = await createAlignmentReferenceUsingEspeak(item.transcript, "en-US", { paragraphBreaks: "double", whitespace: "collapse" }, undefined, false, false);
  if (dumpDir) await writeFile(path.join(dumpDir, `${item.name}.reference.wav`), encodeRawAudioToWave(reference.referenceRawAudio, 32, 3));
  return { voice: reference.espeakVoice, samples: reference.referenceRawAudio.audioChannels[0].length, wordTimeline: timeline(reference.referenceTimeline) };
}

// eSpeak carries synthesis state (wave phase, pitch flutter) from one utterance into the next and moves
// word times by milliseconds, so every part runs in a fresh process, like the first alignment after launch.
async function record(dumpDir) {
  const cases = JSON.parse(await readFile(casesFile, "utf8"));
  const version = JSON.parse(await readFile(path.join(root, "node_modules/echogarden/package.json"), "utf8")).version;
  const run = (name, part) => JSON.parse(execFileSync(process.execPath, [import.meta.filename, "--part", name, part, ...(dumpDir ? ["--dump", dumpDir] : [])], { stdio: ["ignore", "pipe", "ignore"], maxBuffer: 1 << 28 }).toString());
  for (const item of cases) {
    const result = run(item.name, "align");
    const reference = run(item.name, "reference");
    const recorded = {
      name: item.name,
      echogarden: version,
      options: { ...ENJOY_OPTIONS, language: item.language },
      language: result.language,
      transcript: item.transcript,
      reference,
      wordTimeline: result.wordTimeline,
    };
    await writeFile(path.join(casesDir, `${item.name}.recorded.json`), `${JSON.stringify(recorded, null, 1)}\n`);
    console.log(`${item.name}: ${result.wordTimeline.length} words, reference ${reference.samples} samples, voice ${reference.voice}`);
  }
}

const args = process.argv.slice(2);
const dump = args.indexOf("--dump");
const dumpDir = dump >= 0 ? path.resolve(args[dump + 1]) : undefined;
const part = args.indexOf("--part");
if (part >= 0) {
  // echogarden logs to stdout; keep only the JSON line for the parent.
  const log = console.log;
  console.log = () => {};
  process.stdout.write = ((write) => (chunk, ...rest) => (String(chunk).startsWith("{\"") ? write.call(process.stdout, chunk, ...rest) : true))(process.stdout.write);
  const result = await recordPart(args[part + 1], args[part + 2], dumpDir);
  console.log = log;
  console.log(JSON.stringify(result));
} else {
  if (args.includes("--prepare") || !existsSync(casesFile)) await prepare();
  await record(dumpDir);
}
