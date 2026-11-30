import { t } from "i18next";
import { useCallback, useContext, useEffect, useState } from "react";
import { AppSettingsProviderContext } from "@renderer/context";
import { cn } from "@renderer/lib/utils";
import { SettingButton, SettingCard, SettingRow } from "./settings-primitives";

const STATE_STYLE: Record<LocalAiStatus["state"], string> = {
  ready: "bg-ej-ok-soft text-ej-ok",
  not_running: "bg-ej-bad-soft text-ej-bad",
  not_ready: "bg-ej-warn-soft text-ej-warn",
};

/** Are the servers behind the local translation, transcription and speech engines up and ready? */
export const LocalAiStatusSettings = () => {
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const [statuses, setStatuses] = useState<LocalAiStatus[]>([]);
  const [checking, setChecking] = useState<"quick" | "deep" | null>(null);
  const [error, setError] = useState("");

  // `deep` also sends one tiny request to each server, which they handle one at a time.
  const refresh = useCallback(
    async (deep: boolean) => {
      setChecking(deep ? "deep" : "quick");
      setError("");
      try {
        setStatuses(await EnjoyApp.localAi.status(deep));
      } catch (failure) {
        setError(failure instanceof Error ? failure.message : String(failure));
      } finally {
        setChecking(null);
      }
    },
    [EnjoyApp]
  );

  useEffect(() => {
    void refresh(false);
  }, [refresh]);

  return (
    <SettingCard>
      <SettingRow label={t("localAiStatus.title")} description={t("localAiStatus.description")}>
        <div className="flex gap-2">
          <SettingButton disabled={checking !== null} onClick={() => refresh(false)}>
            {checking === "quick" ? t("localAiStatus.checking") : t("localAiStatus.refresh")}
          </SettingButton>
          <SettingButton disabled={checking !== null} onClick={() => refresh(true)}>
            {checking === "deep" ? t("localAiStatus.checking") : t("localAiStatus.runTest")}
          </SettingButton>
        </div>
      </SettingRow>
      {error && <SettingRow label={t("localAiStatus.failed")} description={error} />}
      {statuses.map((status) => (
        <SettingRow
          key={status.role}
          label={t(`localAiStatus.role.${status.role}`)}
          description={[status.baseUrl, status.reason].filter(Boolean).join(" · ")}
        >
          <span
            className={cn(
              "rounded-full px-2 py-0.5 text-[11px] font-semibold",
              STATE_STYLE[status.state]
            )}
          >
            {t(`localAiStatus.state.${status.state}`)}
          </span>
        </SettingRow>
      ))}
    </SettingCard>
  );
};
