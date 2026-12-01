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
 * Greedy cover: each next word adds the most scope characters not yet covered.
 * Ties go to the earlier word in `words`, so shuffling it first varies the pick.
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

// Small seeded PRNG: the same scope and seed always give the same quiz.
function rng(seed: string) {
  let s = 2166136261;
  for (const ch of seed) s = Math.imul(s ^ ch.charCodeAt(0), 16777619) >>> 0;
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return s / 2 ** 32;
  };
}

function shuffled<T>(items: T[], rand: () => number): T[] {
  const out = [...items];
  for (let i = out.length - 1; i > 0; i--) {
    const j = Math.floor(rand() * (i + 1));
    [out[i], out[j]] = [out[j], out[i]];
  }
  return out;
}

export function buildQuiz(
  scope: { chars: string[]; words: HskWord[]; seed: number },
  pool: HskWord[]
): Quiz {
  const words = shuffled(scope.words, rng(`${scope.seed}`));
  const questions = pickWords(scope.chars, words).map((word, i) => {
    const ask = i % 2 ? "meaning" : "pinyin";
    const answer = word[ask];
    const rand = rng(`${scope.seed}|${word.word}|${ask}`);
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

/**
 * One attempt at a quiz. `queue` starts as the quiz's questions; a miss is asked
 * again at the end until it is answered right. Only first-round misses count
 * against the score.
 */
export type QuizSession = {
  queue: QuizQuestion[];
  at: number;
  missed: HskWord[];
};

export const startSession = (quiz: Quiz): QuizSession => ({
  queue: quiz.questions,
  at: 0,
  missed: [],
});

export function advance(
  session: QuizSession,
  quiz: Quiz,
  choice: string,
  rand: () => number = Math.random
): QuizSession {
  const q = session.queue[session.at];
  if (choice === q.answer) return { ...session, at: session.at + 1 };
  const firstRound = session.at < quiz.questions.length;
  // A different choice order, so the retry is not answered by position.
  let choices = shuffled(q.choices, rand);
  if (choices.every((c, i) => c === q.choices[i])) choices = [...choices.slice(1), choices[0]];
  return {
    queue: [...session.queue, { ...q, choices }],
    at: session.at + 1,
    missed: firstRound ? [...session.missed, q.word] : session.missed,
  };
}
