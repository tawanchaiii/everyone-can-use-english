import LANGUAGES from "../constants/languages.json";

export const DEFAULT_NATIVE_LANGUAGE = "th-TH";

// Learning schemas keep the legacy field names translationVi/exampleTranslationVi
// (persisted in SQLite); this tells the model which language they really hold.
export const translationLanguageInstruction = (nativeLanguage?: string | null): string => {
  const code = LANGUAGES.some((l) => l.code === nativeLanguage) ? nativeLanguage : DEFAULT_NATIVE_LANGUAGE;
  const name = LANGUAGES.find((l) => l.code === code)?.name;
  return `Write every translationVi and exampleTranslationVi value in the learner's native language: ${name} (${code}). Despite the field names, do not write Vietnamese unless that is the native language.`;
};
