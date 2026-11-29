#!/usr/bin/env node
// Start and check the three local rapid-mlx servers Enjoy talks to.
//
//   node scripts/local-ai.mjs status   # check only, start nothing
//   node scripts/local-ai.mjs start    # start the ones not answering (one at a time), wait until ready
//
// Ready = /v1/models lists the expected model AND one tiny real request works. Every server
// takes one request at a time, so the checks run serially. Exit code 1 if any is not ready.
// Env: RAPID_MLX (binary), LOCAL_AI_LOG_DIR, LOCAL_AI_TIMEOUT_S (per server start, default 900).
import { spawn } from "node:child_process";
import { closeSync, openSync, readFileSync } from "node:fs";
import { mkdir } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";

const root = path.resolve(import.meta.dirname, "..");
const HOST = "127.0.0.1";
const RAPID_MLX = process.env.RAPID_MLX || "rapid-mlx";
const LOG_DIR =
  process.env.LOCAL_AI_LOG_DIR ||
  path.join(process.env.XDG_STATE_HOME || path.join(os.homedir(), ".local/state"), "enjoy-local-ai");
const START_TIMEOUT_MS = Number(process.env.LOCAL_AI_TIMEOUT_S || 900) * 1000;
const REQUEST_TIMEOUT_MS = 120_000;
const ATTEMPT_PAUSE_MS = 3000;

const post = (port, route, init) =>
  fetch(`http://${HOST}:${port}/v1/${route}`, { method: "POST", signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS), ...init });

const failIfNotOk = async (response) => {
  if (!response.ok) throw new Error(`HTTP ${response.status} ${(await response.text()).slice(0, 160)}`);
  return response;
};

export const SERVERS = [
  {
    role: "translation",
    port: 15000,
    model: /hy-mt3/i,
    serve: [
      "https://huggingface.co/netprojects/Hy-MT3-1.8B-MLX-8bit",
      "--max-concurrent-requests", "1", "--cache-memory-mb", "1024", "--disable-disk-caches",
    ],
    async tiny(id) {
      const body = {
        model: id,
        messages: [{ role: "user", content: "Translate the following text into Thai. Note that you should only output the translated result without any additional explanation:\n\nGood morning" }],
        max_tokens: 64,
        stream: false,
      };
      const response = await failIfNotOk(await post(this.port, "chat/completions", { headers: { "content-type": "application/json" }, body: JSON.stringify(body) }));
      const text = (await response.json()).choices?.[0]?.message?.content?.trim();
      if (!text) throw new Error("translation came back empty");
    },
  },
  {
    role: "asr",
    port: 15001,
    model: /nemotron/i,
    serve: [
      "https://huggingface.co/mlx-community/nemotron-3.5-asr-streaming-0.6b",
      "--max-concurrent-requests", "1", "--disable-disk-caches",
    ],
    async tiny(id) {
      const form = new FormData();
      form.set("file", new Blob([readFileSync(path.join(root, "samples/jfk.wav"))], { type: "audio/wav" }), "jfk.wav");
      form.set("model", id);
      form.set("response_format", "verbose_json");
      const response = await failIfNotOk(await post(this.port, "audio/transcriptions", { body: form }));
      if (!(await response.json()).text?.trim()) throw new Error("transcript came back empty");
    },
  },
  {
    role: "tts",
    port: 15002,
    model: /kokoro/i,
    serve: ["kokoro", "--max-concurrent-requests", "1", "--disable-disk-caches", "--audio-lane-idle-ttl", "600"],
    async tiny() {
      const body = { model: "kokoro", voice: "af_heart", input: "Hello", response_format: "mp3" };
      const response = await failIfNotOk(await post(this.port, "audio/speech", { headers: { "content-type": "application/json" }, body: JSON.stringify(body) }));
      if ((await response.arrayBuffer()).byteLength < 1000) throw new Error("speech audio is too short");
    },
  },
];

const isRefused = (error) => [error, error?.cause].some((e) => e?.code === "ECONNREFUSED");

/** `{ state: "ready" | "not running" | "not ready", reason }`. */
export const check = async (server) => {
  let listed;
  try {
    const response = await failIfNotOk(await fetch(`http://${HOST}:${server.port}/v1/models`, { signal: AbortSignal.timeout(5000) }));
    listed = (await response.json()).data?.map((entry) => entry.id) ?? [];
  } catch (error) {
    const down = isRefused(error) || error?.name === "TimeoutError";
    return { state: down ? "not running" : "not ready", reason: down ? "connection refused or timed out" : error.message };
  }
  const id = listed.find((name) => server.model.test(name));
  if (!id) return { state: "not ready", reason: `/v1/models lists [${listed.join(", ")}], expected ${server.model}` };
  try {
    await server.tiny(id);
  } catch (error) {
    return { state: "not ready", reason: `tiny request failed: ${error.message}` };
  }
  return { state: "ready" };
};

const logPath = (server) => path.join(LOG_DIR, `${server.role}-${server.port}.log`);
const tail = (server) => {
  try {
    return readFileSync(logPath(server), "utf8").trimEnd().split("\n").slice(-8).map((line) => `    ${line}`).join("\n");
  } catch {
    return "    (no log)";
  }
};

const launch = async (server) => {
  await mkdir(LOG_DIR, { recursive: true });
  const fd = openSync(logPath(server), "a");
  const child = spawn(RAPID_MLX, ["serve", ...server.serve.slice(0, 1), "--port", String(server.port), ...server.serve.slice(1)], {
    detached: true,
    stdio: ["ignore", fd, fd],
  });
  closeSync(fd);
  const state = { exited: false, error: null };
  child.on("exit", (code) => (state.exited = `exit code ${code}`));
  child.on("error", (error) => (state.error = error.message));
  child.unref();
  return state;
};

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/** Poll until ready, the child dies, or the deadline passes. */
const waitReady = async (server, child, timeoutMs) => {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const result = await check(server);
    if (result.state === "ready") return result;
    const died = child?.error || child?.exited;
    if (died) return { state: "failed", reason: `rapid-mlx stopped (${died})` };
    if (Date.now() > deadline) return { ...result, state: "failed", reason: `not ready after ${Math.round(timeoutMs / 1000)} s: ${result.reason}` };
    await sleep(ATTEMPT_PAUSE_MS);
  }
};

const report = (server, result, seconds) => {
  const label = `${server.role.padEnd(11)} :${server.port}`;
  if (result.state === "ready") return console.log(`ready   ${label}  ${seconds.toFixed(1)} s`);
  console.log(`${result.state === "not running" ? "down" : "failed"}   ${label}  ${result.reason}`);
  if (result.state !== "not running") console.log(tail(server));
};

const main = async (command) => {
  if (!["start", "status"].includes(command)) {
    console.error("usage: local-ai.mjs start|status");
    return 2;
  }
  let failures = 0;
  for (const server of SERVERS) {
    const began = Date.now();
    let result = await check(server);
    if (command === "start" && result.state === "not running") {
      console.log(`starting ${server.role} on :${server.port} (log ${logPath(server)})`);
      result = await waitReady(server, await launch(server), START_TIMEOUT_MS);
    } else if (command === "start" && result.state === "not ready") {
      // Up but not usable, for example Kokoro answering /v1/models while speech fails: give it a moment, never restart it.
      result = await waitReady(server, null, 30_000);
    }
    report(server, result, (Date.now() - began) / 1000);
    if (result.state !== "ready") failures += 1;
  }
  return failures ? 1 : 0;
};

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) process.exit(await main(process.argv[2]));
