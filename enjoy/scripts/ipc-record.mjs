// Records what the REAL Electron main-process DB handlers return, in plain Node (ADR-011).
// Usage: node scripts/ipc-record.mjs [namespace...]   (all namespaces when none)
// Input:  rust/app-cases/ipc/<ns>.cases.jsonl   {"name","channel","args"}
// Output: rust/app-cases/ipc/<ns>.recorded.jsonl
// Each namespace runs twice on a fresh database; fields that differ between runs are reported.
//
// Case conventions:
//  - A string arg "$result:<caseName>:<dot.path>" is replaced by that earlier case's result value.
//  - A string arg containing "$TMP" has it replaced by the run's temp dir. A WAV is at $TMP/fixtures/one-second.wav.
//  - {"$base64": "..."} becomes an ArrayBuffer; {"$uint8": "..."} becomes a Uint8Array (what the learning renderer sends). Fixtures: $TMP/fixtures/{one-second,two-seconds}.wav, sample.txt, unsupported.xyz.
//  - channel "@sql" runs args[0] (SQL) with args[1] (named replacements) straight on the database.
//    It seeds rows no IPC channel can create without ffmpeg/network (segments). Recorded like any case.
//  - channel "@wait" sleeps args[0] ms, so fire-and-forget work (video cover generation) reports its events in that case.
//  - Fixtures also include my_audio-clip2.wav, broken.mp3/.mp4 (not media), tiny.mp4 (rust/app-cases/ffmpeg/fixtures) and tiny2.mp4 (tiny.mp4 plus a `free` box, so another md5).
//  - The learning namespace runs the real LearningRuntime that db-connect opens, behind the real learning IPC guard;
//    every case's event comes from the pinned main frame, so the guard passes. Get the context with a "learning-context" case.
//  - Recorded output has the temp dir replaced by "$TMP"; nothing else is normalized.
import { mkdtemp, mkdir, copyFile, readdir, readFile, writeFile, rm, symlink, realpath } from "node:fs/promises";
import { readFileSync, readdirSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { createRequire } from "node:module";
import { build } from "esbuild";

const requireFromRoot = createRequire(import.meta.url);

// Fire-and-forget model hooks can reject after their row is gone (Electron only logs that); do not let it kill the recorder.
process.on("unhandledRejection", (e) => console.error("  (unhandled rejection in a model hook ignored:", e?.message ?? e, ")"));

const root = path.resolve(import.meta.dirname, "..");
const casesDir = path.join(root, "rust/app-cases/ipc");
const WAIT_MS = 60; // lets fire-and-forget model hooks (db-on-transaction) finish before events are read

// Modules that drag in Electron or native binaries and that no handler under test needs.
// shortcut: stubs export a no-op proxy per imported name; calling one at runtime returns undefined.
const STUB_FILES = ["settings", "logger", "window", "downloader", "youtubedr", "echogarden", "azure-speech-sdk", "azure-provider-secret", "proxy-agent", "pronunciation/local-assessment", "speech/provider", "speech/azure-config"].map((f) => path.join(root, "src/main", f));
const STUB_BARE = /^(electron|electron-log\/main|electron-settings|microsoft-cognitiveservices-speech-sdk|echogarden(\/.*)?)$/;

const sourceFiles = [];
(function walk(dir) {
  for (const entry of readdirSync(dir)) {
    const p = path.join(dir, entry);
    if (statSync(p).isDirectory()) walk(p);
    else if (/\.tsx?$/.test(entry)) sourceFiles.push(p);
  }
})(path.join(root, "src"));
const sourceText = sourceFiles.map((f) => readFileSync(f, "utf8")).join("\n");
const importedNames = (spec, tail = false) => {
  const names = new Set();
  const esc = spec.replace(/[.*+?^${}()|[\]\\/]/g, "\\$&");
  const re = new RegExp(`import\\s+(?:type\\s+)?([^;]*?)\\s+from\\s+["']${tail ? `[^"']*${esc}` : esc}["']`, "g");
  for (const m of sourceText.matchAll(re)) {
    for (const part of m[1].replace(/[{}]/g, ",").split(",")) {
      const n = part.trim().replace(/^type\s+/, "").split(/\s+as\s+/)[0].replace(/^\*\s*as\s+\w+$/, "");
      if (/^[A-Za-z_$][\w$]*$/.test(n) && n !== "type") names.add(n);
    }
  }
  return [...names];
};

const proxySrc = `const noop = () => undefined; const make = () => new Proxy(function () {}, { get: (t, k) => (k === "then" ? undefined : make()), apply: () => undefined, construct: () => make() });`;
const stubSource = (key, spec) => {
  const g = "globalThis.__ipc";
  if (key === "electron") {
    return `${proxySrc}
      export const ipcMain = { handle: (c, f) => ${g}.handlers.set(c, f), removeHandler: (c) => ${g}.handlers.delete(c), on() {}, once() {} };
      export const app = { isPackaged: false, getPath: (n) => ${g}.paths[n] ?? ${g}.paths.userData, getVersion: () => "0.0.0", getName: () => "Enjoy", on() {}, whenReady: async () => {}, getLocale: () => "en-US" };
      export const safeStorage = { isEncryptionAvailable: () => false };
      ${importedNames("electron").filter((n) => !["ipcMain", "app", "safeStorage"].includes(n)).map((n) => `export const ${n} = make();`).join("\n")}
      export default {};`;
  }
  if (key.endsWith("/settings.ts"))
    return `${proxySrc}
      const s = ${g}; const values = { "user.id": "local", library: s.library };
      export default { getSync: (k) => values[k], get: async (k) => values[k], setSync() {}, set: async () => {}, hasSync: (k) => k in values,
        libraryPath: () => s.library, cachePath: () => s.cache, userDataPath: () => s.userData, dbPath: () => s.dbPath,
        registerIpcHandlers() {}, ...Object.fromEntries(["apiUrl", "webApiUrl", "ffmpegConfig"].map((k) => [k, () => undefined])) };`;
  if (key.endsWith("/logger.ts"))
    return `const log = { info() {}, error() {}, warn() {}, debug() {}, verbose() {}, silly() {} }; log.scope = () => log; export default log;`;
  if (key.endsWith("/window.ts"))
    return `const main = { win: { webContents: { send: (...a) => ${g}.sendEvent(...a) }, isDestroyed: () => false } }; export default main;`;
  if (key.endsWith("/echogarden.ts")) {
    // The audio helpers recordings use are pure; load echogarden's own. shortcut: ensureRawAudio decodes WAV only (the real one shells out to ffmpeg for other formats).
    const utilities = pathToFileURL(requireFromRoot.resolve("echogarden/dist/audio/AudioUtilities.js")).href;
    return `${proxySrc}
      const spec = ${JSON.stringify(utilities)};
      const audio = await import(spec);
      const real = { encodeRawAudioToWave: audio.encodeRawAudioToWave, trimAudioStart: audio.trimAudioStart, trimAudioEnd: audio.trimAudioEnd, getRawAudioDuration: audio.getRawAudioDuration,
        ensureRawAudio: async (input) => audio.decodeWaveToRawAudio(input).rawAudio };
      export default new Proxy(real, { get: (t, k) => (k in t ? t[k] : make()) });`;
  }
  // generic stub: default export plus every named import found in the source tree
  const names = path.isAbsolute(key) ? importedNames("/" + path.basename(key).replace(/\.tsx?$/, ""), true) : importedNames(spec);
  return `${proxySrc}
    ${names.filter((n) => n !== "default").map((n) => `export const ${n} = make();`).join("\n")}
    export default make();`;
};

const stubPlugin = {
  name: "electron-shell-stubs",
  setup(b) {
    b.onResolve({ filter: STUB_BARE }, (a) => ({ path: a.path, namespace: "stub", pluginData: { spec: a.path } }));
    b.onResolve({ filter: /^(\.|@main\/|@\/main\/)/ }, async (a) => {
      if (a.pluginData?.skip) return undefined;
      const r = await b.resolve(a.path, { resolveDir: a.resolveDir, importer: a.importer, kind: a.kind, pluginData: { skip: true } });
      const base = r.path.replace(/\.tsx?$/, "").replace(/\/index$/, "");
      if (r.path && STUB_FILES.includes(base)) return { path: r.path, namespace: "stub", pluginData: { spec: a.path } };
      return r;
    });
    // Plain Node ESM needs file extensions on package subpaths (lodash/startCase); resolve them like require() does.
    b.onResolve({ filter: /^(@[^/]+\/[^/]+|[^@/.][^/]*)\/.+/ }, (a) => {
      if (/^(@\/|@main\/|@renderer\/|@commands)/.test(a.path)) return undefined;
      try { return { path: requireFromRoot.resolve(a.path), external: true }; } catch { return undefined; }
    });
    b.onLoad({ filter: /.*/, namespace: "stub" }, (a) => ({ contents: stubSource(a.path, a.pluginData.spec), loader: "js", resolveDir: root }));
  },
};

// One bundle per script run; each run imports a fresh copy so db singleton state (shuttingDown) starts clean.
async function bundle(dest) {
  await build({
    stdin: { contents: `export { default as db } from './src/main/db/index'; export { ipcMain } from 'electron'; export { registerLearningIpc } from './src/main/learning/ipc'; export { NativeLearningGeneration } from './src/main/learning/native-generation';`, resolveDir: root, loader: "ts" },
    bundle: true, platform: "node", format: "esm", outfile: dest, packages: "external", logLevel: "error", tsconfig: path.join(root, "tsconfig.json"),
    plugins: [stubPlugin],
  });
}

function makeWav(seconds = 1, rate = 16000) {
  const n = seconds * rate;
  const buf = Buffer.alloc(44 + n * 2);
  buf.write("RIFF", 0); buf.writeUInt32LE(36 + n * 2, 4); buf.write("WAVEfmt ", 8);
  buf.writeUInt32LE(16, 16); buf.writeUInt16LE(1, 20); buf.writeUInt16LE(1, 22);
  buf.writeUInt32LE(rate, 24); buf.writeUInt32LE(rate * 2, 28); buf.writeUInt16LE(2, 32); buf.writeUInt16LE(16, 34);
  buf.write("data", 36); buf.writeUInt32LE(n * 2, 40);
  for (let i = 0; i < n; i++) buf.writeInt16LE(Math.round(8000 * Math.sin((2 * Math.PI * 440 * i) / rate)), 44 + i * 2);
  return buf;
}

const getPath = (value, p) => p.split(".").filter(Boolean).reduce((v, k) => v?.[k], value);

function resolveArgs(args, results, tmp) {
  const sub = (v) => {
    if (typeof v === "string") {
      const m = /^\$result:([^:]+):(.*)$/.exec(v);
      if (m) return getPath(results.get(m[1]), m[2]);
      return v.replaceAll("$TMP", tmp);
    }
    if (Array.isArray(v)) return v.map(sub);
    if (v && typeof v === "object" && typeof v.$base64 === "string") return Uint8Array.from(Buffer.from(v.$base64, "base64")).buffer;
    if (v && typeof v === "object" && typeof v.$uint8 === "string") return Uint8Array.from(Buffer.from(v.$uint8, "base64"));
    if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, sub(x)]));
    return v;
  };
  return sub(args);
}

