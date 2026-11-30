import { useEffect, useRef, useState } from "react";
import HanziWriter from "hanzi-writer";
import { t } from "i18next";
import { RotateCcwIcon } from "lucide-react";
import {
  Button,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@renderer/components/ui";
import { HskWord, hskLevelName, pinyinOfChar } from "@renderer/lib/hanzi-units";

const loadStrokes = (
  char: string,
  onComplete: (data: any) => void,
  onError: (err?: unknown) => void
) => {
  fetch(`./assets/hanzi/${char.codePointAt(0)!.toString(16)}.json`)
    .then((res) => (res.ok ? res.json() : Promise.reject(res.status)))
    .then(onComplete)
    .catch(onError);
};

export const HanziCharDialog = (props: {
  char: string | null;
  words: HskWord[];
  /** HSK 3.0 level where the character first appears. */
  level?: number;
  /** HSK 2.0 level, absent when the character is not in HSK 2.0. */
  hsk2?: number;
  onClose: () => void;
}) => {
  const { char, words, level, hsk2, onClose } = props;
  const [box, setBox] = useState<HTMLDivElement | null>(null);
  const writer = useRef<HanziWriter>();
  const [failed, setFailed] = useState(false);

  // `box` is state because Radix mounts the dialog content after `char` is set.
  useEffect(() => {
    if (!char || !box) return;
    setFailed(false);
    box.innerHTML = "";
    // HanziWriter's default grays vanish on the dark theme: take the theme's ink and line colors.
    const theme = getComputedStyle(box);
    writer.current = HanziWriter.create(box, char, {
      width: 200,
      height: 200,
      padding: 10,
      strokeColor: theme.color,
      outlineColor: theme.borderTopColor,
      charDataLoader: loadStrokes,
      onLoadCharDataError: () => setFailed(true),
      onLoadCharDataSuccess: () => writer.current?.animateCharacter(),
    });
    return () => {
      writer.current?.cancelQuiz();
      writer.current = undefined;
    };
  }, [char, box]);

  const using = char ? words.filter((w) => w.word.includes(char)) : [];

  return (
    <Dialog open={!!char} onOpenChange={(o) => !o && onClose()}>
      {/* The dialog is a grid; minmax(0,1fr) keeps a long meaning from widening it past its frame. */}
      <DialogContent className="max-w-md grid-cols-[minmax(0,1fr)]">
        <DialogHeader>
          <DialogTitle className="text-ej-ink">
            {char}{" "}
            <span className="text-sm font-normal text-ej-muted">
              {char && pinyinOfChar(char, using)}
            </span>
          </DialogTitle>
          {level !== undefined && (
            <div className="flex gap-1.5 pt-1">
              <span className="rounded-md border border-ej-line px-1.5 py-0.5 text-[11px] text-ej-ink2">
                HSK 3.0 · {hskLevelName(level)}
              </span>
              <span className="rounded-md border border-ej-line px-1.5 py-0.5 text-[11px] text-ej-ink2">
                HSK 2.0 · {hsk2 ?? "-"}
              </span>
            </div>
          )}
        </DialogHeader>
        <div className="flex flex-col items-center gap-2">
          <div
            ref={setBox}
            className="rounded-ej-lg border border-ej-line bg-ej-surface text-ej-ink"
          />
          {failed && (
            <div className="text-xs text-ej-bad">{t("hanzi.loadFailed")}</div>
          )}
          <Button
            variant="outline"
            size="sm"
            onClick={() => writer.current?.animateCharacter()}
          >
            <RotateCcwIcon className="size-3.5 mr-1" />
            {t("hanzi.replay")}
          </Button>
        </div>
        <div>
          <div className="ej-label mb-1 text-ej-muted">{t("hanzi.words")}</div>
          <ul className="max-h-48 overflow-y-auto divide-y divide-ej-line text-sm">
            {using.map((w) => (
              <li key={w.word} className="flex items-baseline gap-3 py-1.5">
                <span className="shrink-0 text-ej-ink">{w.word}</span>
                <span className="shrink-0 text-ej-muted">{w.pinyin}</span>
                <span className="min-w-0 flex-1 break-words text-ej-ink2">
                  {w.meaning}
                </span>
              </li>
            ))}
          </ul>
        </div>
      </DialogContent>
    </Dialog>
  );
};
