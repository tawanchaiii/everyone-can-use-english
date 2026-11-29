#!/usr/bin/env node
// Translate src/i18n/en.json into another locale with a local Hy-MT3 server
// (OpenAI-compatible). Re-runnable: only new keys or keys whose English source
// changed are sent to the model; results are cached in scripts/locale-data/.
//
//   node scripts/translate-locale.mjs                # translate + validate
//   node scripts/translate-locale.mjs --retry-flagged
//   node scripts/translate-locale.mjs --validate-only
//   node scripts/translate-locale.mjs --self-test
//
// Env: HYMT_URL (default http://localhost:15000/v1), HYMT_MODEL, CONCURRENCY.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const dataDir = path.join(root, "scripts/locale-data");
const LOCALE = "th";
const TARGET_LANG = "Thai";
const BASE_URL = process.env.HYMT_URL || "http://localhost:15000/v1";
const MODEL = process.env.HYMT_MODEL || "netprojects/Hy-MT3-1.8B-MLX-8bit";
const CONCURRENCY = Number(process.env.CONCURRENCY || 4);
const ATTEMPTS = 3;
// Sampling recommended by the tencent/Hy-MT3-1.8B model card.
const SAMPLING = { temperature: 0.7, top_p: 0.6, top_k: 20, repetition_penalty: 1.05, max_tokens: 1024 };

const paths = {
  en: path.join(root, "src/i18n/en.json"),
  out: path.join(root, `src/i18n/${LOCALE}.json`),
  glossary: path.join(dataDir, `glossary.${LOCALE}.json`),
  overrides: path.join(dataDir, `overrides.${LOCALE}.json`),
  cache: path.join(dataDir, `cache.${LOCALE}.json`),
  flagged: path.join(dataDir, `flagged.${LOCALE}.md`),
};

// ---------- pure helpers ----------

export const flatten = (value, prefix = "") =>
  Object.fromEntries(
    Object.entries(value).flatMap(([key, entry]) => {
      const name = prefix ? `${prefix}.${key}` : key;
      return typeof entry === "object" ? Object.entries(flatten(entry, name)) : [[name, entry]];
    }),
  );

// Rebuild nested JSON in the key order of the flat source.
export const unflatten = (flat) => {
  const out = {};
  for (const [key, value] of Object.entries(flat)) {
    const parts = key.split(".");
    let node = out;
    for (const part of parts.slice(0, -1)) node = node[part] ??= {};
    node[parts.at(-1)] = value;
  }
  return out;
};