// structuredClone is what ipcMain.handle applies to a handler's return value.
// JSON then turns Dates into ISO strings; Set/Map (Sequelize internals) become arrays so they stay visible.
const toRenderer = (value) => {
  const json = JSON.stringify(structuredClone(value), function (k, v) {
    const raw = this[k];
    if (raw instanceof Set) return [...raw];
    if (raw instanceof Map) return [...raw];
    return v;
  });
  return json === undefined ? undefined : JSON.parse(json);
};

// learningGeneration: every native agent plays the conversation of fixtures/learning-generation.json, the same one the
// Rust replay's fixture ACP agent plays (scripts/fixtures/acp/learning-conversation.mjs), through the real MCP server.
// No speech is configured, so narration stages fail with speech_not_configured on both sides.
async function useFixtureAgents(runtime, NativeLearningGeneration) {
  const { learningConversation } = await import(pathToFileURL(path.join(root, "scripts/fixtures/acp/learning-conversation.mjs")).href);
  const script = JSON.parse(await readFile(path.join(casesDir, "fixtures/learning-generation.json"), "utf8"));
  const agent = (provider) => ({
    async run(request) {
      await learningConversation({ url: request.mcp.url, headers: { Authorization: `Bearer ${request.mcp.token}` }, script, signal: request.signal });
      return { provider, text: "fixture", images: [], model: null };
    },
  });
  const probe = async (provider) => ({ provider, executable: { path: "/fixture-agent" }, version: "1", authenticated: true, text: true, image: false, reason: null });
  runtime.generation = new NativeLearningGeneration(runtime, {
    probe,
    adapters: { codex: agent("codex"), claude: agent("claude") },
    imageProbe: async (provider) => ({ ...(await probe(provider)), text: false }),
    speechProviderFactory: async () => null,
  });
}

