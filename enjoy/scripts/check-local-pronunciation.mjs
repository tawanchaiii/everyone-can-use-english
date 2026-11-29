#!/usr/bin/env node
// Local pronunciation assessment: word diff + scoring, plus an optional live run
// against a local ASR server (LOCAL_ASR_LIVE=1, default http://127.0.0.1:15001/v1).
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = path.resolve(import.meta.dirname, "..");
const temp = await mkdtemp(path.join(root, ".tmp-local-pronunciation-"));
const output = path.join(temp, "local-assessment.mjs");

try {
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
  const { scoreLocalAssessment, assessLocally } = await import(pathToFileURL(output).href);
  const types = (r) => r.words.map((w) => `${w.word}:${w.pronunciationAssessment.errorType}`);
  const ref = "The quick brown fox jumps.";

  const exact = scoreLocalAssessment(ref, "the QUICK brown, fox jumps");
  assert.deepEqual(exact.scores, { pronunciationScore: 100, accuracyScore: 100, completenessScore: 100, fluencyScore: 100, prosodyScore: null });
  assert.deepEqual(types(exact), ["The:None", "quick:None", "brown:None", "fox:None", "jumps:None"]);
  assert.ok(exact.words.every((w) => w.offset === 0 && w.duration === 0 && w.phonemes.length === 0));

  const sub = scoreLocalAssessment(ref, "the quick brown box jumps");
  assert.equal(types(sub)[3], "fox:Mispronunciation");
  assert.deepEqual(sub.scores, { pronunciationScore: 90, accuracyScore: 80, completenessScore: 100, fluencyScore: 100, prosodyScore: null });

  const omit = scoreLocalAssessment(ref, "the quick fox jumps");
  assert.equal(types(omit)[2], "brown:Omission");
  assert.deepEqual(omit.scores, { pronunciationScore: 85, accuracyScore: 80, completenessScore: 80, fluencyScore: 100, prosodyScore: null });

  const ins = scoreLocalAssessment(ref, "the quick brown fox um jumps");
  assert.deepEqual(types(ins), ["The:None", "quick:None", "brown:None", "fox:None", "um:Insertion", "jumps:None"]);
  assert.deepEqual(ins.scores, { pronunciationScore: 96, accuracyScore: 100, completenessScore: 100, fluencyScore: 83, prosodyScore: null });

  assert.equal(types(scoreLocalAssessment("Don’t stop", "dont stop")).join(), "Don’t:None,stop:None");

  // Timings: ticks, omission inherits the previous end with zero duration, long mid-phrase pause costs fluency.
  const timed = scoreLocalAssessment("one two three four", "one two four", [
    { text: "one", startTime: 0, endTime: 0.5 },
    { text: "two", startTime: 0.6, endTime: 1 },
    { text: "four", startTime: 2.5, endTime: 3 },
  ]);
  assert.deepEqual(timed.words.map((w) => [w.offset, w.duration]), [[0, 5e6], [6e6, 4e6], [1e7, 0], [2.5e7, 5e6]]);
  assert.equal(timed.scores.fluencyScore, 90);
  assert.throws(() => scoreLocalAssessment("...", "hello"), /no words/);
  console.info("check-local-pronunciation: PASS (exact, substitution, omission, insertion, normalization, timings)");

  if (process.env.LOCAL_ASR_LIVE === "1") {
    const localServer = { baseUrl: process.env.LOCAL_ASR_BASE_URL || "http://127.0.0.1:15001/v1", model: "nemotron-asr" };
    const wavPath = path.join(root, "samples/jfk.wav");
    const jfk = "And so my fellow Americans, ask not what your country can do for you, ask what you can do for your country.";
    const run = async (reference) => {
      const { scores, detail } = await assessLocally({ wavPath, reference, language: "en-US", durationSeconds: 11, localServer });
      const errors = detail.words.filter((w) => w.pronunciationAssessment.errorType !== "None").map((w) => `${w.word}:${w.pronunciationAssessment.errorType}`);
      console.info(`live: recognized="${detail.display}"\n      scores=${JSON.stringify(scores)} errors=${JSON.stringify(errors)}`);
      return { scores, errors };
    };
    const good = await run(jfk);
    assert.ok(good.scores.pronunciationScore >= 90);
    const bad = await run("And so my fellow citizens, ask not what your nation can do for you, ask what you can do.");
    assert.ok(bad.errors.length >= 3 && bad.scores.pronunciationScore < good.scores.pronunciationScore);
    console.info("check-local-pronunciation: LIVE PASS");
  }
} finally {
  await rm(temp, { recursive: true, force: true });
}
