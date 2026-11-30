//! Study timeline from aligned words (`src/main/learning-asr/alignment.ts` and `text.ts`):
//! `alignStudyWindow`, `validateStudyWords` and `buildStudyTimeline`. The whisper engine
//! (fallback and second repair engine) is dropped with whisper.cpp (ADR-004), so a window
//! the DTW pass cannot align after the zero-duration repair needs review.

use super::{Entry, Kind, SAMPLE_RATE, align};
use crate::asr::AsrError;
use icu_normalizer::ComposingNormalizerBorrowed;
use jieba_rs::Jieba;
use regex::Regex;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;

const TIME_EPSILON: f64 = 1e-6;
const LOCAL_REPAIR_PLANS: [(f64, usize); 3] = [(5.0, 0), (5.0, 4), (9.0, 0)];
const LOCAL_REPAIR_PADDING_SECONDS: f64 = 0.4;
const MAX_LOCAL_REPAIR_SECONDS: f64 = 15.0;
const MAX_ZERO_DURATION_REPAIRS: usize = 3;
const ABBREVIATIONS: [&str; 12] = [
    "dr", "mr", "mrs", "ms", "prof", "sr", "jr", "st", "vs", "etc", "eg", "ie",
];

fn pattern(source: &str) -> Regex {
    Regex::new(source).unwrap_or_else(|e| panic!("invalid pattern {source}: {e}"))
}

static WORD: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?:\p{N}{1,3}(?:,\p{N}{3})+(?:\.\p{N}+)?|[\p{L}\p{M}\p{N}]+(?:['’‘`.-][\p{L}\p{M}\p{N}]+)*)",
    )
});
static GROUPED_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\p{N}{1,3}(?:,\p{N}{3})+(?:\.\p{N}+)?$"));
static NON_LEXICAL: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^\p{L}\p{M}\p{N}']"));
static UNIT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"[\p{L}\p{M}\p{N}]+(?:['.-][\p{L}\p{M}\p{N}]+)*"));

static HAN: LazyLock<Regex> = LazyLock::new(|| pattern(r"\p{Han}"));
/// A lexical unit of Chinese text is one Han character; any other run stays whole.
static UNIT_PIECE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\p{Han}|[^\p{Han}]+"));
static JIEBA: LazyLock<Jieba> = LazyLock::new(Jieba::new);

#[derive(Debug)]
pub struct StudyAlignment {
    pub words: Vec<Entry>,
    pub omitted_phone_timings: usize,
    /// The DTW ranges needed `repair_word_ranges` (ADR-021).
    pub repaired: bool,
}

fn review(message: &str) -> AsrError {
    AsrError {
        code: "asr_review_required",
        message: message.into(),
        retry_after_ms: None,
        range: None,
    }
}

/// `text.normalize("NFKC").toLocaleLowerCase().replace(/[’‘`]/gu, "'")`.
fn fold(text: &str) -> String {
    ComposingNormalizerBorrowed::new_nfkc()
        .normalize(text)
        .to_lowercase()
        .replace(['’', '‘', '`'], "'")
}

/// `lexicalKey`.
pub fn lexical_key(text: &str) -> String {
    NON_LEXICAL.replace_all(&fold(text), "").into_owned()
}

/// `lexicalUnits`.
pub fn lexical_units(text: &str) -> Vec<String> {
    let folded = fold(text);
    UNIT.find_iter(&folded)
        .map(|m| lexical_key(m.as_str()))
        .filter(|k| !k.is_empty())
        .flat_map(|k| {
            if HAN.is_match(&k) {
                UNIT_PIECE
                    .find_iter(&k)
                    .map(|m| m.as_str().to_string())
                    .collect()
            } else {
                vec![k]
            }
        })
        .collect()
}

/// `equalText`.
pub fn equal_text(left: &str, right: &str) -> bool {
    lexical_units(left) == lexical_units(right)
}

/// Han, CJK punctuation and fullwidth forms: text that Chinese writes without spaces.
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{303F}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}' | '\u{FF00}'..='\u{FFEF}' | '\u{20000}'..='\u{2FFFF}')
}

