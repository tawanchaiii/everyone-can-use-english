export const BILINGUAL_DICTIONARIES = [
  { value: "en-vi", key: "bilingual.enVi" },
  { value: "vi-en", key: "bilingual.viEn" },
] as const;

export const isBilingualDirection = (value: string): value is BilingualDirection =>
  value === "en-vi" || value === "vi-en";

// The bundled offline dictionaries are English-Vietnamese only, and the Tauri app does not
// ship them (ADR-004), so there the Dictionary page and the en-vi presets stay hidden.
const shipsBilingualDictionaries = !(typeof window !== "undefined" && "__TAURI_INTERNALS__" in window);
export const hasBilingualDictionary = (nativeLanguage?: string) =>
  shipsBilingualDictionaries && Boolean(nativeLanguage?.startsWith("vi"));

export const getDefaultDictionary = (saved: string, available: string[], learningLanguage: string, nativeLanguage?: string) =>
  available.includes(saved)
    ? saved
    : learningLanguage.startsWith("en") && hasBilingualDictionary(nativeLanguage) ? "en-vi" : "ai";
