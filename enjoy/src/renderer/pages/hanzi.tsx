import { useCallback, useContext, useEffect, useMemo, useState } from "react";
import { t } from "i18next";
import { EjPage, EjPageHeader, EjSearchInput } from "@renderer/components/enjoy";
import { Button, Progress } from "@renderer/components/ui";
import { AppSettingsProviderContext } from "@renderer/context";
import { HanziTestDialog, HanziTestScope } from "@renderer/components/hanzi/hanzi-test-dialog";
import { HanziCharDialog } from "@renderer/components/hanzi/hanzi-char-dialog";
import {
  HanziLevel,
  HanziUnit,
  HskWord,
  buildHanziIndex,
  buildHanziLevels,
  hskLevelName,
  knownCharsOf,
  searchHanzi,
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
  const [hskWords, setHskWords] = useState<HskWord[]>([]);
  const [hsk2, setHsk2] = useState<Record<string, number>>({});
  const [known, setKnown] = useState<Set<string>>(new Set());
  const [query, setQuery] = useState("");
  const [error, setError] = useState(false);
  const [test, setTest] = useState<{ scope: HanziTestScope; pool: HskWord[] } | null>(null);
  const [open, setOpen] = useState<{ char: string; unit: HanziUnit } | null>(null);

  // The word lists are separate chunks, so the page paints before they arrive.
  useEffect(() => {
    Promise.all([import("@/constants/hsk.json"), import("@/constants/hsk-chars.json")])
      .then(([words, chars]) => {
        setHskWords(words.default as HskWord[]);
        setLevels(buildHanziLevels(words.default as HskWord[]));
        setHsk2(chars.default as Record<string, number>);
      })
      .catch(() => setError(true));
  }, []);

  const loadKnown = useCallback(async () => {
    try {
      const words: string[] = [];
      for (let page: number | null = 1; page; ) {
        const res = await EnjoyApp.localStudy.meanings.list({
          status: "known",
          language: "zh",
          page,
          items: 100,
        });
        words.push(...res.meanings.map((m) => m.word));
        page = res.next;
      }
      setKnown(knownCharsOf(words));
    } catch {
      setError(true);
    }
  }, [EnjoyApp]);

  useEffect(() => {
    loadKnown();
  }, [loadKnown]);

  const index = useMemo(() => buildHanziIndex(levels), [levels]);
  const hits = useMemo(() => searchHanzi(index, query), [index, query]);
  // Distractors come from the level's whole word list; a level test also tests from it.
  // A test covers the characters not yet known, so each pass moves on to new ones.
  const startTest = (from: HanziLevel | HanziUnit, title: string) => {
    const pool = hskWords.filter((w) => w.level === from.level);
    const words = "units" in from ? pool : from.words;
    const unknown = from.chars.filter((c) => !known.has(c));
    const chars = unknown.length ? unknown : from.chars;
    setTest({ scope: { title, chars, words, seed: Date.now() }, pool });
  };
  const searching = query.trim() !== "";

  return (
    <EjPage>
      <EjPageHeader
        title={t("sidebar.hanzi")}
        description={t("hanzi.description")}
      />
      <EjSearchInput
        value={query}
        onChange={setQuery}
        placeholder={t("hanzi.searchPlaceholder")}
        className="mb-6 max-w-[420px]"
      />
      {error && <div className="text-xs text-ej-bad">{t("hanzi.loadFailed")}</div>}

      {searching ? (
        hits.length ? (
          <div className="grid grid-cols-5 gap-2 sm:grid-cols-10">
            {hits.map((hit) => (
              <CharTile
                key={hit.char}
                char={hit.char}
                known={known.has(hit.char)}
                caption={`${hit.pinyin} · HSK ${hskLevelName(hit.unit.level)}`}
                onClick={() => setOpen({ char: hit.char, unit: hit.unit })}
              />
            ))}
          </div>
        ) : (
          <div className="text-xs text-ej-muted">{t("hanzi.noResults")}</div>
        )
      ) : (
        levels.map((level) => {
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
                <Button
                  variant="outline"
                  size="sm"
                  className="ml-auto"
                  onClick={() => startTest(level, t("hanzi.testLevelTitle", { level: hskLevelName(level.level) }))}
                >
                  {t("hanzi.testOut")}
                </Button>
              </div>
              <div className="space-y-4">
                {level.units.map((unit) => (
                  <div key={unit.id}>
                    <div className="mb-1.5 flex items-center justify-between">
                      <span className="ej-label text-ej-muted">
                        {t("hanzi.unit", { n: unit.index + 1 })}
                      </span>
                      <Button
                        variant="ghost"
                        size="sm"
                        className="h-6 px-2 text-xs"
                        onClick={() => startTest(unit, t("hanzi.testUnitTitle", { n: unit.index + 1 }))}
                      >
                        {t("hanzi.testOut")}
                      </Button>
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
        })
      )}
      <HanziTestDialog
        scope={test?.scope ?? null}
        pool={test?.pool ?? []}
        onClose={() => setTest(null)}
        onPassed={loadKnown}
      />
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