/// `joinWordText`, except that no space goes next to Han or CJK punctuation, so Chinese
/// words join back into the transcript they were cut from.
pub fn join_word_text(words: &[Entry]) -> String {
    static BEFORE_CLOSING: LazyLock<Regex> = LazyLock::new(|| pattern(r"\s+([,.;:!?%)\]}])"));
    static AFTER_OPENING: LazyLock<Regex> = LazyLock::new(|| pattern(r"([\[({])\s+"));
    static CLOCK: LazyLock<Regex> = LazyLock::new(|| pattern(r"(\d):\s+(\d)"));
    let mut joined = String::new();
    for word in words {
        let glued = joined.chars().next_back().is_some_and(is_cjk)
            || word.text.chars().next().is_some_and(is_cjk);
        if !joined.is_empty() && !glued {
            joined.push(' ');
        }
        joined.push_str(&word.text);
    }
    let joined = BEFORE_CLOSING.replace_all(&joined, "$1");
    let joined = AFTER_OPENING.replace_all(&joined, "$1");
    // JS uses a lookahead for the digit after the colon; put it back.
    CLOCK.replace_all(&joined, "$1:$2").trim().to_string()
}

struct Span {
    text: String,
    start: usize,
    end: usize,
    key: String,
}

/// One span per word; a run containing Han is cut into words by jieba (the same text always
/// gives the same cut), and a cut piece without a lexical key is left to the text between spans.
fn text_spans(text: &str) -> Vec<Span> {
    let span = |text: &str, start: usize| Span {
        text: text.into(),
        start,
        end: start + text.len(),
        key: lexical_key(text),
    };
    WORD.find_iter(text)
        .flat_map(|m| {
            if !HAN.is_match(m.as_str()) {
                return vec![span(m.as_str(), m.start())];
            }
            let mut start = m.start();
            let mut spans = Vec::new();
            for piece in JIEBA.cut(m.as_str(), true) {
                spans.push(span(piece.word, start));
                start += piece.word.len();
            }
            spans.retain(|s| !s.key.is_empty());
            spans
        })
        .collect()
}

fn display_text(spans: &[Span], index: usize, transcript: &str) -> String {
    let span = &spans[index];
    let leading = if index == 0 {
        transcript[..span.start].trim()
    } else {
        ""
    };
    let next = spans.get(index + 1).map_or(transcript.len(), |s| s.start);
    format!(
        "{leading}{}{}",
        span.text,
        transcript[span.end..next].trim()
    )
}

/// Groups consecutive raw words whose keys concatenate to each transcript span's key:
/// (span index, first raw index, end raw index). `lenient` accepts punctuation-only entries
/// inside grouped numbers (`normalizeNumericPunctuation`).
fn group_words(
    raw: &[Entry],
    spans: &[Span],
    lenient: bool,
) -> Result<Vec<(usize, usize, usize, bool)>, AsrError> {
    let mut groups = Vec::new();
    let mut index = 0;
    for (span_index, span) in spans.iter().enumerate() {
        let start = index;
        let (mut key, mut punctuation) = (String::new(), false);
        while index < raw.len() && key != span.key {
            let raw_key = lexical_key(&raw[index].text);
            if raw_key.is_empty() || raw[index].kind != Kind::Word {
                if !lenient || !GROUPED_NUMBER.is_match(&span.text) {
                    return Err(review("Alignment returned a non-lexical word entry."));
                }
                punctuation = true;
            }
            key.push_str(&raw_key);
            index += 1;
            if !span.key.starts_with(&key) {
                return Err(review("Alignment changed the requested lexical text."));
            }
        }
        if key != span.key || index == start {
            return Err(review("Alignment did not cover a requested lexical word."));
        }
        groups.push((span_index, start, index, punctuation));
    }
    if index != raw.len() {
        return Err(review("Alignment returned extra lexical words."));
    }
    Ok(groups)
}

/// `normalizeNumericPunctuation`: echogarden splits "1,000" into "1", ",", "000"; join them back.
fn normalize_numeric_punctuation(
    raw: &[Entry],
    transcript: &str,
    duration: f64,
) -> Result<Vec<Entry>, AsrError> {
    let spans = text_spans(transcript);
    let mut normalized = Vec::new();
    for (span_index, start, end, punctuation) in group_words(raw, &spans, true)? {
        let group = &raw[start..end];
        if !punctuation {
            normalized.extend_from_slice(group);
            continue;
        }
        if group.iter().map(|e| e.text.as_str()).collect::<String>() != spans[span_index].text {
            return Err(review("Alignment changed numeric punctuation."));
        }
        let mut previous_end = group[0].start_time;
        for entry in group {
            let punctuation_only = lexical_key(&entry.text).is_empty();
            let finite = entry.start_time.is_finite()
                && entry.end_time.is_finite()
                && entry.start_time >= -TIME_EPSILON
                && entry.end_time <= duration + TIME_EPSILON
                && entry.end_time + TIME_EPSILON >= entry.start_time
                && entry.start_time + TIME_EPSILON >= previous_end;
            if entry.kind != Kind::Word
                || !finite
                || (!punctuation_only && entry.end_time - entry.start_time <= TIME_EPSILON)
            {
                return Err(review("Alignment returned invalid numeric word geometry."));
            }
            previous_end = entry.end_time;
        }
        normalized.push(Entry {
            text: spans[span_index].text.clone(),
            end_time: group[group.len() - 1].end_time,
            timeline: group.iter().flat_map(|e| e.timeline.clone()).collect(),
            ..group[0].clone()
        });
    }
    Ok(normalized)
}

