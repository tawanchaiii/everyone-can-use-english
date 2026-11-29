import { t } from "i18next";
import { useContext, useEffect, useState } from "react";
import { AppSettingsProviderContext } from "@renderer/context";
import { toast } from "@renderer/components/ui";
import { UserSettingKeyEnum } from "@/types/enums";
import { resolveTranslationEngine, type TranslationEngineConfig } from "@commands";
import {
  SettingButton,
  SettingCard,
  SettingInput,
  SettingRow,
  SettingSwitch,
} from "./settings-primitives";

/** Routes the Translate feature to a dedicated MT model instead of the chat LLM. */
export const TranslationEngineSettings = () => {
  const { EnjoyApp, nativeLanguage } = useContext(AppSettingsProviderContext);
  const [engine, setEngine] = useState<TranslationEngineConfig>(resolveTranslationEngine(null));
  const [testing, setTesting] = useState(false);

  useEffect(() => {
    EnjoyApp.userSettings
      .get(UserSettingKeyEnum.TRANSLATION_ENGINE)
      .then((saved) => setEngine(resolveTranslationEngine(saved)));
  }, []);

  const save = (patch: Partial<TranslationEngineConfig>) => {
    const next = { ...engine, ...patch };
    setEngine(next);
    EnjoyApp.userSettings.set(UserSettingKeyEnum.TRANSLATION_ENGINE, next);
  };

  const test = async () => {
    setTesting(true);
    try {
      const result = await EnjoyApp.translationEngine.translate("Good morning! How are you?", nativeLanguage, engine);
      toast.success(t("translationEngine.testSuccess", { result }));
    } catch (error) {
      toast.error(t("translationEngine.testFailed", { error: error instanceof Error ? error.message : String(error) }));
    } finally {
      setTesting(false);
    }
  };

  return (
    <SettingCard>
      <SettingRow label={t("translationEngine.title")} description={t("translationEngine.description")}>
        <SettingSwitch
          checked={engine.enabled}
          onCheckedChange={(enabled) => save({ enabled })}
          aria-label={t("translationEngine.title")}
        />
      </SettingRow>
      <SettingRow label={t("translationEngine.baseUrl")}>
        <SettingInput value={engine.baseUrl} onChange={(event) => save({ baseUrl: event.target.value.trim() })} />
      </SettingRow>
      <SettingRow label={t("translationEngine.model")}>
        <SettingInput value={engine.model} onChange={(event) => save({ model: event.target.value.trim() })} />
      </SettingRow>
      <SettingRow label={t("translationEngine.test")} description={t("translationEngine.testHint")}>
        <SettingButton disabled={testing || !engine.baseUrl || !engine.model} onClick={test}>
          {testing ? t("translationEngine.testing") : t("translationEngine.test")}
        </SettingButton>
      </SettingRow>
    </SettingCard>
  );
};
