export type HskWord = {
  word: string;
  pinyin: string;
  level: number;
  frequency: number;
  meaning: string;
};

export type HanziUnit = {
  id: string;
  level: number;
  /** 0-based position inside its level. */
  index: number;
  chars: string[];
  /** The level's words that contain any of `chars`, in frequency order. */
  words: HskWord[];
};

export type HanziLevel = {
  level: number;
  chars: string[];
  units: HanziUnit[];
};

export const UNIT_SIZE = 20;

const HAN = /\p{Script=Han}/u;

/**
 * Walks hsk.json (sorted by level, then frequency). A character belongs to the
 * level where it first appears; each level's new characters are cut into units.
 */
export function buildHanziLevels(words: HskWord[]): HanziLevel[] {
  const seen = new Set<string>();
  const byLevel = new Map<number, { chars: string[]; words: HskWord[] }>();
  for (const w of words) {
    const entry = byLevel.get(w.level) ?? { chars: [], words: [] };
    byLevel.set(w.level, entry);
    entry.words.push(w);
    for (const ch of w.word) {
      if (HAN.test(ch) && !seen.has(ch)) {
        seen.add(ch);
        entry.chars.push(ch);
      }
    }
  }

  return [...byLevel.keys()]
    .sort((a, b) => a - b)
    .map((level) => {
      const { chars, words: levelWords } = byLevel.get(level)!;
      const units: HanziUnit[] = [];
      for (let i = 0; i < chars.length; i += UNIT_SIZE) {
        const slice = chars.slice(i, i + UNIT_SIZE);
        units.push({
          id: `${level}-${i / UNIT_SIZE}`,
          level,
          index: i / UNIT_SIZE,
          chars: slice,
          words: levelWords.filter((w) => slice.some((c) => w.word.includes(c))),
        });
      }
      return { level, chars, units };
    });
}

/** A character is known when any known word contains it. */
export function knownCharsOf(knownWords: Iterable<string>): Set<string> {
  const known = new Set<string>();
  for (const word of knownWords) {
    for (const ch of word) if (HAN.test(ch)) known.add(ch);
  }
  return known;
}

/** Pinyin of one character, from the first word that lines up syllable per character. */
export function pinyinOfChar(char: string, words: HskWord[]): string {
  for (const w of words) {
    const chars = [...w.word];
    const syllables = w.pinyin.split(" ");
    const at = chars.indexOf(char);
    if (at >= 0 && syllables.length === chars.length) return syllables[at];
  }
  return "";
}