fn is_finite_range(entry: &Entry, start: f64, end: f64) -> bool {
    entry.start_time.is_finite()
        && entry.end_time.is_finite()
        && entry.end_time - entry.start_time > TIME_EPSILON
        && entry.start_time >= start - TIME_EPSILON
        && entry.end_time <= end + TIME_EPSILON
}

fn phone_count(entry: &Entry) -> usize {
    usize::from(entry.kind == Kind::Phone) + entry.timeline.iter().map(phone_count).sum::<usize>()
}

fn study_entry(kind: Kind, source: &Entry, timeline: Vec<Entry>) -> Entry {
    Entry {
        kind,
        text: source.text.clone(),
        start_time: source.start_time,
        end_time: source.end_time,
        timeline,
        offsets: None,
    }
}

/// `sanitizeChild`: keep tokens and phones with valid, ordered times inside their parent.
fn sanitize_child(entry: &Entry, parent_start: f64, parent_end: f64) -> (Option<Entry>, usize) {
    if !matches!(entry.kind, Kind::Token | Kind::Phone)
        || !is_finite_range(entry, parent_start, parent_end)
    {
        return (None, phone_count(entry));
    }
    if entry.kind == Kind::Phone {
        return (Some(study_entry(Kind::Phone, entry, Vec::new())), 0);
    }
    let (children, omitted) = sanitize_children(&entry.timeline, entry.start_time, entry.end_time);
    (Some(study_entry(Kind::Token, entry, children)), omitted)
}

fn sanitize_children(entries: &[Entry], start: f64, end: f64) -> (Vec<Entry>, usize) {
    let (mut children, mut omitted, mut previous_end) = (Vec::new(), 0, start);
    for child in entries {
        let (sanitized, lost) = sanitize_child(child, start, end);
        omitted += lost;
        let Some(sanitized) = sanitized else { continue };
        if sanitized.start_time + TIME_EPSILON < previous_end {
            omitted += if sanitized.kind == Kind::Phone {
                1
            } else {
                phone_count(child)
            };
            continue;
        }
        previous_end = sanitized.end_time;
        children.push(sanitized);
    }
    (children, omitted)
}

fn validate_word_ranges(
    words: &[Entry],
    transcript: &str,
    range_start: f64,
    range_end: f64,
) -> Result<(), AsrError> {
    if !range_start.is_finite()
        || !range_end.is_finite()
        || range_start < 0.0
        || range_end <= range_start
    {
        return Err(review("Alignment source bounds are invalid."));
    }
    let expected = lexical_units(transcript);
    let actual: Vec<String> = words.iter().flat_map(|w| lexical_units(&w.text)).collect();
    if expected.is_empty() || words.is_empty() || expected != actual {
        return Err(review(
            "Aligned words do not cover the requested transcript.",
        ));
    }
    let mut previous_end = range_start;
    for word in words {
        if word.kind != Kind::Word
            || lexical_key(&word.text).is_empty()
            || !is_finite_range(word, range_start, range_end)
            || word.start_time + TIME_EPSILON < previous_end
        {
            return Err(review(
                "Aligned word timestamps are invalid or non-monotonic.",
            ));
        }
        previous_end = word.end_time;
    }
    Ok(())
}

/// Shortest time a repaired word gets.
const MIN_REPAIRED_WORD: f64 = 0.02;

