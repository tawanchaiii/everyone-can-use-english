import { textCommand } from "./text.command";

// A dedicated machine-translation model (e.g. Hy-MT3 served by rapid-mlx),
// separate from the LLM that explains and builds lessons.
export type TranslationEngineConfig = {
  enabled: boolean;
  baseUrl: string;
  model: string;
};

export const DEFAULT_TRANSLATION_ENGINE: TranslationEngineConfig = {
  enabled: false,
  baseUrl: "http://localhost:15000/v1",
  model: "netprojects/Hy-MT3-1.8B-MLX-8bit",
};

export const resolveTranslationEngine = (saved: unknown): TranslationEngineConfig => ({
  ...DEFAULT_TRANSLATION_ENGINE,
  ...(saved && typeof saved === "object" ? (saved as Partial<TranslationEngineConfig>) : {}),
});

// Hy-MT3 expects English language names in English prompts ("Thai", not "ไทย").
export const englishLanguageName = (code: string): string => {
  const base = code.split("-")[0];
  try {
    return new Intl.DisplayNames(["en"], { type: "language" }).of(base) || base;
  } catch {
    return base;
  }
};

// Default template from the tencent/Hy-MT3-1.8B model card; the model has no system prompt.
export const machineTranslatePrompt = (text: string, targetLanguage: string) =>
  `Translate the following text into ${targetLanguage}. Note that you should only output the translated result without any additional explanation:\n\n${text}`;

export const machineTranslateCommand = async (
  text: string,
  nativeLanguage: string,
  engine: TranslationEngineConfig,
  signal?: AbortSignal
): Promise<string> => {
  if (!text.trim()) throw new Error("Text is required");
  // The OpenAI-compatible "lmstudio" client needs no key and accepts any local base URL.
  return textCommand(machineTranslatePrompt(text, englishLanguageName(nativeLanguage)), {
    provider: "lmstudio",
    baseUrl: engine.baseUrl,
    modelName: engine.model,
    temperature: 0.7,
    signal,
  });
};
