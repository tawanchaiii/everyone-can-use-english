import { readFile } from "node:fs/promises";
import { createLearningAsrProvider } from "../learning-asr/providers";

/**
 * Local, word-level pronunciation assessment used when Azure Speech is not
 * configured: transcribe with the local ASR server, then diff the recognized
 * words against the reference. It measures whether each word was recognized,
 * not phoneme quality, so phonemes are always empty and prosody is null.
 */

export type LocalErrorType = "None" | "Mispronunciation" | "Omission" | "Insertion";
export type TimedWord = { text: string; startTime: number; endTime: number };
type Token = { word: string; key: string; pauseAllowed: boolean };
type Op =
  | { type: "match" | "sub"; ref: number; hyp: number }
  | { type: "del"; ref: number }
  | { type: "ins"; hyp: number };

/** A gap longer than this between two timed words (not at punctuation) is a hesitation. */
const LONG_PAUSE_SECONDS = 1;
const PAUSE_PENALTY = 10;
// Weights for pronunciationScore; accuracy dominates because it is the only per-word signal.
const WEIGHTS = { accuracy: 0.5, completeness: 0.25, fluency: 0.25 } as const;
const TICKS_PER_SECOND = 1e7; // Azure stores offset/duration in 100-ns ticks; the renderer expects the same.

export function tokenize(text: string): Token[] {
  return text
    .normalize("NFKC")
    .split(/[\s\-–—]+/u)
    .map((raw) => ({
      word: raw.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, ""),
      key: raw.toLocaleLowerCase().replace(/[^\p{L}\p{N}]/gu, ""),
      pauseAllowed: /[.,;:!?]["')\]]*$/u.test(raw),
    }))
    .filter((token) => token.key.length > 0);
}

/** Word-level Levenshtein alignment; substitutions are preferred over delete+insert. */
export function alignTokens(ref: string[], hyp: string[]): Op[] {
  const rows = ref.length + 1;
  const cols = hyp.length + 1;
  const cost: number[][] = Array.from({ length: rows }, (_, i) =>
    Array.from({ length: cols }, (_, j) => (i === 0 ? j : j === 0 ? i : 0)),
  );
  for (let i = 1; i < rows; i++) {
    for (let j = 1; j < cols; j++) {
      cost[i][j] = Math.min(
        cost[i - 1][j - 1] + (ref[i - 1] === hyp[j - 1] ? 0 : 1),
        cost[i - 1][j] + 1,
        cost[i][j - 1] + 1,
      );
    }
  }
  const ops: Op[] = [];
  let i = ref.length;
  let j = hyp.length;
  while (i > 0 || j > 0) {
    const same = i > 0 && j > 0 && ref[i - 1] === hyp[j - 1];
    if (i > 0 && j > 0 && cost[i][j] === cost[i - 1][j - 1] + (same ? 0 : 1)) {
      ops.push({ type: same ? "match" : "sub", ref: --i, hyp: --j });
    } else if (i > 0 && cost[i][j] === cost[i - 1][j] + 1) {
      ops.push({ type: "del", ref: --i });
    } else {
      ops.push({ type: "ins", hyp: --j });
    }
  }
  return ops.reverse();
}

const clampScore = (value: number) => Math.round(Math.max(0, Math.min(100, value)));

/**
 * Pure scorer. `timeline` is the forced alignment of the recognized text; when it
 * is missing (alignment failed) every offset/duration is 0 and no pause penalty applies.
 */
export function scoreLocalAssessment(reference: string, recognized: string, timeline: TimedWord[] = []) {
  const refTokens = tokenize(reference);
  const hypTokens = tokenize(recognized);
  if (refTokens.length === 0) throw new Error("Reference text has no words.");

  // Map recognized tokens to timeline words by their own alignment, since tokenizers can differ.
  const timeTokens = timeline.map((entry) => ({ entry, key: tokenize(entry.text).map((t) => t.key).join("") }));
  const hypTimes = new Map<number, TimedWord>();
  for (const op of alignTokens(hypTokens.map((t) => t.key), timeTokens.map((t) => t.key))) {
    if (op.type === "match") hypTimes.set(op.ref, timeTokens[op.hyp].entry);
  }

  const ops = alignTokens(refTokens.map((t) => t.key), hypTokens.map((t) => t.key));
  let lastEnd = 0;
  let matched = 0;
  let omissions = 0;
  let insertions = 0;
  let longPauses = 0;
  let previous: { endTime: number; pauseAllowed: boolean } | null = null;
  const words = ops.map((op) => {
    const time = op.type === "del" ? undefined : hypTimes.get(op.hyp);
    const token = op.type === "ins" ? hypTokens[op.hyp] : refTokens[op.ref];
    let errorType: LocalErrorType = "None";
    if (op.type === "match") matched++;
    if (op.type === "sub") errorType = "Mispronunciation";
    if (op.type === "del") { errorType = "Omission"; omissions++; }
    if (op.type === "ins") { errorType = "Insertion"; insertions++; }
    if (time) {
      if (previous && !previous.pauseAllowed && time.startTime - previous.endTime > LONG_PAUSE_SECONDS) longPauses++;
      previous = { endTime: time.endTime, pauseAllowed: token.pauseAllowed };
      lastEnd = time.endTime;
    }
    return {
      word: token.word,
      // Omitted words sit at the end of the previous timed word with zero duration.
      offset: Math.round((time ? time.startTime : lastEnd) * TICKS_PER_SECOND),
      duration: time ? Math.round((time.endTime - time.startTime) * TICKS_PER_SECOND) : 0,
      pronunciationAssessment: { accuracyScore: errorType === "None" ? 100 : 0, errorType },
      phonemes: [] as never[],
    };
  });

  const total = refTokens.length;
  const accuracyScore = clampScore((100 * matched) / total);
  const completenessScore = clampScore((100 * (total - omissions)) / total);
  // Fluency: share of spoken words that belong to the reference, minus 10 per long mid-phrase pause.
  const fluencyScore = clampScore((100 * (hypTokens.length - insertions)) / Math.max(hypTokens.length, 1) - PAUSE_PENALTY * longPauses);
  const pronunciationScore = clampScore(
    WEIGHTS.accuracy * accuracyScore + WEIGHTS.completeness * completenessScore + WEIGHTS.fluency * fluencyScore,
  );
  return {
    scores: { pronunciationScore, accuracyScore, completenessScore, fluencyScore, prosodyScore: null as number | null },
    words,
  };
}

/** Transcribes `wavPath` with the local ASR server, aligns it with `align`, and scores it against `reference`. */
export async function assessLocally(params: {
  wavPath: string;
  reference: string;
  language: string;
  durationSeconds: number;
  localServer: { baseUrl: string; model: string };
  align?: (wavPath: string, transcript: string) => Promise<TimedWord[]>;
  signal?: AbortSignal;
}) {
  const provider = createLearningAsrProvider("local_server", { localServer: params.localServer });
  const { transcript } = await provider.transcribe(await readFile(params.wavPath), {
    format: "wav",
    language: params.language,
    duration: params.durationSeconds,
    signal: params.signal,
  });
  let timeline: TimedWord[] = [];
  try {
    if (params.align && transcript.trim()) timeline = await params.align(params.wavPath, transcript);
  } catch {
    timeline = []; // Alignment is best effort; scores do not depend on it except the pause penalty.
  }
  const { scores, words } = scoreLocalAssessment(params.reference, transcript, timeline);
  return {
    scores,
    detail: {
      provider: "local",
      model: provider.model,
      display: transcript,
      pronunciationAssessment: scores,
      words,
    } as Record<string, any>,
  };
}