/// Fix the word ranges DTW gets wrong without echogarden's whisper fallback, which
/// the Rust port does not have (ADR-004, ADR-021): clamp every word into the block,
/// make the words monotonic, and give a zero-length word time from a neighbour that
/// can spare it. Returns whether anything changed. Children outside a repaired word
/// are dropped later by `sanitize_children` and counted as omitted phone timings.
pub fn repair_word_ranges(words: &mut [Entry], start: f64, end: f64) -> bool {
    let before: Vec<(f64, f64)> = words.iter().map(|w| (w.start_time, w.end_time)).collect();
    let mut previous_end = start;
    for word in words.iter_mut() {
        word.start_time = word.start_time.clamp(start, end).max(previous_end);
        word.end_time = word.end_time.clamp(word.start_time, end);
        previous_end = word.end_time;
    }
    for index in 0..words.len() {
        if words[index].end_time - words[index].start_time > TIME_EPSILON {
            continue;
        }
        let spare = |word: &Entry| word.end_time - word.start_time >= 2.0 * MIN_REPAIRED_WORD;
        if index > 0 && spare(&words[index - 1]) {
            let boundary = words[index - 1].end_time - MIN_REPAIRED_WORD;
            words[index - 1].end_time = boundary;
            words[index].start_time = boundary;
            words[index].end_time = words[index].end_time.max(boundary + MIN_REPAIRED_WORD);
        } else if index + 1 < words.len() && spare(&words[index + 1]) {
            let boundary = words[index + 1].start_time + MIN_REPAIRED_WORD;
            words[index + 1].start_time = boundary;
            words[index].end_time = boundary;
            words[index].start_time = words[index].start_time.min(boundary - MIN_REPAIRED_WORD);
        }
    }
    words
        .iter()
        .map(|w| (w.start_time, w.end_time))
        .collect::<Vec<_>>()
        != before
}

/// `validateStudyWords`.
pub fn validate_study_words(
    words: &[Entry],
    transcript: &str,
    duration: f64,
) -> Result<(), AsrError> {
    validate_word_ranges(words, transcript, 0.0, duration)
}

/// `convertWords`: one study word per transcript span, with sanitized tokens and phones.
fn convert_words(
    raw: &[Entry],
    transcript: &str,
    duration: f64,
) -> Result<(Vec<Entry>, usize), AsrError> {
    let mut previous_end = 0.0;
    for word in raw {
        if word.kind != Kind::Word
            || lexical_key(&word.text).is_empty()
            || !is_finite_range(word, 0.0, duration)
            || word.start_time + TIME_EPSILON < previous_end
        {
            return Err(review("Alignment returned invalid lexical word geometry."));
        }
        previous_end = word.end_time;
    }
    let spans = text_spans(transcript);
    let (words, omitted) = words_by_span(raw, &spans, transcript)?;
    validate_study_words(&words, transcript, duration)?;
    Ok((words, omitted))
}

/// One study word per transcript span, from the raw entries that make up its key.
fn words_by_span(
    raw: &[Entry],
    spans: &[Span],
    transcript: &str,
) -> Result<(Vec<Entry>, usize), AsrError> {
    let (mut words, mut omitted) = (Vec::new(), 0);
    for (span_index, start, end, _) in group_words(raw, spans, false)? {
        let group = &raw[start..end];
        let (start_time, end_time) = (group[0].start_time, group[group.len() - 1].end_time);
        let children: Vec<Entry> = group.iter().flat_map(|w| w.timeline.clone()).collect();
        let (children, lost) = sanitize_children(&children, start_time, end_time);
        omitted += lost;
        words.push(Entry {
            kind: Kind::Word,
            text: display_text(spans, span_index, transcript),
            start_time,
            end_time,
            timeline: children,
            offsets: None,
        });
    }
    Ok((words, omitted))
}

/// `zeroDurationIndexes`: indexes of zero-length words when the rest is valid and there are few.
fn zero_duration_indexes(raw: &[Entry], duration: f64) -> Option<Vec<usize>> {
    let (mut invalid, mut previous_end) = (Vec::new(), 0.0);
    for (index, word) in raw.iter().enumerate() {
        if word.kind != Kind::Word
            || lexical_key(&word.text).is_empty()
            || !word.start_time.is_finite()
            || !word.end_time.is_finite()
            || word.start_time < -TIME_EPSILON
            || word.end_time > duration + TIME_EPSILON
            || word.end_time + TIME_EPSILON < word.start_time
            || word.start_time + TIME_EPSILON < previous_end
        {
            return None;
        }
        if word.end_time - word.start_time <= TIME_EPSILON {
            invalid.push(index);
        }
        previous_end = word.end_time;
    }
    (!invalid.is_empty() && invalid.len() <= MAX_ZERO_DURATION_REPAIRS).then_some(invalid)
}

fn offset_entry(mut entry: Entry, seconds: f64) -> Entry {
    entry.start_time += seconds;
    entry.end_time += seconds;
    entry.timeline = entry
        .timeline
        .into_iter()
        .map(|e| offset_entry(e, seconds))
        .collect();
    entry
}

