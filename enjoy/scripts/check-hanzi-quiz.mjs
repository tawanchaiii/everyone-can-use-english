// Run: node scripts/check-hanzi-quiz.mjs (Node 24 imports .ts directly).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { advance, buildQuiz, pickWords, startSession } from "../src/renderer/lib/hanzi-quiz.ts";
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
  assert.deepEqual(buildQuiz(scope, poolOf(scope.words[0].level)), quiz, "same seed, same quiz");
};

const l1 = levels.find((l) => l.level === 1);
const cover = [];
for (const u of l1.units) {
  const scope = { chars: u.chars, words: u.words, seed: 1 };
  const quiz = buildQuiz(scope, poolOf(1));
  checkQuiz(quiz, scope, 10);
  assert.equal(quiz.passMark, 8);
  assert.deepEqual(quiz.questions.map((q) => q.ask).slice(0, 2), ["pinyin", "meaning"]);
  const covered = new Set(quiz.questions.flatMap((q) => [...q.word.word]).filter((c) => u.chars.includes(c)));
  cover.push(covered.size);
}
console.log(`level 1 coverage (of 20 chars per unit): ${cover.join(" ")}`);

// small scope: all usable words, scaled pass mark
const small = { chars: ["银", "行"], words: words.filter((w) => /[银行]/.test(w.word)).slice(0, 3), seed: 1 };
const sq = buildQuiz(small, poolOf(1));
assert.equal(sq.questions.length, small.words.length);
assert.equal(sq.passMark, Math.ceil(small.words.length * 0.8));
console.log(`small scope: ${sq.questions.length} questions, pass ${sq.passMark}`);

for (const lv of [1, 7]) {
  const level = levels.find((l) => l.level === lv);
  const scope = { chars: level.chars, words: poolOf(lv), seed: 1 };
  const quiz = buildQuiz(scope, scope.words);
  checkQuiz(quiz, scope, 10);
  const covered = new Set(quiz.questions.flatMap((q) => [...q.word.word]).filter((c) => level.chars.includes(c)));
  console.log(`level ${lv} test: 10 questions, pass ${quiz.passMark}, covers ${covered.size}/${level.chars.length} chars`);
}
assert.deepEqual(pickWords(l1.chars, poolOf(1)), pickWords(l1.chars, poolOf(1)));

// A retake (new seed) asks other words.
const unit = l1.units[0];
const wordsOf = (quiz) => quiz.questions.map((q) => q.word.word).sort().join(" ");
const sets = new Set([1, 2, 3, 4, 5].map((seed) => wordsOf(buildQuiz({ chars: unit.chars, words: unit.words, seed }, poolOf(1)))));
assert.ok(sets.size >= 3, `5 seeds gave only ${sets.size} different word sets`);
console.log(`unit 1 retakes: ${sets.size} different word sets in 5 attempts`);

// After a pass, the next test covers the characters still unknown, as the page passes them.
const first = buildQuiz({ chars: unit.chars, words: unit.words, seed: 1 }, poolOf(1));
const known = new Set(first.questions.flatMap((q) => [...q.word.word]));
const unknown = unit.chars.filter((c) => !known.has(c));
const next = buildQuiz({ chars: unknown, words: unit.words, seed: 2 }, poolOf(1));
assert.ok(next.questions.length > 0);
for (const q of next.questions) assert.ok([...q.word.word].some((c) => unknown.includes(c)), q.word.word);
const newlyCovered = new Set(next.questions.flatMap((q) => [...q.word.word]).filter((c) => unknown.includes(c)));
console.log(`after a pass: ${unknown.length} chars left in unit 1, next test covers ${newlyCovered.size}`);

// Misses come back at the end until answered right; only first-round misses count.
{
  const quiz = buildQuiz({ chars: unit.chars, words: unit.words, seed: 3 }, poolOf(1));
  const n = quiz.questions.length;
  const wrong = (q) => q.choices.find((c) => c !== q.answer);
  let s = startSession(quiz);
  for (let i = 0; i < n; i++) {
    const q = s.queue[s.at];
    s = advance(s, quiz, i < 2 ? wrong(q) : q.answer);
  }
  assert.equal(s.at, n);
  assert.equal(s.queue.length, n + 2);
  assert.deepEqual(s.missed.map((w) => w.word), quiz.questions.slice(0, 2).map((q) => q.word.word));
  assert.deepEqual(s.queue.slice(n).map((q) => q.word.word), s.missed.map((w) => w.word));
  assert.deepEqual([...s.queue[n].choices].sort(), [...quiz.questions[0].choices].sort());
  assert.notDeepEqual(s.queue[n].choices, quiz.questions[0].choices);
  assert.notDeepEqual(advance(startSession(quiz), quiz, "x", () => 0.999).queue.at(-1).choices, quiz.questions[0].choices);
  s = advance(s, quiz, wrong(s.queue[s.at])); // miss a retry: it comes back, the score does not change
  assert.equal(s.queue.length, n + 3);
  assert.equal(s.missed.length, 2);
  while (s.at < s.queue.length) s = advance(s, quiz, s.queue[s.at].answer);
  assert.equal(s.at, n + 3);
  console.log(`review loop: ${n - s.missed.length}/${n} first try, ${s.queue.length - n} retries until all right`);
}
console.log("PASS");
