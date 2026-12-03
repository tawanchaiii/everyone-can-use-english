import { t } from "i18next";
import { useContext } from "react";
import { AppSettingsProviderContext } from "@renderer/context";
import { STORY_VOCABULARY_LEVELS } from "@commands";
import {
  SettingCard,
  SettingGroup,
  SettingRow,
  SettingSwitch,
} from "./settings-primitives";

export const VocabularySettings = () => {
  const { vocabularyConfig, setVocabularyConfig } = useContext(
    AppSettingsProviderContext
  );
  const storyLevel = vocabularyConfig?.storyLevel ?? "B2";

  return (
    <SettingGroup title={t("settings.lookup")}>
      <SettingCard>
        <SettingRow
          label={t("settings.lookupOnMouseOver")}
          description={t("settings.lookupOnMouseOverHint")}
        >
          <SettingSwitch
            checked={vocabularyConfig.lookupOnMouseOver}
            onCheckedChange={(checked) =>
              setVocabularyConfig({
                ...vocabularyConfig,
                lookupOnMouseOver: checked,
              })
            }
          />
        </SettingRow>
        <SettingRow
          label={t("keyVocabulary")}
          description="CEFR (A2–C1)"
        >
          <div className="inline-flex items-center rounded-ej border border-ej-line bg-ej-bg p-0.5">
            {STORY_VOCABULARY_LEVELS.map((option) => (
              <button
                key={option}
                type="button"
                onClick={() =>
                  setVocabularyConfig({
                    ...vocabularyConfig,
                    storyLevel: option,
                  })
                }
                className={`px-2.5 py-1 rounded text-xs font-medium transition-colors ${
                  storyLevel === option
                    ? "bg-ej-accent text-white"
                    : "text-ej-muted hover:text-ej-ink"
                }`}
              >
                {option}
              </button>
            ))}
          </div>
        </SettingRow>
      </SettingCard>
    </SettingGroup>
  );
};