type Group = (usize, usize, usize, bool);

/// `smallestAnchoredSplice`: the shortest run of re-aligned words around the target that fits between its neighbors.
fn smallest_anchored_splice(
    original: &[Entry],
    original_groups: &[Group],
    local: &[Entry],
    local_groups: &[Group],
    target_span: usize,
    first_span: usize,
    duration: f64,
) -> Option<Vec<Entry>> {
    let local_target = target_span - first_span;
    let mut ranges: Vec<(usize, usize)> = (0..=local_target)
        .flat_map(|start| (local_target..local_groups.len()).map(move |end| (start, end)))
        .collect();
    ranges.sort_by_key(|&(start, end)| (end - start, start));
    ranges.into_iter().find_map(|(start, end)| {
        let (original_start, original_end) = (
            original_groups[first_span + start],
            original_groups[first_span + end],
        );
        let replacement = &local[local_groups[start].1..local_groups[end].2];
        let left = if original_start.1 == 0 {
            0.0
        } else {
            original[original_start.1 - 1].end_time
        };
        let right = original
            .get(original_end.2)
            .map_or(duration, |e| e.start_time);
        let first = replacement.first()?;
        if first.start_time + TIME_EPSILON < left
            || replacement[replacement.len() - 1].end_time > right + TIME_EPSILON
        {
            return None;
        }
        let words = [
            &original[..original_start.1],
            replacement,
            &original[original_end.2..],
        ]
        .concat();
        Some(words)
    })
}

/// `repairZeroDurationWords` with the DTW engine: re-align a short window around each zero-length word.
fn repair_zero_duration_words(
    samples: &[f32],
    transcript: &str,
    duration: f64,
    raw: &[Entry],
    language: &str,
) -> Option<(Vec<Entry>, usize)> {
    let mut repaired = raw.to_vec();
    let spans = text_spans(transcript);
    for _ in 0..MAX_ZERO_DURATION_REPAIRS {
        let target = zero_duration_indexes(&repaired, duration)?[0];
        let groups = group_words(&repaired, &spans, false).ok()?;
        let target_group = groups.iter().find(|g| g.1 <= target && target < g.2)?.0;
        let mut accepted = None;
        for (context, anchors) in LOCAL_REPAIR_PLANS {
            let center = repaired[target].start_time;
            let (mut first, mut last) = (target, target);
            while first > 0 && center - repaired[first].start_time < context / 2.0 {
                first -= 1;
            }
            while last + 1 < repaired.len() && repaired[last].end_time - center < context / 2.0 {
                last += 1;
            }
            let (Some(mut first_group), Some(mut last_group)) = (
                groups.iter().position(|g| g.2 > first),
                groups.iter().rposition(|g| g.1 <= last),
            ) else {
                continue;
            };
            if last_group < first_group {
                continue;
            }
            if anchors > 0 {
                first_group = first_group.saturating_sub(anchors);
                last_group = (last_group + anchors).min(groups.len() - 1);
            }
            let (first_span, last_span) = (groups[first_group].0, groups[last_group].0);
            let local_text = transcript[spans[first_span].start
                ..spans
                    .get(last_span + 1)
                    .map_or(transcript.len(), |s| s.start)]
                .trim();
            let audio_start = (repaired[groups[first_group].1].start_time
                - LOCAL_REPAIR_PADDING_SECONDS)
                .max(0.0);
            let audio_end = (repaired[groups[last_group].2 - 1].end_time
                + LOCAL_REPAIR_PADDING_SECONDS)
                .min(duration);
            if audio_end - audio_start > MAX_LOCAL_REPAIR_SECONDS {
                continue;
            }
            let start_sample = (audio_start * SAMPLE_RATE as f64).floor() as usize;
            let end_sample = samples
                .len()
                .min((audio_end * SAMPLE_RATE as f64).ceil() as usize);
            if end_sample <= start_sample {
                continue;
            }
            let local_duration = (end_sample - start_sample) as f64 / SAMPLE_RATE as f64;
            let attempt = || -> Result<Option<Vec<Entry>>, AsrError> {
                let local = align(&samples[start_sample..end_sample], local_text, language)
                    .map_err(|e| review(&e))?;
                let local = normalize_numeric_punctuation(&local, local_text, local_duration)?;
                convert_words(&local, local_text, local_duration)?;
                let local_groups = group_words(&local, &text_spans(local_text), false)?;
                let offset = start_sample as f64 / SAMPLE_RATE as f64;
                let local: Vec<Entry> =
                    local.into_iter().map(|w| offset_entry(w, offset)).collect();
                Ok(smallest_anchored_splice(
                    &repaired,
                    &groups,
                    &local,
                    &local_groups,
                    target_group,
                    first_span,
                    duration,
                ))
            };
            accepted = attempt().ok().flatten();
            if accepted.is_some() {
                break;
            }
        }
        let words = accepted?;
        repaired = words;
        if let Ok((words, omitted)) = convert_words(&repaired, transcript, duration) {
            return Some((words, omitted));
        }
    }
    None
}

