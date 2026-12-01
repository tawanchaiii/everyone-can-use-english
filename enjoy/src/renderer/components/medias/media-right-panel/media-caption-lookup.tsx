import { useContext, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { createPortal } from "react-dom";
import { t } from "i18next";
import { hasBilingualDictionary } from "@/constants/bilingual-dictionaries";
import {
  BookmarkIcon,
  BotIcon,
  CheckIcon,
  GaugeCircleIcon,
  LoaderIcon,
  Volume2Icon,
  XIcon,
} from "lucide-react";
import {
  AppSettingsProviderContext,
  MediaShadowProviderContext,
} from "@renderer/context";
import { ConversationShortcuts } from "@renderer/components";
import { toast } from "@renderer/components/ui";
import { useAiCommand } from "@renderer/hooks";
import { speakText } from "@renderer/lib/speak";
import { cn } from "@renderer/lib/utils";
import { scoreTone } from "./caption-words";
import type { LocalStudyLookup } from "@/types/local-study-api";

export type LookupAnchor = {
  /** Centre of the popover, in pixels from the left edge of the scroll pane. */
  left: number;
  /** Distance from the top of the scrolled content. */
  top: number;
  width: number;
  /** Caret offset inside the popover, so it points back at the word. */
  caret: number;
  /** Top edge of the word in scrolled content, used when the popover flips above it. */
  wordTop: number;
};

const VIEWPORT_MARGIN = 8;

// Caption tokens keep their punctuation ("index.", "“Hello"); strip it at both ends only, so "don't" stays whole.
const trimWordPunctuation = (text: string) =>
  text.trim().replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, "");

const TONE_TEXT: Record<string, string> = {
  ok: "text-ej-ok",
  warn: "text-ej-warn",
  bad: "text-ej-bad",
};

const SCORE_LABEL: Record<string, string> = {
  ok: "segment.pronunciationGood",
  warn: "segment.pronunciationWeak",
  bad: "segment.pronunciationBad",
};

const ActionButton = (props: {
  children: React.ReactNode;
  onClick?: () => void;
  disabled?: boolean;
  className?: string;
}) => (
  <button
    type="button"
    onClick={props.onClick}
    disabled={props.disabled}
    className={cn(
      "inline-flex h-7 items-center gap-1.5 rounded-[9px] border border-ej-line bg-ej-surface px-2.5",
      "text-[11px] font-semibold text-ej-ink transition-colors duration-ej",
      "hover:bg-ej-surface2 disabled:cursor-not-allowed disabled:opacity-60",
      props.className
    )}
  >
    {props.children}
  </button>
);

/**
 * Anchored dictionary card. It replaces the inline lookup panel: the meaning
 * shows up right under the word that was clicked, and closes as soon as the
 * selection changes.
 */
