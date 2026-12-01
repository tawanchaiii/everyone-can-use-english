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
import { advance, buildQuiz, startSession } from "@renderer/lib/hanzi-quiz";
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
  /** Called after a result was saved, so the page can re-read the known characters. */
  onSaved: () => void;
}) => {
  const { scope, pool, onClose, onSaved } = props;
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
            onSaved={onSaved}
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
  onSaved: () => void;
}) => {
  const { scope, pool, onClose, onSaved } = props;
  const { EnjoyApp } = useContext(AppSettingsProviderContext);
  const quiz = useMemo(() => buildQuiz(scope, pool), [scope, pool]);
  const [session, setSession] = useState(() => startSession(quiz));
  const [picked, setPicked] = useState<string | null>(null);
  const [saveFailed, setSaveFailed] = useState(false);
  const total = quiz.questions.length;
  const { queue, at, missed } = session;
  const done = at >= queue.length;
  const reviewing = at >= total;
  const score = total - missed.length;
  const passed = score >= quiz.passMark;
  const q = queue[at];

  // Saved once the first round ends, so closing during the review loses nothing.
  // A pass marks the words answered right known; a miss goes to the vocabulary to review.
  const save = async (missed: HskWord[]) => {
    const missedWords = new Set(missed.map((w) => w.word));
    const passed = total - missed.length >= quiz.passMark;
    const now = new Date().toISOString();
    try {
      for (const { word } of quiz.questions) {
        const miss = missedWords.has(word.word);
        if (!miss && !passed) continue;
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
        await EnjoyApp.localStudy.reviews.set(
          meaning.id,
          miss
            ? { status: "learning", dueAt: now }
            : { status: "known", dueAt: null }
        );
      }
      onSaved();
    } catch {
      setSaveFailed(true);
    }
  };

  const next = () => {
    const after = advance(session, quiz, picked);
    setSession(after);
    setPicked(null);
    if (at + 1 === total) save(after.missed);
  };
  const lastQuestion = at + 1 >= queue.length && picked === q?.answer;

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
          {saveFailed ? (
            <div className="text-xs text-ej-bad">{t("hanzi.testSaveFailed")}</div>
          ) : (
            missed.length > 0 && (
              <div className="text-xs text-ej-muted">{t("hanzi.testMissedSaved")}</div>
            )
          )}
          <Button size="sm" onClick={onClose}>
            {t("hanzi.testClose")}
          </Button>
        </div>
      ) : (
        <div className="space-y-4">
          <div className="text-xs text-ej-muted ej-tabular">
            {reviewing
              ? t("hanzi.testReviewProgress", { n: queue.length - at })
              : t("hanzi.testProgress", { n: at + 1, total })}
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
                {lastQuestion ? t("hanzi.testFinish") : t("hanzi.testNext")}
              </Button>
            </div>
          )}
        </div>
      )}
    </>
  );
};