/// `alignStudyWindow`: `samples` is the window (16 kHz mono) starting at `offset_seconds`.
pub fn align_study_window(
    samples: &[f32],
    text: &str,
    language: &str,
    offset_seconds: f64,
    duration_seconds: f64,
) -> Result<StudyAlignment, AsrError> {
    if samples.is_empty() {
        return Err(AsrError {
            code: "asr_invalid_audio",
            message: "Alignment audio is empty.".into(),
            retry_after_ms: None,
            range: None,
        });
    }
    if !offset_seconds.is_finite()
        || offset_seconds < 0.0
        || !duration_seconds.is_finite()
        || duration_seconds <= 0.0
    {
        return Err(AsrError {
            code: "asr_invalid_audio",
            message: "Alignment window bounds are invalid.".into(),
            retry_after_ms: None,
            range: None,
        });
    }
    if lexical_units(text).is_empty() {
        return Err(review("Alignment transcript has no lexical words."));
    }
    let mut repaired = false;
    let converted = align(samples, text, language).ok().and_then(|raw| {
        let raw = normalize_numeric_punctuation(&raw, text, duration_seconds).ok()?;
        match convert_words(&raw, text, duration_seconds) {
            Ok(converted) => Some(converted),
            Err(_) => repair_zero_duration_words(samples, text, duration_seconds, &raw, language)
                .or_else(|| {
                    // Electron's next step was echogarden's whisper engine (ADR-004); Rust
                    // repairs the DTW ranges instead (ADR-021, approved by the user).
                    let mut fixed = raw.clone();
                    repaired = repair_word_ranges(&mut fixed, 0.0, duration_seconds);
                    convert_words(&fixed, text, duration_seconds)
                        .ok()
                        .filter(|_| repaired)
                }),
        }
    });
    let Some((words, omitted)) = converted else {
        return Err(review(
            "Local forced alignment could not produce reliable study timestamps.",
        ));
    };
    let words: Vec<Entry> = words
        .into_iter()
        .map(|w| offset_entry(w, offset_seconds))
        .collect();
    validate_word_ranges(
        &words,
        text,
        offset_seconds,
        offset_seconds + duration_seconds,
    )?;
    Ok(StudyAlignment {
        words,
        omitted_phone_timings: omitted,
        repaired,
    })
}

/// The Chinese counterpart of `align_study_window`: `tokens` are the forced aligner's
/// entries (one per Han character, one per Latin or digit run), timed from the window start,
/// which is `offset_seconds` into the media. Characters may have no duration of their own (the
/// aligner gives some zero-length ones), so only the grouped words are checked and repaired.
pub fn align_study_tokens(
    tokens: &[Entry],
    text: &str,
    offset_seconds: f64,
    duration_seconds: f64,
) -> Result<StudyAlignment, AsrError> {
    let (mut words, omitted) = words_by_span(tokens, &text_spans(text), text)?;
    let repaired = validate_word_ranges(&words, text, 0.0, duration_seconds).is_err()
        && repair_word_ranges(&mut words, 0.0, duration_seconds);
    let words: Vec<Entry> = words
        .into_iter()
        .map(|w| offset_entry(w, offset_seconds))
        .collect();
    validate_word_ranges(
        &words,
        text,
        offset_seconds,
        offset_seconds + duration_seconds,
    )?;
    Ok(StudyAlignment {
        words,
        omitted_phone_timings: omitted,
        repaired,
    })
}

/// `sentencePieces`: Unicode sentence breaks, with a lone abbreviation merged into the next sentence.
fn sentence_pieces(transcript: &str) -> Vec<(String, usize, usize)> {
    let mut merged: Vec<(String, usize, usize)> = Vec::new();
    for (start, piece) in transcript.split_sentence_bound_indices() {
        if let Some(previous) = merged.last_mut() {
            let trimmed = previous.0.trim_end();
            let units = lexical_units(trimmed);
            if trimmed.ends_with('.')
                && units.len() == 1
                && ABBREVIATIONS.contains(&units[0].as_str())
            {
                previous.0.push_str(piece);
                previous.2 = start + piece.len();
                continue;
            }
        }
        merged.push((piece.to_string(), start, start + piece.len()));
    }
    if merged.is_empty() {
        merged.push((transcript.to_string(), 0, transcript.len()));
    }
    merged
}

