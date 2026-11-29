import { t } from "i18next";
import { textCommand } from "../commands/text.command";
import type { ChatModelOptions } from "./chat-model";
import { briefSuggestionPrompt, parseBriefSuggestion } from "./learning-brief-suggestion";
import type { LessonBrief, RawBriefInput } from "../types/learning";

export type AzureBriefSuggestionConfig = Readonly<
  Required<Pick<ChatModelOptions, "key" | "baseUrl" | "modelName">> &
    Pick<ChatModelOptions, "maxTokens">
>;

/** Suggests the same reviewable brief through the configured Azure deployment. */
export async function suggestLessonBriefWithAzure(
  input: RawBriefInput,
  config: AzureBriefSuggestionConfig,
  signal: AbortSignal,
): Promise<LessonBrief> {
  if (signal.aborted) throw new DOMException("Suggestion cancelled", "AbortError");
  try {
    const text = await textCommand(briefSuggestionPrompt(input), {
      ...config,
      provider: "azure-openai",
      signal,
    });
    if (signal.aborted) throw new DOMException("Suggestion cancelled", "AbortError");
    return parseBriefSuggestion(input, text);
  } catch (error) {
    if (signal.aborted) throw new DOMException("Suggestion cancelled", "AbortError");
    const message = error instanceof Error ? error.message : "";
    if (/401|403|unauthori[sz]ed|authentication|api.?key/iu.test(message)) {
      throw new Error(t("briefSuggestion.errors.azureAuthFailed"));
    }
    if (/429|quota|rate.?limit/iu.test(message)) {
      throw new Error(t("briefSuggestion.errors.azureRateLimited"));
    }
    if (/timeout|timed out/iu.test(message)) {
      throw new Error(t("briefSuggestion.errors.azureTimeout"));
    }
    throw new Error(t("briefSuggestion.errors.azureIncomplete"));
  }
}
