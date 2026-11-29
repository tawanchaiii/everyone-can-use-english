#!/usr/bin/env node
// Translation engine: Hy-MT3 prompt shape, no system prompt, local base URL, settings fallback.
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdtemp, rm } from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
const temp = await mkdtemp(path.join(root, ".tmp-machine-translate-"));
const output = path.join(temp, "machine-translate.mjs");
const requests = [];
const server = createServer((req, res) => {
  let body = "";
  req.on("data", (chunk) => (body += chunk));
  req.on("end", () => {
    requests.push({ url: req.url, body: JSON.parse(body) });
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({
      id: "fixture", object: "chat.completion", created: 0, model: "fixture-mt",
      choices: [{ index: 0, finish_reason: "stop", message: { role: "assistant", content: "  สวัสดีตอนเช้า  " } }],
      usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
    }));
  });
});

try {
  await build({
    inject: [path.join(import.meta.dirname, "helpers/i18n-vi.mjs")],
    stdin: { contents: `export * from "./src/commands/machine-translate.command.ts";`, resolveDir: root, loader: "ts" },
    alias: { "@": path.join(root, "src") },
    bundle: true,
    packages: "external",
    platform: "node",
    format: "esm",
    outfile: output,
    logLevel: "silent",
  });
  const mt = await import(pathToFileURL(output).href);
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}/v1`;

  assert.equal(mt.englishLanguageName("th-TH"), "Thai");
  assert.equal(mt.englishLanguageName("vi-VN"), "Vietnamese");
  assert.deepEqual(mt.resolveTranslationEngine(null), mt.DEFAULT_TRANSLATION_ENGINE);
  assert.equal(mt.resolveTranslationEngine({ enabled: true }).baseUrl, "http://localhost:15000/v1");
  assert.equal(mt.DEFAULT_TRANSLATION_ENGINE.enabled, false, "must stay opt-in");

  const result = await mt.machineTranslateCommand("Good morning", "th-TH", { enabled: true, baseUrl, model: "fixture-mt" });
  assert.equal(result, "สวัสดีตอนเช้า");
  assert.equal(requests.length, 1);
  const [{ url, body }] = requests;
  assert.equal(url, "/v1/chat/completions");
  assert.equal(body.model, "fixture-mt");
  assert.equal(body.temperature, 0.7);
  assert.deepEqual(body.messages.map((m) => m.role), ["user"], "Hy-MT3 has no system prompt");
  assert.match(body.messages[0].content, /^Translate the following text into Thai\. .*\n\nGood morning$/su);
  await assert.rejects(mt.machineTranslateCommand("  ", "th-TH", { enabled: true, baseUrl, model: "fixture-mt" }), /Text is required/);
  console.log("PASS: machine translation prompt, single user message, local base URL, English language names, opt-in default.");
} finally {
  server.close();
  await rm(temp, { recursive: true, force: true });
}