/// `buildStudyTimeline`: sentences holding their words.
pub fn build_study_timeline(
    words: &[Entry],
    transcript: &str,
    duration: f64,
) -> Result<Vec<Entry>, AsrError> {
    validate_study_words(words, transcript, duration)?;
    let spans = text_spans(transcript);
    // Chinese words were cut per window or block; cut again across their seams, since the
    // words and the transcript's spans must match one to one.
    let regrouped;
    let words = if HAN.is_match(transcript) {
        regrouped = words_by_span(words, &spans, transcript)?.0;
        &regrouped[..]
    } else {
        words
    };
    let normalized: Vec<Entry> = words
        .iter()
        .enumerate()
        .map(|(i, w)| Entry {
            text: display_text(&spans, i, transcript),
            ..w.clone()
        })
        .collect();
    let mut sentences: Vec<Entry> = Vec::new();
    let (mut word_index, mut prefix) = (0, String::new());
    for (text, start, end) in sentence_pieces(transcript) {
        let mut sentence_words = Vec::new();
        while word_index < spans.len() && spans[word_index].start < end {
            if spans[word_index].end > start {
                sentence_words.push(normalized[word_index].clone());
            }
            word_index += 1;
        }
        let (Some(first), Some(last)) = (sentence_words.first(), sentence_words.last()) else {
            match sentences.last_mut() {
                Some(previous) => previous.text.push_str(&text),
                None => prefix.push_str(&text),
            }
            continue;
        };
        let (start_time, end_time) = (first.start_time, last.end_time);
        sentences.push(Entry {
            kind: Kind::Sentence,
            text: std::mem::take(&mut prefix) + &text,
            start_time,
            end_time,
            timeline: sentence_words,
            offsets: None,
        });
    }
    if let Some(last) = sentences.last_mut() {
        last.text.push_str(&prefix);
    }
    if word_index != words.len()
        || sentences.is_empty()
        || sentences
            .iter()
            .map(|s| s.text.as_str())
            .collect::<String>()
            != transcript
    {
        return Err(review(
            "Sentence segmentation did not preserve the complete transcript.",
        ));
    }
    for (index, sentence) in sentences.iter().enumerate() {
        if !is_finite_range(sentence, 0.0, duration)
            || (index > 0 && sentence.start_time + TIME_EPSILON < sentences[index - 1].end_time)
            || sentence.timeline.iter().any(|w| {
                w.start_time < sentence.start_time - TIME_EPSILON
                    || w.end_time > sentence.end_time + TIME_EPSILON
            })
        {
            return Err(review(
                "Sentence and word timestamps are not ordered and contained.",
            ));
        }
    }
    Ok(sentences)
}

#[cfg(test)]
mod repair_tests {
    use super::*;

    fn word(text: &str, start: f64, end: f64) -> Entry {
        Entry {
            kind: Kind::Word,
            text: text.into(),
            start_time: start,
            end_time: end,
            timeline: Vec::new(),
            offsets: None,
        }
    }

    fn times(words: &[Entry]) -> Vec<(f64, f64)> {
        words
            .iter()
            .map(|w| {
                (
                    (w.start_time * 1000.0).round() / 1000.0,
                    (w.end_time * 1000.0).round() / 1000.0,
                )
            })
            .collect()
    }

    #[test]
    fn repairs_zero_length_words_and_ends_past_the_block() {
        let mut words = vec![
            word("at", 1.0, 1.3),
            word("a", 1.3, 1.3),
            word("time", 1.3, 2.4),
        ];
        assert!(repair_word_ranges(&mut words, 1.0, 2.0));
        assert_eq!(times(&words), vec![(1.0, 1.28), (1.28, 1.3), (1.3, 2.0)]);
        assert!(validate_word_ranges(&words, "at a time", 1.0, 2.0).is_ok());
    }

    #[test]
    fn borrows_from_the_next_word_when_the_first_is_empty() {
        let mut words = vec![word("a", 0.5, 0.5), word("cat", 0.5, 0.9)];
        assert!(repair_word_ranges(&mut words, 0.5, 1.0));
        assert_eq!(times(&words), vec![(0.5, 0.52), (0.52, 0.9)]);
        assert!(validate_word_ranges(&words, "a cat", 0.5, 1.0).is_ok());
    }

