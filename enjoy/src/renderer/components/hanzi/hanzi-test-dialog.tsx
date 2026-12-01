import { useContext, useMemo, useState } from "react";
import { t } from "i18next";
import {
  Button,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@renderer/components/ui";
import { AppSettingsProviderContext } from "@renderer/context";
import { HskWord } from "@renderer/lib/hanzi-units";
import { buildQuiz } from "@renderer/lib/hanzi-quiz";
import { cn } from "@renderer/lib/utils";

// One fixed context makes a repeated pass reuse the same vocabulary entries.
const CONTEXT = "HSK 3.0";

export type HanziTestScope = {
  title: string;
  /** The characters the test covers: the scope's not yet known ones, or all when every one is known. */
  chars: string[];
  words: HskWord[];
  /** A new seed per attempt, so a retake asks other words. */
  seed: number;
};

export const HanziTestDialog = (props: {
  scope: HanziTestScope | null;
  pool: HskWord[];
  onClose: () => void;
  /** Called after a pass was saved, so the page can re-read the known characters. */
  onPassed: () => void;
}) => {
  const { scope, pool, onClose, onPassed } = props;
  return (
    <Dialog open={!!scope} onOpenChange={(o) => !o && onClose()}>
      {/* The dialog is a grid; minmax(0,1fr) keeps a long meaning from widening it. */}
      <DialogContent className="max-w-md grid-cols-[minmax(0,1fr)]">
        {scope && (
          <TestBody
            key={scope.title}
            scope={scope}
            pool={pool}
            onClose={onClose}
            onPassed={onPassed}
          />
        )}
      </DialogContent>
    </Dialog>
  );
};

const TestBody = (props: {
  scope: HanziTestScope;
  pool: HskWord[];
  onClose: () => void;
  onPassed: () => void;
}) => {
  const { scope, pool, onClose, onPassed } = props;
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const quiz = useMemo(() => buildQuiz(scope, pool), [scope, pool]);
  const [at, setAt] = useState(0);
  const [picked, setPicked] = useState<string | null>(null);
  const [score, setScore] = useState(0);
  const [saveFailed, setSaveFailed] = useState(false);
  const total = quiz.questions.length;
  const done = at >= total;
  const passed = done && score >= quiz.passMark;
  const q = quiz.questions[at];

  const finish = async (finalScore: number) => {
    if (finalScore < quiz.passMark) return;
    try {
      for (const { word } of quiz.questions) {
        const meaning = await EnjoyApp.localStudy.meanings.upsert({
          lookup: {
            word: word.word,
            context: CONTEXT,
            meaning: {
              word: word.word,
              pronunciation: word.pinyin,
              // English gloss only; `translation` is for the learner's native language.
              definition: word.meaning,
            },
          },
          language: "zh-CN",
        });
        await EnjoyApp.localStudy.reviews.set(meaning.id, {
          status: "known",
          dueAt: null,
        });
      }
      onPassed();
    } catch {
      setSaveFailed(true);
    }
  };

  const next = () => {
    const gained = picked === q.answer ? 1 : 0;
    setScore(score + gained);
    setPicked(null);
    setAt(at + 1);
    if (at + 1 >= total) finish(score + gained);
  };

  return (
    <>
      <DialogHeader>
        <DialogTitle className="text-ej-ink">{scope.title}</DialogTitle>
      </DialogHeader>
      {total === 0 ? (
        <div className="text-sm text-ej-muted">{t("hanzi.testEmpty")}</div>
      ) : done ? (
        <div className="space-y-4">
          <div className={cn("text-sm", passed ? "text-ej-ok" : "text-ej-bad")}>
            {passed
              ? t("hanzi.testPassed", { score, total })
              : t("hanzi.testFailed", { score, total, pass: quiz.passMark })}
          </div>
          {saveFailed && (
            <div className="text-xs text-ej-bad">{t("hanzi.testSaveFailed")}</div>
          )}
          <Button size="sm" onClick={onClose}>
            {t("hanzi.testClose")}
          </Button>
        </div>
      ) : (
        <div className="space-y-4">
          <div className="text-xs text-ej-muted ej-tabular">
            {t("hanzi.testProgress", { n: at + 1, total })}
          </div>
          <div className="text-center">
            <div className="text-4xl text-ej-ink">{q.word.word}</div>
            <div className="mt-1 text-xs text-ej-muted">
              {q.ask === "pinyin"
                ? t("hanzi.testAskPinyin")
                : t("hanzi.testAskMeaning")}
            </div>
          </div>
          <div className="grid gap-2">
            {q.choices.map((choice) => {
              const right = picked !== null && choice === q.answer;
              const wrong = picked === choice && choice !== q.answer;
              return (
                <button
                  key={choice}
                  type="button"
                  disabled={picked !== null}
                  onClick={() => setPicked(choice)}
                  className={cn(
                    "rounded-lg border px-3 py-2 text-left text-sm break-words transition-colors duration-ej",
                    right && "border-ej-ok bg-ej-ok-soft text-ej-ok",
                    wrong && "border-ej-bad text-ej-bad",
                    !right && !wrong && "border-ej-line bg-ej-surface text-ej-ink",
                    picked === null && "hover:border-ej-accent"
                  )}
                >
                  {choice}
                </button>
              );
            })}
          </div>
          {picked !== null && (
            <div className="flex items-center justify-between gap-3">
              <span
                className={cn(
                  "min-w-0 break-words text-xs",
                  picked === q.answer ? "text-ej-ok" : "text-ej-bad"
                )}
              >
                {picked === q.answer
                  ? t("hanzi.testCorrect")
                  : t("hanzi.testWrong", { answer: q.answer })}
              </span>
              <Button size="sm" onClick={next}>
                {at + 1 >= total ? t("hanzi.testFinish") : t("hanzi.testNext")}
              </Button>
            </div>
          )}
        </div>
      )}
    </>
  );
};
