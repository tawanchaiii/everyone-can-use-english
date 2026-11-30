import { pinyin } from "pinyin-pro";

const HAN = /\p{Script=Han}/u;
const HAN_ONLY = /^\p{Script=Han}+$/u;

/**
 * Pinyin with tone marks for a Chinese word, or undefined when the word is not
 * Chinese. With a media language, `zh*` decides; without one, a word made only
 * of Han characters counts as Chinese (kana makes it Japanese).
 */
export const pinyinOf = (word: string, language?: string) => {
  const chinese = language
    ? language.startsWith("zh") && HAN.test(word)
    : HAN_ONLY.test(word);
  if (!chinese) return undefined;
  return pinyin(word, { toneType: "symbol", type: "array", nonZh: "removed" }).join("");
};

/** What to show as the pronunciation of a word: pinyin for Chinese, else its IPA. */
export const wordReading = (word: string, ipa?: string, language?: string) =>
  pinyinOf(word, language) ?? ipa;