    #[test]
    fn leaves_valid_words_alone() {
        let mut words = vec![word("good", 0.0, 0.4), word("morning", 0.4, 0.9)];
        assert!(!repair_word_ranges(&mut words, 0.0, 1.0));
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod chinese_tests {
    use super::*;

    const TEXT: &str = "学习一门GPT新语言需要3.5年时间。我每天早上七点起床！";

    /// What the local aligner answered for this text: one segment per Han character, one per
    /// Latin or digit run ("3.5" lost its dot and became "3", "5"), punctuation left out. "新"
    /// has no length of its own, as the aligner sometimes answers.
    fn tokens() -> Vec<Entry> {
        let times = |texts: &str, from: f64| -> Vec<Entry> {
            texts
                .split('|')
                .enumerate()
                .map(|(i, text)| Entry {
                    kind: Kind::Word,
                    text: text.into(),
                    start_time: from + i as f64 * 0.2,
                    end_time: from + (i + 1) as f64 * 0.2,
                    timeline: Vec::new(),
                    offsets: None,
                })
                .collect()
        };
        let mut all = times("学|习|一|门|GPT|新|语|言|需|要|3|5|年|时|间", 0.0);
        all[5].end_time = all[5].start_time;
        all.extend(times("我|每|天|早|上|七|点|起|床", 4.0));
        all
    }

    fn texts(words: &[Entry]) -> Vec<&str> {
        words.iter().map(|w| w.text.as_str()).collect()
    }

    #[test]
    fn a_lexical_unit_is_one_han_character() {
        assert_eq!(
            lexical_units("学习GPT，3.5年"),
            ["学", "习", "gpt", "35", "年"]
        );
        assert_eq!(lexical_units("hello world"), ["hello", "world"]);
    }

    #[test]
    fn groups_characters_into_jieba_words_and_validates() {
        let aligned = align_study_tokens(&tokens(), TEXT, 10.0, 6.0).unwrap();
        let words = &aligned.words;
        assert!(texts(words).contains(&"学习"));
        assert!(texts(words).contains(&"GPT"));
        assert!(words.iter().any(|w| w.text.starts_with("3.5")));
        let study = words.iter().find(|w| w.text == "学习").unwrap();
        assert_eq!((study.start_time, study.end_time), (10.0, 10.4));
        // A word starts at its first character and ends at its last.
        let end = words.iter().find(|w| w.text.starts_with("时间")).unwrap();
        assert_eq!(end.end_time, 10.0 + 0.2 * 15.0);
        assert!(validate_word_ranges(words, TEXT, 10.0, 16.0).is_ok());
        assert_eq!(join_word_text(words), TEXT);
    }

    #[test]
    fn builds_sentences_on_chinese_full_stops() {
        let aligned = align_study_tokens(&tokens(), TEXT, 0.0, 6.0).unwrap();
        let sentences = build_study_timeline(&aligned.words, TEXT, 6.0).unwrap();
        let sentence_texts: Vec<&str> = sentences.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            sentence_texts,
            ["学习一门GPT新语言需要3.5年时间。", "我每天早上七点起床！"]
        );
    }

    #[test]
    fn words_cut_on_other_boundaries_are_regrouped_into_the_transcript_words() {
        // Per-character words, as a window seam can leave them.
        let text = "学习一门新语言需要年时间。我每天早上七点起床！";
        let mut characters: Vec<Entry> = tokens()
            .into_iter()
            .filter(|t| !matches!(t.text.as_str(), "GPT" | "3" | "5"))
            .collect();
        let mut previous_end = 0.0;
        for t in &mut characters {
            t.end_time = t.end_time.max(t.start_time + 0.1);
            t.start_time = t.start_time.max(previous_end);
            t.end_time = t.end_time.max(t.start_time + 0.1);
            previous_end = t.end_time;
        }
        let sentences = build_study_timeline(&characters, text, 6.0).unwrap();
        assert_eq!(sentences.len(), 2);
        assert!(sentences[0].timeline.iter().any(|w| w.text == "学习"));
    }

    #[test]
    fn a_missing_token_is_a_review_error() {
        let mut tokens = tokens();
        tokens.remove(4);
        let error = align_study_tokens(&tokens, TEXT, 0.0, 6.0).unwrap_err();
        assert_eq!(error.code, "asr_review_required");
    }
}