// Anything the model must not touch: i18next vars, tags, printf, URLs, key names.
const PROTECTED =
  /\{\{[^}]*\}\}|\{[\w.]+\}|<\/?[a-z][^>]*>|%[sd]|https?:\/\/[^\s)]+|`[^`]+`|\b(?:Ctrl|Cmd|Shift|Alt|Option|Meta|Enter|Esc|Tab)(?:\+\w+)*\b/g;

export const protect = (text) => {
  const tokens = [];
  const masked = text.replace(PROTECTED, (match) => {
    tokens.push(match);
    return `[${tokens.length - 1}]`;
  });
  return { masked, tokens };
};

export const restore = (text, tokens) => text.replace(/\[(\d+)\]/g, (m, i) => tokens[Number(i)] ?? m);

const escapeRegExp = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const termRegExp = (term) => new RegExp(`(?<![\\p{L}])${escapeRegExp(term)}(?:s|es)?(?![\\p{L}])`, "iu");

// glossary.keep: stay in English; glossary.force: { english: thai }.
export const matchTerms = (source, glossary) => {
  const pairs = [
    ...Object.entries(glossary.force || {}),
    ...(glossary.keep || []).map((term) => [term, term]),
  ];
  // Longest first so "API key" wins over "key".
  return pairs.sort((a, b) => b[0].length - a[0].length).filter(([en]) => termRegExp(en).test(source));
};

export const buildPrompt = ({ key, masked, terms, hasTokens }) => {
  const parts = [
    `[Background Information]\nUser interface text of a desktop app for Thai people learning English. String key: ${key}`,
  ];
  if (terms.length) {
    parts.push(`Reference the following translations:\n${terms.map(([en, th]) => `${en} translates to ${th}`).join("\n")}`);
  }
  const delimiters = hasTokens
    ? "You must retain the exact same number of delimiters like [0] in the translation. Strictly do not omit, escape, or translate these symbols, and pay close attention to their placement.\n"
    : "";
  parts.push(
    `Translate the following text into ${TARGET_LANG}. ${delimiters}Note that you must ONLY output the translated result without any additional explanation:\n\n${masked}`,
  );
  return parts.join("\n\n");
};

const sortedTokens = (text) => (text.match(PROTECTED) || []).slice().sort();
const VIETNAMESE = /[ăâđêôơưạảấầẩẫậắằẳẵặẹẻẽếềểễệịỉọỏốồổỗộớờởỡợụủứừửữựỳỷỹỵ]/iu;
const THAI = /\p{Script=Thai}/u;

// Returns a list of problems; empty means the translation passes.
export const validate = (source, target, glossary) => {
  const problems = [];
  if (typeof target !== "string" || !target.trim()) return ["empty"];
  if (JSON.stringify(sortedTokens(source)) !== JSON.stringify(sortedTokens(target))) problems.push("placeholder mismatch");
  if (/\[\d+\]/.test(target)) problems.push("unrestored delimiter");
  if (/\p{Script=Han}|\p{Script=Hiragana}|\p{Script=Katakana}|\p{Script=Hangul}/u.test(target)) problems.push("CJK characters");
  if (VIETNAMESE.test(target)) problems.push("Vietnamese characters");
  if (/—/u.test(target)) problems.push("em dash (disallowed by check-localization)");
  for (const [en, th] of matchTerms(source, glossary)) {
    // Thai has no spaces between words, so fall back to a plain substring check.
    if (!termRegExp(th).test(target) && !target.toLowerCase().includes(th.toLowerCase())) problems.push(`glossary: expected "${th}" for "${en}"`);
  }
  // Text worth translating = source minus protected tokens and kept terms.
  let translatable = source.replace(PROTECTED, " ");
  for (const term of glossary.keep || []) translatable = translatable.replace(new RegExp(termRegExp(term).source, "giu"), " ");
  const words = translatable.match(/\p{L}{2,}/gu) || [];
  if (words.length >= 2 && !THAI.test(target)) problems.push("no Thai text");
  const srcLen = source.replace(PROTECTED, "").length;
  const ratio = target.replace(PROTECTED, "").length / Math.max(srcLen, 1);
  if (srcLen >= 15 && (ratio < 0.3 || ratio > 2.5)) problems.push(`length ratio ${ratio.toFixed(2)}`);
  return problems;
};

// ---------- model call ----------

const translateOnce = async (key, source, glossary) => {
  const { masked, tokens } = protect(source);
  const terms = matchTerms(source, glossary);
  const response = await fetch(`${BASE_URL}/chat/completions`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      model: MODEL,
      messages: [{ role: "user", content: buildPrompt({ key, masked, terms, hasTokens: tokens.length > 0 }) }],
      ...SAMPLING,
    }),
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}: ${(await response.text()).slice(0, 200)}`);
  const body = await response.json();
  return restore(String(body.choices?.[0]?.message?.content ?? "").trim(), tokens);
};

// Sampling is stochastic, so a failed validation gets fresh attempts.
const translate = async (key, source, glossary) => {
  let best;
  for (let attempt = 0; attempt < ATTEMPTS; attempt++) {
    const target = await translateOnce(key, source, glossary);
    const problems = validate(source, target, glossary);
    if (!best || problems.length < best.problems.length) best = { target, problems };
    if (!problems.length) break;
  }
  return best;
};

// ---------- main ----------

const readJson = async (file, fallback) => (existsSync(file) ? JSON.parse(await readFile(file, "utf8")) : fallback);
const writeJson = (file, value) => writeFile(file, `${JSON.stringify(value, null, 2)}\n`);