async function runNamespace(ns, bundleFile, runIndex) {
  const cases = (await readFile(path.join(casesDir, `${ns}.cases.jsonl`), "utf8")).split("\n").filter((l) => l.trim()).map((l) => JSON.parse(l));
  const tmp = await realpath(await mkdtemp(path.join(os.tmpdir(), "ipc-record-")));
  try {
    const library = path.join(tmp, "library"), userData = path.join(library, "local");
    await mkdir(path.join(userData, "backup"), { recursive: true });
    await mkdir(path.join(library, "cache"), { recursive: true });
    // The same bytes go next to the cases, so the Rust replay derives the same content ids.
    const tinyMp4 = await readFile(path.join(root, "rust/app-cases/ffmpeg/fixtures/tiny.mp4"));
    const fixtures = {
      "one-second.wav": makeWav(),
      "two-seconds.wav": makeWav(2),
      "my_audio-clip2.wav": makeWav(3),
      "broken.mp3": "not media\n",
      "broken.mp4": "not media\n",
      "tiny.mp4": tinyMp4,
      "tiny2.mp4": Buffer.concat([tinyMp4, Buffer.from([0, 0, 0, 8, 0x66, 0x72, 0x65, 0x65])]),
      "sample.txt": "Synthetic document for the IPC recorder.\n",
      "unsupported.xyz": "not a document\n",
    };
    for (const dir of [path.join(tmp, "fixtures"), path.join(casesDir, "fixtures")]) {
      await mkdir(dir, { recursive: true });
      for (const [name, bytes] of Object.entries(fixtures)) await writeFile(path.join(dir, name), bytes);
    }
    const work = path.join(tmp, "app");
    await mkdir(path.join(work, "migrations"), { recursive: true });
    await symlink(path.join(root, "node_modules"), path.join(work, "node_modules"));
    await writeFile(path.join(work, "package.json"), '{"type":"module"}');
    for (const f of await readdir(path.join(root, "src/main/db/migrations"))) if (f.endsWith(".js")) await copyFile(path.join(root, "src/main/db/migrations", f), path.join(work, "migrations", f));
    await copyFile(bundleFile, path.join(work, "subject.mjs"));

    let events = [];
    globalThis.__ipc = {
      handlers: new Map(), library, cache: path.join(library, "cache"), userData, dbPath: path.join(userData, "enjoy_database_dev.sqlite"),
      paths: { userData, documents: tmp, temp: tmp, downloads: tmp, appData: tmp, logs: tmp },
      sendEvent: (channel, ...args) => events.push({ channel, args }),
    };
    const { db, registerLearningIpc, NativeLearningGeneration } = await import(pathToFileURL(path.join(work, "subject.mjs")).href + `?run=${runIndex}`);
    db.registerIpcHandlers();
    // The renderer's main frame, as window.ts pins it for the learning guard.
    const mainFrameUrl = "http://localhost:1420/";
    const mainFrame = { url: mainFrameUrl, parent: null, routingId: 1 };
    mainFrame.top = mainFrame;
    const sender = { id: 1, isDestroyed: () => false, mainFrame, send: (channel, ...args) => events.push({ channel, args }), once() {}, removeListener() {} };
    registerLearningIpc({ webContents: sender }, mainFrameUrl, () => db.learning);
    const connected = await globalThis.__ipc.handlers.get("db-connect")({});
    if (connected.state !== "connected") throw new Error(`db-connect failed: ${connected.error}`);
    if (ns === "learningGeneration") await useFixtureAgents(db.learning, NativeLearningGeneration);
    events = [];

    const results = new Map();
    const lines = [];
    const event = { sender, senderFrame: mainFrame };
    for (const c of cases) {
      events = [];
      const args = resolveArgs(c.args ?? [], results, tmp);
      let out;
      try {
        let value;
        if (c.channel === "@wait") { await new Promise((r) => setTimeout(r, args[0])); value = null; }
        else if (c.channel === "@sql") value = await db.connection.query(args[0], { replacements: args[1] ?? {}, type: /^\s*select/i.test(args[0]) ? "SELECT" : undefined }).then((r) => (/^\s*select/i.test(args[0]) ? r : null));
        else {
          const fn = globalThis.__ipc.handlers.get(c.channel);
          if (!fn) throw new Error(`no handler registered for ${c.channel}`);
          value = await fn(event, ...args);
        }
        const result = toRenderer(value);
        results.set(c.name, result);
        out = { ok: true, result: result === undefined ? null : result };
      } catch (err) {
        out = { ok: false, error: err?.message ?? String(err) };
      }
      await new Promise((r) => setTimeout(r, WAIT_MS));
      out.events = events.map((e) => ({ channel: e.channel, args: toRenderer(e.args) }));
      lines.push({ name: c.name, channel: c.channel, args: c.args ?? [], ...out });
    }
    await db.shutdown();
    return lines.map((l) => JSON.stringify(l).replaceAll(tmp, "$TMP").replaceAll(tmp.replace(/^\/private/, ""), "$TMP"));
  } finally {
    await rm(tmp, { recursive: true, force: true });
  }
}

