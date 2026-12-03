import { ChatPromptTemplate } from "@langchain/core/prompts";
import { z } from "zod";
import { jsonCommand } from "./json.command";
import { LANGUAGES } from "@/constants";
import type { ChatModelOptions } from "@/lib/chat-model";

export const STORY_VOCABULARY_LEVELS = ["A2", "B1", "B2", "C1"] as const;
export type StoryVocabularyLevel = (typeof STORY_VOCABULARY_LEVELS)[number];

const LEVEL_GUIDANCE: Record<
  StoryVocabularyLevel,
  { profile: string; maxItems: number }
> = {
  A2: {
    profile:
      "I am at CEFR A2 (elementary, ~1,000 basic words). Skip very basic everyday words and extract useful B1+ words, phrasal verbs, and idioms.",
    maxItems: 15,
  },
  B1: {
    profile:
      "I am at CEFR B1 (intermediate, ~2,500 words). Skip everyday words and common verbs/adjectives; extract only B2+ words, phrasal verbs, and idioms worth learning.",
    maxItems: 15,
  },
  B2: {
    profile:
      "I am at CEFR B2 (upper-intermediate, comfortable reading everyday and workplace/technical English). Skip common everyday words and obvious terms (e.g. 'manual', 'feature', 'system'); extract only C1+ words, nuanced usages, phrasal verbs, and natural idioms.",
    maxItems: 12,
  },
  C1: {
    profile:
      "I am at CEFR C1 (advanced). Skip all common and upper-intermediate vocabulary; extract only rare high-value words, subtle figurative usages, and idiomatic expressions.",
    maxItems: 10,
  },
};

export const extractStoryCommand = async (
  text: string,
  learningLanguage: string,
  options: ChatModelOptions,
  level: StoryVocabularyLevel = "B2"
): Promise<{ words: string[]; idioms: string[] }> => {
  const schema = z.object({
    words: z.array(z.string().describe("extracted word")),
    idioms: z.array(z.string().describe("extracted idiom")),
  });

  const guidance = LEVEL_GUIDANCE[level] ?? LEVEL_GUIDANCE.B2;

  const prompt = await ChatPromptTemplate.fromMessages([
    ["system", EXTRACT_STORY_PROMPT],
    ["human", "{text}"],
  ]).format({
    learning_language: LANGUAGES.find((l) => l.code === learningLanguage).name,
    learner_profile: guidance.profile,
    max_items: String(guidance.maxItems),
    text,
  });

  const result = await jsonCommand(prompt, { ...options, schema });
  const seen = new Set<string>();
  const take = (items: string[], budget: number) => {
    const out: string[] = [];
    for (const raw of items) {
      const item = raw.trim();
      const key = item.toLocaleLowerCase();
      if (!item || seen.has(key)) continue;
      seen.add(key);
      out.push(item);
      if (out.length >= budget) break;
    }
    return out;
  };

  // Prefer idioms/phrasal verbs first when capping total extracted items.
  const idioms = take(result.idioms || [], guidance.maxItems);
  const words = take(result.words || [], Math.max(0, guidance.maxItems - idioms.length));
  return { words, idioms };
};

const EXTRACT_STORY_PROMPT = `
You are an {learning_language} learning assistant. {learner_profile}
Analyze the article I provide and select ONLY the most worthwhile words and idioms for me to learn (including common words used in an uncommon or figurative way).
Return at most {max_items} items TOTAL across "words" and "idioms" combined. Do not repeat words. Use exact surface forms that appear in the article.

Return exactly one valid JSON object with both required properties, "words" and "idioms". Each property must be an array of strings. If the article has no idioms, return an empty "idioms" array. Do not omit either property and do not add Markdown or an explanation.

{{
  "words": ["word1", "word2"],
  "idioms": []
}}
`;