const selfTest = () => {
  const g = { keep: ["provider", "API key"], force: { "Native Language": "ภาษาแม่" } };
  const src = "Press <kbd>{{key}}</kbd> or Shift+Enter at https://x.io/a {{ error }}";
  const { masked, tokens } = protect(src);
  assert.equal(masked, "Press [0][1][2] or [3] at [4] [5]");
  assert.equal(restore(masked, tokens), src);
  assert.deepEqual(matchTerms("Select a provider. API key and providers", g).map(([en]) => en).sort(), ["API key", "provider"]);
  assert.deepEqual(validate("Pick a provider", "เลือกProviderก่อน", g), []);
  assert.deepEqual(validate("Native Language", "ภาษาแม่", g), []);
  assert.ok(validate("Native Language", "ภาษาต้นฉบับ", g).some((p) => p.startsWith("glossary")));
  assert.deepEqual(validate("Select a provider first.", "เลือก provider ก่อน", g), []);
  assert.ok(validate("Failed, {{error}}", "ล้มเหลว", g).includes("placeholder mismatch"));
  assert.ok(validate("Open the settings page", "Mở trang cài đặt", g).includes("Vietnamese characters"));
  assert.ok(validate("Open the settings page now", "Open the settings page now", g).includes("no Thai text"));
  assert.deepEqual(validate("Azure", "Azure", { keep: ["Azure"] }), []);
  assert.deepEqual(unflatten({ "a.b": "1", "a.c": "2", d: "3" }), { a: { b: "1", c: "2" }, d: "3" });
  console.log("self-test ok");
};

const main = async () => {
  const args = new Set(process.argv.slice(2));
  if (args.has("--self-test")) return selfTest();

  const en = flatten(await readJson(paths.en));
  const glossary = await readJson(paths.glossary, { keep: [], force: {} });
  const overrides = await readJson(paths.overrides, {});
  const cache = await readJson(paths.cache, {});

  const todo = args.has("--validate-only")
    ? []
    : Object.keys(en).filter((key) => {
        const hit = cache[key];
        if (key in overrides) return false;
        return !hit || hit.source !== en[key] || (args.has("--retry-flagged") && hit.problems?.length);
      });
  console.log(`${Object.keys(en).length} keys, ${todo.length} to translate (${MODEL})`);

  let done = 0;
  let saving = Promise.resolve();
  const worker = async () => {
    while (todo.length) {
      const key = todo.shift();
      try {
        const { target, problems } = await translate(key, en[key], glossary);
        cache[key] = { source: en[key], target, problems };
      } catch (error) {
        console.error(`\n${key}: ${error.message}`);
        throw error;
      }
      done++;
      if (done % 25 === 0) {
        process.stdout.write(`\r${done} translated`);
        saving = saving.then(() => writeJson(paths.cache, cache));
      }
    }
  };
  try {
    await Promise.all(Array.from({ length: CONCURRENCY }, worker));
  } finally {
    await saving;
    await writeJson(paths.cache, cache);
  }
  if (done) process.stdout.write(`\r${done} translated\n`);

  // Assemble output: overrides > cache; every row re-validated with the current glossary.
  const out = {};
  const flagged = [];
  for (const [key, source] of Object.entries(en)) {
    const fromOverride = key in overrides;
    const target = fromOverride ? overrides[key] : cache[key]?.source === source ? cache[key].target : undefined;
    const problems = target === undefined ? ["missing"] : validate(source, target, glossary);
    out[key] = target ?? source;
    if (problems.length) flagged.push({ key, source, target, problems, fromOverride });
  }
  assert.deepEqual(Object.keys(out), Object.keys(en), "key set differs from en.json");
  await writeJson(paths.out, unflatten(out));

  const rows = flagged.map(
    ({ key, source, target, problems, fromOverride }) =>
      `### \`${key}\`${fromOverride ? " (override)" : ""}\n- problems: ${problems.join("; ")}\n- en: ${source}\n- ${LOCALE}: ${target ?? "(missing)"}\n`,
  );
  await writeFile(
    paths.flagged,
    `# Flagged ${LOCALE} translations\n\n${flagged.length} of ${Object.keys(en).length} keys need review. ` +
      `Fix a row by adding the key to \`overrides.${LOCALE}.json\`, or edit the glossary and run with \`--retry-flagged\`.\n\n${rows.join("\n")}`,
  );
  console.log(`wrote ${path.relative(root, paths.out)}: ${Object.keys(out).length} keys, ${flagged.length} flagged -> ${path.relative(root, paths.flagged)}`);
};

await main();
