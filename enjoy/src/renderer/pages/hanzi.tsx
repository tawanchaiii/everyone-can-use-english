import { useContext, useEffect, useState } from "react";
import { t } from "i18next";
import { EjPage, EjPageHeader } from "@renderer/components/enjoy";
import { Progress } from "@renderer/components/ui";
import { AppSettingsProviderContext } from "@renderer/context";
import { HanziCharDialog } from "@renderer/components/hanzi/hanzi-char-dialog";
import {
  HanziLevel,
  HanziUnit,
  HskWord,
  buildHanziLevels,
  hskLevelName,
  knownCharsOf,
} from "@renderer/lib/hanzi-units";
import { cn } from "@renderer/lib/utils";

const CharTile = (props: {
  char: string;
  known: boolean;
  caption?: string;
  onClick: () => void;
}) => (
  <button
    type="button"
    onClick={props.onClick}
    className={cn(
      "aspect-square rounded-lg border flex flex-col items-center justify-center gap-0.5 transition-colors duration-ej",
      props.known
        ? "border-ej-ok bg-ej-ok-soft text-ej-ok"
        : "border-ej-line bg-ej-surface text-ej-ink hover:border-ej-accent"
    )}
  >
    <span className="text-2xl leading-none">{props.char}</span>
    {props.caption && (
      <span className="text-[10px] leading-none text-ej-muted">{props.caption}</span>
    )}
  </button>
);

export default function HanziPage() {
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const [levels, setLevels] = useState<HanziLevel[]>([]);
  const [hsk2, setHsk2] = useState<Record<string, number>>({});
  const [known, setKnown] = useState<Set<string>>(new Set());
  const [error, setError] = useState(false);
  const [open, setOpen] = useState<{ char: string; unit: HanziUnit } | null>(null);

  // The word lists are separate chunks, so the page paints before they arrive.
  useEffect(() => {
    Promise.all([import("@/constants/hsk.json"), import("@/constants/hsk-chars.json")])
      .then(([words, chars]) => {
        setLevels(buildHanziLevels(words.default as HskWord[]));
        setHsk2(chars.default as Record<string, number>);
      })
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
                  HSK {hskLevelName(level.level)}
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
                        <CharTile
                          key={char}
                          char={char}
                          known={known.has(char)}
                          onClick={() => setOpen({ char, unit })}
                        />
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
        words={open?.unit.words ?? []}
        level={open?.unit.level}
        hsk2={open ? hsk2[open.char] : undefined}
        onClose={() => setOpen(null)}
      />
    </EjPage>
  );
}
