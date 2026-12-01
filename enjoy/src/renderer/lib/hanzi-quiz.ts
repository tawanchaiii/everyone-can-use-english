import type { HskWord } from "./hanzi-units";

export const QUIZ_SIZE = 10;
const CHOICES = 4;

export type QuizQuestion = {
  word: HskWord;
  /** What the learner is asked for: the pinyin or the English meaning of `word`. */
  ask: "pinyin" | "meaning";
  choices: string[];
  answer: string;
};

export type Quiz = {
  questions: QuizQuestion[];
  /** Correct answers needed to pass: 80% of the questions, rounded up. */
  passMark: number;
};

/**
 * Greedy cover: each next word adds the most scope characters not yet covered
 * (ties go to the earlier word, i.e. higher frequency). Deterministic.
 */
export function pickWords(chars: string[], words: HskWord[], count = QUIZ_SIZE): HskWord[] {
  const uncovered = new Set(chars);
  const left = words.filter((w) => w.pinyin && w.meaning && [...w.word].some((c) => uncovered.has(c)));
  const picked: HskWord[] = [];
  while (picked.length < count && left.length) {
    let best = 0;
    let bestGain = -1;
    left.forEach((w, i) => {
      const gain = new Set([...w.word].filter((c) => uncovered.has(c))).size;
      if (gain > bestGain) [best, bestGain] = [i, gain];
    });
    const [w] = left.splice(best, 1);
    picked.push(w);
    for (const c of w.word) uncovered.delete(c);
  }
  return picked;
}

// Small seeded PRNG so a quiz is the same every time for the same scope.
function rng(seed: string) {
  let s = 2166136261;
  for (const ch of seed) s = Math.imul(s ^ ch.charCodeAt(0), 16777619) >>> 0;
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return s / 2 ** 32;
  };
}

export function buildQuiz(
  scope: { chars: string[]; words: HskWord[] },
  pool: HskWord[]
): Quiz {
  const questions = pickWords(scope.chars, scope.words).map((word, i) => {
    const ask = i % 2 ? "meaning" : "pinyin";
    const answer = word[ask];
    const rand = rng(`${word.word}|${ask}`);
    const others = [...new Set(pool.map((w) => w[ask]).filter((x) => x && x !== answer))];
    // Partial Fisher-Yates: CHOICES-1 distractors, then the answer is slotted in at random.
    for (let k = 0; k < CHOICES - 1 && k < others.length; k++) {
      const j = k + Math.floor(rand() * (others.length - k));
      [others[k], others[j]] = [others[j], others[k]];
    }
    const choices = others.slice(0, CHOICES - 1);
    choices.splice(Math.floor(rand() * (choices.length + 1)), 0, answer);
    return { word, ask, choices, answer } as QuizQuestion;
  });
  return { questions, passMark: Math.ceil(questions.length * 0.8) };
}