// JSON paths (relative to a case line) whose value differs between two runs.
function diffPaths(a, b, prefix = "") {
  if (JSON.stringify(a) === JSON.stringify(b)) return [];
  if (a && b && typeof a === "object" && typeof b === "object" && Array.isArray(a) === Array.isArray(b)) {
    const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
    return [...keys].flatMap((k) => diffPaths(a[k], b[k], prefix ? `${prefix}.${k}` : k));
  }
  return [prefix];
}

const all = (await readdir(casesDir)).filter((f) => f.endsWith(".cases.jsonl")).map((f) => f.replace(".cases.jsonl", "")).sort();
const wanted = process.argv.slice(2);
for (const ns of wanted) if (!all.includes(ns)) { console.error(`no case file for ${ns}; have: ${all.join(", ")}`); process.exit(2); }
const namespaces = wanted.length ? wanted : all;

const noiseByNs = new Map(); // namespace -> Map(channel -> Set(path))
const scratch = await mkdtemp(path.join(os.tmpdir(), "ipc-record-bundle-"));
let failed = false;
try {
  const bundleFile = path.join(scratch, "subject.mjs");
  await bundle(bundleFile);
  for (const ns of namespaces) {
    const first = await runNamespace(ns, bundleFile, 1);
    const second = await runNamespace(ns, bundleFile, 2);
    await writeFile(path.join(casesDir, `${ns}.recorded.jsonl`), first.join("\n") + "\n");
    const noisy = new Map(); // channel -> Set(path), array indexes written as N
    first.forEach((line, i) => {
      const a = JSON.parse(line), b = JSON.parse(second[i]);
      for (const p of diffPaths(a, b)) {
        if (!noisy.has(a.channel)) noisy.set(a.channel, new Set());
        noisy.get(a.channel).add(p.replace(/\.\d+(?=\.|$)/g, ".N"));
      }
    });
    noiseByNs.set(ns, noisy);
    const okCount = first.filter((l) => JSON.parse(l).ok).length;
    console.log(`${ns}: ${first.length} cases (${okCount} ok, ${first.length - okCount} error), ${[...noisy.values()].reduce((n, s) => n + s.size, 0)} noisy path(s)`);
    for (const [channel, paths] of noisy) console.log(`  ${channel}: ${[...paths].join(", ")}`);
    if (second.length !== first.length) failed = true;
  }
  if (!wanted.length) {
    // shortcut: NOISE.md is only rewritten by a full run, so a partial run cannot drop other namespaces.
    const rows = [...noiseByNs].flatMap(([ns, m]) => [...m].map(([channel, paths]) => `| ${ns} | \`${channel}\` | ${[...paths].map((p) => `\`${p}\``).join(", ")} |`));
    await writeFile(path.join(casesDir, "NOISE.md"), `# Noisy fields in the IPC recordings

Generated by \`node scripts/ipc-record.mjs\` (full run). Each namespace is recorded twice on a fresh database; these JSON paths
(relative to a recorded line, \`N\` = any array index) differ between the two runs. The recordings are NOT normalized:
the Rust replay must mask these paths (and compare everything else exactly). Values are random UUIDs (\`id\`) or wall-clock
times (\`createdAt\`, \`updatedAt\`, file birth/modified times). Ids derived from content (audio, segment, document) are stable.

Two kinds of noise:
- value noise: random UUIDs, wall-clock timestamps, file birth/modified times (mask the value, keep the key).
- order noise: \`events\` fired by fire-and-forget model hooks (chat/chat-member/chat-agent create and destroy) and \`members\` arrays
  (no ORDER BY, so UUID index order) can come back in a different order between runs. A path such as
  \`events.N.args.N.model\` or \`result.members.N.name\` listed here means the order moved, not the data: compare as a multiset.

${rows.length ? "| namespace | channel | noisy paths |\n|---|---|---|\n" + rows.join("\n") : "None."}
`);
  }
} finally {
  await rm(scratch, { recursive: true, force: true });
}
process.exit(failed ? 1 : 0);
