// Fixture check for the keyless local OpenAI-compatible TTS engine (`local_server`).
// `--live <baseUrl> <out.mp3>` additionally synthesizes through a real server.
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
const temp = await mkdtemp(path.join(root, ".tmp-local-server-tts-"));
const output = path.join(temp, "local-server-tts.mjs");
const tests = [];
const test = async (name, callback) => {
  await callback();
  tests.push(name);
};
const fixtureMp3 = Buffer.from([
  0x49, 0x44, 0x33, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
  0xff, 0xfb, 0x90, 0x64,
]);
const listen = async (server) => {
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return `http://127.0.0.1:${server.address().port}/v1`;
};
const close = (server) => new Promise((resolve) => {
  server.closeAllConnections?.();
  server.close(() => resolve());
});

try {
  await build({
    stdin: {
      contents: `export * from "./src/main/speech/provider.ts"; export * from "./src/lib/speech-models.ts"; export * from "./src/lib/provider-selection-migration.ts";`,
      resolveDir: root,
      loader: "ts",
    },
    bundle: true,
    packages: "external",
    platform: "node",
    format: "esm",
    outfile: output,
    logLevel: "silent",
  });
  const {
    createLocalServerSpeechProvider,
    createOpenAiSpeechProvider,
    resolveTtsModel,
    resolveSynthesisProviderSelection,
    LOCAL_TTS_SERVER_DEFAULTS,
  } = await import(`${pathToFileURL(output).href}?test=${Date.now()}`);
  const configuration = { engine: "local_server", model: "kokoro", voice: "af_heart" };

  await test("resolves local_server with any model and keeps openai/azure resolution", () => {
    assert.deepEqual(resolveTtsModel("local_server", " my-model "), {
      engine: "local_server", provider: "local_server", model: "my-model",
    });
    assert.equal(resolveTtsModel("openai", "tts-1").provider, "openai");
    assert.throws(() => resolveTtsModel("openai", "kokoro"), /not supported/);
    assert.equal(resolveSynthesisProviderSelection({ ...configuration }).status, "configured");
    assert.equal(LOCAL_TTS_SERVER_DEFAULTS.baseUrl, "http://127.0.0.1:15002/v1");
  });

  await test("posts model, voice, input and mp3 format to /audio/speech without Authorization", async () => {
    const requests = [];
    const server = createServer(async (request, response) => {
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      requests.push({ method: request.method, url: request.url, headers: request.headers, body: JSON.parse(Buffer.concat(chunks)) });
      response.writeHead(200, { "content-type": "audio/mpeg" });
      response.end(fixtureMp3);
    });
    const baseUrl = await listen(server);
    try {
      const provider = createLocalServerSpeechProvider({
        configuration: { ...configuration, voice: "bm_custom" },
        baseUrl: `${baseUrl}/`,
      });
      const result = await provider.synthesize("Hello there");
      assert.deepEqual(result.bytes, fixtureMp3);
      assert.equal(result.mimeType, "audio/mpeg");
      assert.equal(result.engine, "local_server");
      assert.equal(requests.length, 1);
      assert.equal(requests[0].method, "POST");
      assert.equal(requests[0].url, "/v1/audio/speech");
      assert.equal(requests[0].headers.authorization, undefined);
      assert.deepEqual(requests[0].body, {
        input: "Hello there", model: "kokoro", voice: "bm_custom", response_format: "mp3",
      });
    } finally {
      await close(server);
    }
  });

  await test("rejects non-mp3 audio and maps HTTP errors", async () => {
    let mode = "text";
    const server = createServer((_request, response) => {
      if (mode === "text") {
        response.writeHead(200, { "content-type": "audio/mpeg" });
        response.end("not audio");
      } else {
        response.writeHead(500);
        response.end("boom");
      }
    });
    const baseUrl = await listen(server);
    try {
      const provider = createLocalServerSpeechProvider({ configuration, baseUrl });
      await assert.rejects(provider.synthesize("Hi"), { code: "speech_failed", message: /invalid MP3/ });
      mode = "error";
      await assert.rejects(provider.synthesize("Hi"), { code: "speech_failed" });
    } finally {
      await close(server);
    }
  });

  await test("rejects bad base URLs and a non-local engine", () => {
    for (const baseUrl of [
      "", "not a url", "ftp://127.0.0.1/v1", "http://user:pass@127.0.0.1/v1",
      "http://127.0.0.1/v1?key=x", "http://127.0.0.1/v1#x",
    ]) {
      assert.throws(() => createLocalServerSpeechProvider({ configuration, baseUrl }), { code: "speech_failed" }, baseUrl);
    }
    assert.throws(
      () => createLocalServerSpeechProvider({ configuration: { ...configuration, engine: "openai" }, baseUrl: "http://127.0.0.1/v1" }),
      { code: "speech_failed" },
    );
    assert.throws(
      () => createLocalServerSpeechProvider({ configuration: { ...configuration, voice: " " }, baseUrl: "http://127.0.0.1/v1" }),
      { code: "speech_failed" },
    );
    // The OpenAI provider still refuses a local_server configuration and still requires a key.
    assert.throws(() => createOpenAiSpeechProvider({ configuration, clientOptions: { apiKey: "k" } }), { code: "speech_failed" });
    assert.throws(() => createOpenAiSpeechProvider({ configuration: { engine: "openai", model: "tts-1", voice: "alloy" }, clientOptions: {} }), /API key is required/);
  });

  await test("maps a refused connection to a friendly not-running error", async () => {
    const server = createServer();
    const baseUrl = await listen(server);
    await close(server);
    const provider = createLocalServerSpeechProvider({ configuration, baseUrl });
    await assert.rejects(provider.synthesize("Hi"), {
      code: "speech_local_server_unavailable",
      message: /local speech server is not running/,
    });
  });

  await test("keeps the bounded timeout", async () => {
    const server = createServer(() => {});
    const baseUrl = await listen(server);
    try {
      const provider = createLocalServerSpeechProvider({ configuration, baseUrl, timeoutMs: 50 });
      await assert.rejects(provider.synthesize("Hi"), { code: "speech_timeout" });
    } finally {
      await close(server);
    }
  });

  const liveIndex = process.argv.indexOf("--live");
  if (liveIndex >= 0) {
    const [baseUrl, out] = process.argv.slice(liveIndex + 1);
    const provider = createLocalServerSpeechProvider({ configuration, baseUrl, timeoutMs: 60_000 });
    const started = Date.now();
    const result = await provider.synthesize("Hello from Enjoy. This sentence was spoken by Kokoro on a local server.");
    await writeFile(out, result.bytes);
    console.log(`live: ${result.bytes.length} bytes ${result.mimeType} in ${Date.now() - started} ms -> ${out}`);
  }

  console.log(`check-local-server-tts: PASS (${tests.length} cases)`);
} finally {
  await rm(temp, { recursive: true, force: true });
}
