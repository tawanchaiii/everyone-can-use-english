import { useContext, useEffect, useMemo, useState } from "react";
import { t } from "i18next";
import { EjPage, EjPageHeader } from "@renderer/components/enjoy";
import { Progress } from "@renderer/components/ui";
import { AppSettingsProviderContext } from "@renderer/context";
import { HanziCharDialog } from "@renderer/components/hanzi/hanzi-char-dialog";
import {
  HanziLevel,
  HskWord,
  buildHanziLevels,
  knownCharsOf,
} from "@renderer/lib/hanzi-units";
import { cn } from "@renderer/lib/utils";

const levelName = (level: number) => `HSK ${level === 7 ? "7-9" : level}`;

export default function HanziPage() {
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const [levels, setLevels] = useState<HanziLevel[]>([]);
  const [known, setKnown] = useState<Set<string>>(new Set());
  const [error, setError] = useState(false);
  const [open, setOpen] = useState<{ char: string; words: HskWord[] } | null>(
    null
  );

  // The word list is a separate chunk, so the page paints before it arrives.
  useEffect(() => {
    import("@/constants/hsk.json")
      .then((m) => setLevels(buildHanziLevels(m.default as HskWord[])))
      .catch(() => setError(true));
  }, []);

  useEffect(() => {
    (async () => {
      const words: string[] = [];
      for (let page: number | null = 1; page; ) {
        const res = await EnjoyApp.localStudy.meanings.list({
          status: "known",
          page,
          items: 100,
        });
        words.push(...res.meanings.map((m) => m.word));
        page = res.next;
      }
      setKnown(knownCharsOf(words));
    })().catch(() => setError(true));
  }, [EnjoyApp]);

  const total = useMemo(
    () => levels.reduce((n, l) => n + l.chars.length, 0),
    [levels]
  );

  return (
    <EjPage>
      <EjPageHeader
        title={t("sidebar.hanzi")}
        description={t("hanzi.description")}
      />
      {error && <div className="text-xs text-ej-bad">{t("hanzi.loadFailed")}</div>}
      {levels.map((level) => {
        const knownCount = level.chars.filter((c) => known.has(c)).length;
        return (
          <section key={level.level} className="mb-8">
            <div className="mb-3 flex items-center gap-3">
              <h2 className="text-base font-bold text-ej-ink">
                {levelName(level.level)}
              </h2>
              <span className="text-xs text-ej-muted ej-tabular">
                {t("hanzi.progress", {
                  known: knownCount,
                  total: level.chars.length,
                })}
              </span>
              <Progress
                className="h-1.5 w-32 bg-ej-line"
                indicatorClassName="bg-ej-ok"
                value={(knownCount / level.chars.length) * 100}
              />
            </div>
            <div className="space-y-4">
              {level.units.map((unit) => (
                <div key={unit.id}>
                  <div className="ej-label mb-1.5 text-ej-muted">
                    {t("hanzi.unit", { n: unit.index + 1 })}
                  </div>
                  <div className="grid grid-cols-5 gap-2 sm:grid-cols-10">
                    {unit.chars.map((char) => (
                      <button
                        key={char}
                        type="button"
                        onClick={() => setOpen({ char, words: unit.words })}
                        className={cn(
                          "aspect-square rounded-lg border text-2xl transition-colors duration-ej",
                          known.has(char)
                            ? "border-ej-ok bg-ej-ok-soft text-ej-ok"
                            : "border-ej-line bg-ej-surface text-ej-ink hover:border-ej-accent"
                        )}
                      >
                        {char}
                      </button>
                    ))}
                  </div>
                </div>
              ))}
            </div>
          </section>
        );
      })}
      <HanziCharDialog
        char={open?.char ?? null}
        words={open?.words ?? []}
        onClose={() => setOpen(null)}
      />
    </EjPage>
  );
}
