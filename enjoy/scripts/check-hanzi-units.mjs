// Run: node scripts/check-hanzi-units.mjs (Node 24 imports .ts directly).
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { buildHanziIndex, buildHanziLevels, knownCharsOf, pinyinOfChar, searchHanzi } from "../src/renderer/lib/hanzi-units.ts";

const words = JSON.parse(readFileSync(new URL("../src/constants/hsk.json", import.meta.url), "utf8"));

const t0 = performance.now();
const levels = buildHanziLevels(words);
const ms = performance.now() - t0;

const l1 = levels.find((l) => l.level === 1);
assert.equal(l1.chars.length, 300);
assert.equal(l1.units.length, 15);

const all = levels.flatMap((l) => l.units.flatMap((u) => u.chars));
assert.equal(all.length, 2970);
assert.equal(new Set(all).size, 2970);
for (const l of levels) for (const u of l.units) assert.ok(u.chars.length <= 20);

assert.deepEqual(buildHanziLevels(words), levels);

for (const ch of all) {
  const hex = ch.codePointAt(0).toString(16);
  assert.ok(existsSync(new URL(`../assets/hanzi/${hex}.json`, import.meta.url)), `missing stroke file for ${ch}`);
}

assert.deepEqual([...knownCharsOf(["银行", "hello"])].sort(), ["行", "银"]);
assert.equal(pinyinOfChar("行", [{ word: "银行", pinyin: "yín háng", level: 1, frequency: 1, meaning: "" }]), "háng");

console.log(`levels: ${levels.map((l) => `${l.level}:${l.units.length}u/${l.chars.length}c`).join(" ")}`);
console.log(`units build: ${ms.toFixed(1)} ms; PASS`);

const index = buildHanziIndex(levels);
assert.equal(index.length, 2970);
const chars = (q) => searchHanzi(index, q).map((e) => e.char);
assert.deepEqual(chars("他"), ["他"]);
assert.deepEqual(chars("建议"), ["建", "议"]);
for (const c of ["他", "她", "它"]) assert.ok(chars("ta").includes(c), `ta → ${c}`);
assert.ok(chars("tā").includes("他"));
assert.ok(chars("lv").includes("绿"), "lv → 绿");
assert.ok(chars("water").includes("水"), "water → 水");
assert.ok(chars("ta").every((c) => index.find((e) => e.char === c).plain.startsWith("ta")), "ta → pinyin matches only");
assert.ok(!chars("dou").includes("呀"), "dou → no meaning prefix matches");
assert.ok(chars("zh").length > 0 && chars("zh").length <= 60);
assert.deepEqual(chars("   "), []);
assert.deepEqual(chars("(("), []);
const s0 = performance.now();
for (let i = 0; i < 100; i++) searchHanzi(index, "zh");
console.log(`search: ${((performance.now() - s0) / 100).toFixed(2)} ms per query`);
