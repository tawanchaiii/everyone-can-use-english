// Records what the real `assessLocally` (src/main/pronunciation/local-assessment.ts) returns for a recording, for
// the Rust port (W5.2). The local ASR server is a mock that answers a fixed text, so the run is deterministic; the
// alignment is the real echogarden `align` the handler injects (src/main/db/handlers/pronunciation-assessments-handler.ts).
//
//   node scripts/pronunciation-record.mjs        (from enjoy/, with node_modules installed)
//
// Fixtures: the 16 kHz clips of rust/app-cases/alignment stand for the transcoded recording. Output:
// rust/app-cases/pronunciation/<name>.recorded.json and cases.json. Each case runs in a fresh process because
// eSpeak carries state between utterances (see alignment-record.mjs).
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile, mkdir } from "node:fs/promises";
import { createRequire } from "node:module";
import http from "node:http";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";
import { align } from "echogarden/dist/api/Alignment.js";
import { setGlobalOption } from "echogarden/dist/api/GlobalOptions.js";

const root = path.resolve(import.meta.dirname, "..");
const alignmentDir = path.join(root, "rust/app-cases/alignment");
const outDir = path.join(root, "rust/app-cases/pronunciation");
setGlobalOption("ffmpegPath", createRequire(import.meta.url)("ffmpeg-static"));

// `reference` is what the learner should say, `recognized` what the mock ASR hears.
const CASES = [
  { name: "exact", clip: "kokoro-morning", recognized: "Good morning. Let us practice speaking English together. Reading aloud every day builds confidence." },
  { name: "slips", clip: "video-date", recognized: "It is November twenty first, twenty twenty six and you are watching the code report Neon is Google's new middle model for coding agents knowledge work and science and one thing", reference: "It is November twenty third, twenty twenty six, and you're watching the code report in Neon is Google's new middle model for coding agents knowledge work and science, and one thing we immediately" },
  { name: "half", clip: "video-horse", recognized: "this horse doesn't include a giant schedule, which is great because last time I did this prompt on Gemini I had to spend weeks in recovery with my AI therapist. You're safe now the horse can't hurt you um" },
  { name: "numbers", clip: "kokoro-numbers", recognized: "In nineteen ninety five the company earned five million dollars. Doctor Smith read the report and she didn't like it", reference: "In 1995, the company earned $5 million. Dr. Smith read the report, and she didn't like it." },
];

async function load() {
  const temp = await mkdtemp(path.join(root, ".pronunciation-record-"));
  const output = path.join(temp, "local-assessment.mjs");
  await build({
    stdin: { contents: `export * from "./src/main/pronunciation/local-assessment.ts";`, resolveDir: root, loader: "ts" },
    alias: { "@": path.join(root, "src") },
    bundle: true,
    packages: "external",
    platform: "node",
    format: "esm",
    outfile: output,
    logLevel: "silent",
  });
  return { module: await import(pathToFileURL(output).href), temp };
}

async function recordCase(name) {
  const item = CASES.find((c) => c.name === name);
  const cases = JSON.parse(await readFile(path.join(alignmentDir, "cases.json"), "utf8"));
  const clip = cases.find((c) => c.name === item.clip);
  const wavPath = path.join(alignmentDir, clip.wav);
  const reference = item.reference ?? clip.transcript;
  const language = "en-US";
  const bytes = await readFile(wavPath);
  const durationSeconds = (bytes.length - 44) / 2 / 16000;
  const requests = [];
  const server = http.createServer((request, response) => {
    requests.push(request.url);
    request.resume();
    request.on("end", () => {
      response.setHeader("content-type", "application/json");
      response.end(JSON.stringify({ text: item.recognized, segments: [{ start: 0, end: durationSeconds, text: item.recognized }] }));
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { module, temp } = await load();
  try {
    const localServer = { baseUrl: `http://127.0.0.1:${server.address().port}/v1`, model: "nemotron-asr" };
    const result = await module.assessLocally({
      wavPath,
      reference,
      language,
      durationSeconds,
      localServer,
      align: async (filePath, transcript) =>
        (await align(filePath, transcript, { language, crop: false, engine: "dtw", dtw: { phoneAlignmentMethod: "dtw" } })).wordTimeline,
    });
    return {
      name,
      wav: `../alignment/${clip.wav}`,
      reference,
      language,
      durationSeconds,
      recognized: item.recognized,
      model: localServer.model,
      requests,
      result: { scores: result.scores, detail: result.detail },
    };
  } finally {
    server.close();
    await rm(temp, { recursive: true });
  }
}

async function recordAll() {
  await mkdir(outDir, { recursive: true });
  for (const item of CASES) {
    const out = JSON.parse(
      execFileSync(process.execPath, [import.meta.filename, "--case", item.name], { stdio: ["ignore", "pipe", "ignore"], maxBuffer: 1 << 26 }).toString(),
    );
    await writeFile(path.join(outDir, `${item.name}.recorded.json`), `${JSON.stringify(out, null, 1)}\n`);
    const s = out.result.scores;
    console.log(`${item.name}: ${JSON.stringify(s)}, ${out.result.detail.words.length} words`);
  }
  await writeFile(path.join(outDir, "cases.json"), `${JSON.stringify(CASES.map((c) => c.name), null, 1)}\n`);
}

const args = process.argv.slice(2);
if (args[0] === "--case") {
  // echogarden logs to stdout; keep only the JSON line for the parent.
  const log = console.log;
  console.log = () => {};
  process.stdout.write = ((write) => (chunk, ...rest) => (String(chunk).startsWith("{\"") ? write.call(process.stdout, chunk, ...rest) : true))(process.stdout.write);
  const result = await recordCase(args[1]);
  console.log = log;
  console.log(JSON.stringify(result));
  process.exit(0);
} else {
  await recordAll();
}
