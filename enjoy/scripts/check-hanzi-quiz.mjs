// Run: node scripts/check-hanzi-quiz.mjs (Node 24 imports .ts directly).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { buildQuiz, pickWords } from "../src/renderer/lib/hanzi-quiz.ts";
import { buildHanziLevels } from "../src/renderer/lib/hanzi-units.ts";

const words = JSON.parse(readFileSync(new URL("../src/constants/hsk.json", import.meta.url), "utf8"));
const levels = buildHanziLevels(words);
const poolOf = (level) => words.filter((w) => w.level === level);

const checkQuiz = (quiz, scope, n) => {
  assert.equal(quiz.questions.length, n);
  for (const q of quiz.questions) {
    assert.equal(q.choices.length, 4);
    assert.equal(new Set(q.choices).size, 4);
    assert.ok(q.choices.includes(q.answer));
    assert.equal(q.answer, q.word[q.ask]);
  }
  assert.equal(new Set(quiz.questions.map((q) => q.word.word)).size, n);
  assert.deepEqual(buildQuiz(scope, poolOf(scope.words[0].level)), quiz);
};

const l1 = levels.find((l) => l.level === 1);
const cover = [];
for (const u of l1.units) {
  const scope = { chars: u.chars, words: u.words };
  const quiz = buildQuiz(scope, poolOf(1));
  checkQuiz(quiz, scope, 10);
  assert.equal(quiz.passMark, 8);
  assert.deepEqual(quiz.questions.map((q) => q.ask).slice(0, 2), ["pinyin", "meaning"]);
  const covered = new Set(quiz.questions.flatMap((q) => [...q.word.word]).filter((c) => u.chars.includes(c)));
  cover.push(covered.size);
}
console.log(`level 1 coverage (of 20 chars per unit): ${cover.join(" ")}`);

// small scope: all usable words, scaled pass mark
const small = { chars: ["银", "行"], words: words.filter((w) => /[银行]/.test(w.word)).slice(0, 3) };
const sq = buildQuiz(small, poolOf(1));
assert.equal(sq.questions.length, small.words.length);
assert.equal(sq.passMark, Math.ceil(small.words.length * 0.8));
console.log(`small scope: ${sq.questions.length} questions, pass ${sq.passMark}`);

for (const lv of [1, 7]) {
  const level = levels.find((l) => l.level === lv);
  const scope = { chars: level.chars, words: poolOf(lv) };
  const quiz = buildQuiz(scope, scope.words);
  checkQuiz(quiz, scope, 10);
  const covered = new Set(quiz.questions.flatMap((q) => [...q.word.word]).filter((c) => level.chars.includes(c)));
  console.log(`level ${lv} test: 10 questions, pass ${quiz.passMark}, covers ${covered.size}/${level.chars.length} chars`);
}
assert.deepEqual(pickWords(l1.chars, poolOf(1)), pickWords(l1.chars, poolOf(1)));
console.log("PASS");
