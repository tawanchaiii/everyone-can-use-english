export const BILINGUAL_DICTIONARIES = [
  { value: "en-vi", key: "bilingual.enVi" },
  { value: "vi-en", key: "bilingual.viEn" },
] as const;

export const isBilingualDirection = (value: string): value is BilingualDirection =>
  value === "en-vi" || value === "vi-en";

// The bundled offline dictionaries are English-Vietnamese only.
export const hasBilingualDictionary = (nativeLanguage?: string) => Boolean(nativeLanguage?.startsWith("vi"));

export const getDefaultDictionary = (saved: string, available: string[], learningLanguage: string, nativeLanguage?: string) =>
  available.includes(saved)
    ? saved
    : learningLanguage.startsWith("en") && hasBilingualDictionary(nativeLanguage) ? "en-vi" : "ai";
