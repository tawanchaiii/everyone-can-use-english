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

export type HanziEntry = {
  char: string;
  unit: HanziUnit;
  pinyin: string;
  /** Pinyin without tone marks, ü as u: what a learner types. */
  plain: string;
  /** Meanings of the HSK words that are this character alone. */
  meanings: string[];
};

const plainPinyin = (text: string) =>
  text
    .normalize("NFD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/v/g, "u")
    .replace(/\s+/g, "");

/** One entry per character, in level and unit order, for search. */
export function buildHanziIndex(levels: HanziLevel[]): HanziEntry[] {
  return levels.flatMap((level) =>
    level.units.flatMap((unit) =>
      unit.chars.map((char) => {
        const pinyin = pinyinOfChar(char, unit.words);
        return {
          char,
          unit,
          pinyin,
          plain: plainPinyin(pinyin),
          meanings: unit.words
            .filter((w) => w.word === char)
            .map((w) => w.meaning.toLowerCase()),
        };
      })
    )
  );
}

/**
 * Characters for a query: the Han characters it contains, else pinyin (tone marks
 * optional; a whole syllable ranks before a prefix) or an English meaning.
 */
export function searchHanzi(
  index: HanziEntry[],
  query: string,
  limit = 60
): HanziEntry[] {
  const q = query.trim();
  if (!q) return [];
  if (HAN.test(q)) {
    const chars = [...new Set([...q].filter((c) => HAN.test(c)))];
    return chars
      .map((c) => index.find((e) => e.char === c))
      .filter((e): e is HanziEntry => !!e);
  }
  const plain = plainPinyin(q);
  const escaped = q.toLowerCase().replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  // Whole English words only, and 3+ letters: "ta" must not match "talent".
  const meaning = q.length >= 3 ? new RegExp(`\\b${escaped}\\b`) : null;
  const rank = (e: HanziEntry) =>
    e.plain === plain
      ? 0
      : e.plain.startsWith(plain)
        ? 1
        : meaning && e.meanings.some((m) => meaning.test(m))
          ? 2
          : 3;
  return index
    .map((e) => ({ e, r: rank(e) }))
    .filter(({ r }) => r < 3)
    .sort((a, b) => a.r - b.r)
    .slice(0, limit)
    .map(({ e }) => e);
}

/** "HSK 3.0" level label: level 7 covers levels 7-9. */
export const hskLevelName = (level: number) => (level === 7 ? "7-9" : String(level));