export const MediaCaptionLookup = (props: {
  anchor: LookupAnchor;
  word: string;
  ipa?: string;
  isPhrase: boolean;
  score?: number;
  /** The caption scroll pane the anchor coordinates are relative to. */
  pane: HTMLElement | null;
  onClose: () => void;
}) => {
  const { anchor, ipa, isPhrase, score, pane, onClose } = props;
  const word = trimWordPunctuation(props.word);
  const { EnjoyApp, learningLanguage, nativeLanguage } = useContext(AppSettingsProviderContext);
  const { caption, media } = useContext(MediaShadowProviderContext);
  const { lookupWord } = useAiCommand();
  const navigate = useNavigate();

  const [entries, setEntries] = useState<BilingualEntry[]>();
  // AI meaning for learners without an offline dictionary: undefined = loading, null = failed.
  const [aiMeaning, setAiMeaning] = useState<MeaningType | null>();
  const usesAiMeaning = !isPhrase && !hasBilingualDictionary(nativeLanguage);
  const [saving, setSaving] = useState<boolean>(false);
  const [saved, setSaved] = useState<boolean>(false);

  const context = caption?.text ?? "";

  useEffect(() => {
    setSaved(false);
    setEntries(undefined);
    setAiMeaning(undefined);
    if (isPhrase || !word) return;

    let cancelled = false;
    if (!hasBilingualDictionary(nativeLanguage)) {
      setEntries([]);
      // lookupWord caches by word + sentence, so "Add to vocabulary" reuses this result.
      lookupWord({ word, context }).then(
        (lookup) => {
          if (!cancelled) setAiMeaning(lookup?.meaning ?? null);
        },
        () => {
          if (!cancelled) setAiMeaning(null);
        }
      );
      return () => {
        cancelled = true;
      };
    }

    EnjoyApp.bilingual.lookup("en-vi", word).then(
      (found: BilingualEntry[]) => {
        if (!cancelled) setEntries(found ?? []);
      },
      () => {
        if (!cancelled) setEntries([]);
      }
    );

    return () => {
      cancelled = true;
    };
  }, [word, isPhrase, nativeLanguage, context]);

  const entry = entries?.[0];
  const meaning =
    entry?.senses
      ?.flatMap((sense) => sense.glosses)
      .filter(Boolean)
      .slice(0, 3)
      .join("; ") || aiMeaning?.translation;
  const pos = entry?.pos || aiMeaning?.pos;
  const loadingMeaning = entries === undefined || (usesAiMeaning && aiMeaning === undefined);

  const handleSpeak = () => {
    if (!speakText(word, learningLanguage)) {
      toast.error(t("bilingual.noSpeechVoice"));
    }
  };

  const handleSave = () => {
    if (saving || saved) return;

    setSaving(true);
    lookupWord({ word, context })
      .then(async (lookup) => {
        if (!lookup?.meaning) throw new Error(t("lookupFailed"));
        // The vocabulary page lists local-study meanings, not cached lookups.
        await EnjoyApp.localStudy.meanings.upsert({
          lookup: lookup as LocalStudyLookup,
          language: media?.language || learningLanguage,
        });
        setSaved(true);
        toast.success(t("wordLookup.savedToVocabularyToast", { word }), {
          action: { label: t("wordLookup.openVocabulary"), onClick: () => navigate("/vocabulary") },
        });
      })
      .catch((err) => toast.error(err.message))
      .finally(() => setSaving(false));
  };

  const tone = typeof score === "number" ? scoreTone(score) : null;

  // Render in a fixed portal so the scroll pane (overflow-y: auto) cannot clip
  // the popover. Position it from the word's on-screen rect, flip above the word
  // when there is no room below (Thai labels make it taller), keep it inside the
  // window, and follow the word while the pane scrolls.
  const popoverRef = useRef<HTMLDivElement>(null);
  const [position, setPosition] = useState<{ top: number; left: number; caret: number; above: boolean }>();
  useLayoutEffect(() => {
    const popover = popoverRef.current;
    if (!popover || !pane) return;
    const place = () => {
      const paneRect = pane.getBoundingClientRect();
      const height = popover.offsetHeight;
      const below = paneRect.top + anchor.top - pane.scrollTop;
      const wordTop = paneRect.top + anchor.wordTop - pane.scrollTop;
      const above = below + height > window.innerHeight - VIEWPORT_MARGIN && wordTop - 10 - height >= VIEWPORT_MARGIN;
      const wanted = paneRect.left + anchor.left;
      const half = anchor.width / 2;
      const left = Math.min(Math.max(wanted, half + VIEWPORT_MARGIN), window.innerWidth - half - VIEWPORT_MARGIN);
      setPosition({ top: above ? wordTop - 10 : below, left, caret: anchor.caret + (wanted - left), above });
    };
    place();
    pane.addEventListener("scroll", place, { passive: true });
    window.addEventListener("resize", place);
    return () => {
      pane.removeEventListener("scroll", place);
      window.removeEventListener("resize", place);
    };
  }, [anchor, pane, word, entries, aiMeaning, saved]);
  const above = position?.above ?? false;

  return createPortal(
    <div
      ref={popoverRef}
      className="fixed z-50"
      style={{
        left: position?.left ?? anchor.left,
        top: position?.top ?? anchor.top,
        width: anchor.width,
        boxSizing: "border-box",
        transform: above ? "translate(-50%, -100%)" : "translateX(-50%)",
        visibility: position ? "visible" : "hidden",
      }}
      onClick={(event) => event.stopPropagation()}
    >
      {/* animate-rise animates transform, so it must not sit on the element that is translated into place. */}
      <div className="relative animate-rise rounded-[14px] border border-ej-line bg-ej-surface px-3.5 py-3 shadow-ej">
        <span
          className={cn(
            "absolute size-[11px] rotate-45 border-ej-line bg-ej-surface",
            above ? "border-b border-r" : "border-l border-t"
          )}
          style={above ? { bottom: -6, left: position?.caret ?? anchor.caret } : { top: -6, left: position?.caret ?? anchor.caret }}
        />

        <div className="relative flex items-start gap-2">
          <div className="min-w-0 flex-1">
            <span className="font-literata text-[20px] font-semibold leading-[1.3] text-ej-ink">
              {word}
            </span>
            {ipa && (
              <span className="ml-2 break-words font-ipa text-[13px] text-ej-muted">
                {ipa}
              </span>
            )}
          </div>

          <button
            type="button"
            aria-label={t("close")}
            onClick={onClose}
            className="-mr-1 -mt-0.5 flex size-6 shrink-0 items-center justify-center rounded-[7px] text-ej-muted transition-colors duration-ej hover:bg-ej-surface2 hover:text-ej-ink"
          >
            <XIcon className="size-3.5" />
          </button>
        </div>

        {!isPhrase && pos && (
          <div className="mt-1 text-[10.5px] font-bold uppercase tracking-[0.1em] text-ej-accent-ink">
            {t(`bilingual.pos.${pos}`, { defaultValue: pos })}
          </div>
        )}

        <p className="mt-1.5 select-text text-[12.5px] leading-[1.55] text-ej-ink2">
          {isPhrase
            ? t("wordLookup.phraseHint")
            : loadingMeaning
              ? t(usesAiMeaning ? "wordLookup.aiMeaningLoading" : "bilingual.loading")
              : meaning || t("wordLookup.notInDictionary")}
        </p>

        {!isPhrase && tone && (
          <div className="mt-2 flex items-center gap-1.5">
            <GaugeCircleIcon className={cn("size-[13px]", TONE_TEXT[tone])} />
            <span
              className={cn(
                "text-[11.5px] font-semibold ej-tabular",
                TONE_TEXT[tone]
              )}
            >
              {t("wordLookup.pronunciation", {
                score,
                label: t(SCORE_LABEL[tone]),
              })}
            </span>
          </div>
        )}

        <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
          <ActionButton onClick={handleSpeak}>
            <Volume2Icon className="size-3 text-ej-accent" />
            {t("wordLookup.listen")}
          </ActionButton>

          <ActionButton onClick={handleSave} disabled={saving}>
            {saving ? (
              <LoaderIcon className="size-3 animate-spin" />
            ) : saved ? (
              <CheckIcon className="size-3 text-ej-ok" />
            ) : (
              <BookmarkIcon className="size-3" />
            )}
            {saved
              ? t("wordLookup.savedToVocabulary")
              : t("wordLookup.addToVocabulary")}
          </ActionButton>

          <ConversationShortcuts
            prompt={t("wordLookup.askAiPrompt", { word, sentence: context })}
            title={t("wordLookup.askAi")}
            trigger={
              <ActionButton>
                <BotIcon className="size-3" />
                {t("wordLookup.askAi")}
              </ActionButton>
            }
          />
        </div>
      </div>
    </div>,
    document.body
  );
};
