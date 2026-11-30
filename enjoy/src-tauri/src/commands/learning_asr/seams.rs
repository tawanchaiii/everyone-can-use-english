//! `src/main/learning-asr/seams.ts`: `mergeAlignedWindows` and its comparison keys
//! (`seamComparisonKey`, `englishIntegerToken`). Replayed against the recording in
//! `rust/app-cases/learning-asr-windows` (`cases_tests.rs`).

use crate::alignment::Entry;
use crate::alignment::study::lexical_key;
use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

const TIME_TOLERANCE: f64 = 0.65;
/// How close to a window's cut a word must start (or end) to count as clipped by it.
const CUT_TOLERANCE: f64 = 0.05;
/// How close two differently spelled words must start to count as one word (ADR-029).
const SAME_START: f64 = 0.1;
// A splice alone must not create a gap that the strict source-coverage gate
// will necessarily classify as meaningful: 0.6s plus 0.15s per word edge.
const COVERAGE_SAFE_SPLICE_GAP: f64 = 0.9;
const MAX_OVERLAP_WORDS: usize = 300;
const SMALL_INTEGERS: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 8] = [
    "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];
/// What JavaScript prints for `Object`, which `ENGLISH_TENS["constructor"]` reads through the
/// prototype: `englishIntegerToken("twenty-constructor")` is "20function Object() { [native code] }".
const JS_OBJECT: &str = "function Object() { [native code] }";

static WRAPPED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^[('"“‘\[{]*([a-z0-9]+(?:-[a-z]+)?)[,.;:!?)'"”’}\]]*$"#)
        .unwrap_or_else(|e| panic!("{e}"))
});
static SMALL_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:0|[1-9][0-9]?)$").unwrap_or_else(|e| panic!("{e}")));
static COMPOUND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([a-z]+)-([a-z]+)$").unwrap_or_else(|e| panic!("{e}")));

/// JavaScript's `trim` set: White_Space without U+0085, plus U+FEFF.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// `englishIntegerToken`: 0-99 written as digits or English words, as the text JavaScript
/// prints for the number (`Some("21")` for "twenty-one").
pub fn english_integer_token(text: &str) -> Option<String> {
    let folded = ComposingNormalizerBorrowed::new_nfkc()
        .normalize(text)
        .to_lowercase();
    let core = WRAPPED.captures(js_trim(&folded))?.get(1)?.as_str();
    if SMALL_NUMBER.is_match(core) {
        return Some(core.to_string());
    }
    let small = |word: &str| SMALL_INTEGERS.iter().position(|w| *w == word);
    let tens = |word: &str| TENS.iter().position(|w| *w == word).map(|i| (i + 2) * 10);
    if let Some(number) = small(core).or_else(|| tens(core)) {
        return Some(number.to_string());
    }
    let parts = COMPOUND.captures(core)?;
    let read = |number: Option<usize>, word: &str| {
        number
            .map(|n| n.to_string())
            .or_else(|| (word == "constructor").then(|| JS_OBJECT.to_string()))
    };
    let tens = read(tens(&parts[1]), &parts[1])?;
    let unit = read(small(&parts[2]), &parts[2])?;
    // `unit < 1 || unit > 9` is false for Object, and `+` concatenates once either side is Object.
    match (tens.parse::<usize>(), unit.parse::<usize>()) {
        (Ok(t), Ok(u)) => (1..=9).contains(&u).then(|| (t + u).to_string()),
        (Err(_), Ok(u)) if !(1..=9).contains(&u) => None,
        _ => Some(tens + &unit),
    }
}

/// `seamComparisonKey`: the lexical key, or the integer for English number words and digits.
pub fn seam_comparison_key(text: &str, language: Option<&str>) -> String {
    let key = lexical_key(text);
    let english = language.is_some_and(|l| {
        let b = l.as_bytes();
        b.len() >= 2 && b[..2].eq_ignore_ascii_case(b"en") && (b.len() == 2 || b[2] == b'-')
    });
    match english.then(|| english_integer_token(text)).flatten() {
        Some(number) => format!("\u{0}integer:{number}"),
        None => key,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    Matched,
    Silence,
    Disagreement,
    MissingAnchor,
}

/// `SeamBounds`; `silenceVerified` counts only when it is `true`.
pub struct SeamBounds<'a> {
    pub overlap_start_time: f64,
    pub overlap_end_time: f64,
    pub boundary_time: f64,
    pub silence_verified: bool,
    pub language: Option<&'a str>,
}

/// A merge decision; when consistent the words are `left[..take_left]` then `right[skip_right..]`.
#[derive(Debug, PartialEq)]
pub struct SeamPlan {
    pub consistent: bool,
    pub anchors: usize,
    pub reason: Reason,
    pub take_left: usize,
    pub skip_right: usize,
}

pub struct SeamMerge {
    pub consistent: bool,
    pub words: Vec<Entry>,
    pub reason: Reason,
}

#[derive(Clone)]
struct Item {
    /// The word, or the last word of a joined split.
    index: usize,
    key: String,
    start: f64,
    center: f64,
}

/// Joins two or three adjacent words whose keys spell a word the other window heard as one
/// at the same time ("anti gravity" against "antigravity"), so a split is not a disagreement.
/// An intended difference from Electron (ADR-027).
fn join_splits(items: &[Item], words: &[Entry], other: &[Item]) -> Vec<Item> {
    let mut joined = Vec::with_capacity(items.len());
    let mut i = 0;
    while i < items.len() {
        let split = (2..=3).find_map(|n| {
            let run = items.get(i..i + n)?;
            if run
                .windows(2)
                .any(|pair| pair[1].index != pair[0].index + 1)
            {
                return None;
            }
            let key: String = run.iter().map(|item| item.key.as_str()).collect();
            let center = (run[0].start + words[run[n - 1].index].end_time) / 2.0;
            let near = |key: &str, at: f64| {
                other
                    .iter()
                    .any(|o| o.key == key && (o.center - at).abs() <= TIME_TOLERANCE)
            };
            // The other window must have heard one word here, not the same split.
            let heard = near(&key, center) && !near(&run[0].key, run[0].center);
            heard.then(|| Item {
                index: run[n - 1].index,
                key,
                start: run[0].start,
                center,
            })
        });
        match split {
            Some(item) => {
                i += item.index - items[i].index + 1;
                joined.push(item);
            }
            None => {
                joined.push(items[i].clone());
                i += 1;
            }
        }
    }
    joined
}

/// Two keys one edit apart (an insertion, a deletion or a substitution).
fn one_edit_apart(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if long.len() - short.len() > 1 {
        return false;
    }
    let prefix = short.iter().zip(&long).take_while(|(x, y)| x == y).count();
    if prefix == long.len() {
        return false;
    }
    let skip = usize::from(short.len() == long.len());
    short[prefix + skip.min(short.len() - prefix)..] == long[prefix + 1..]
}

/// The same word at the same time: the same key within 0.65 s, or (ADR-029, an intended
/// difference from Electron) a key one edit apart that starts within 0.1 s, as one window
/// hearing "and" where the other heard "an". Numbers and words under three letters must
/// match exactly.
fn same_word(a: &Item, b: &Item) -> bool {
    if a.key == b.key {
        return (a.center - b.center).abs() <= TIME_TOLERANCE;
    }
    let spelled = |key: &str| !key.starts_with('\u{0}') && key.chars().count() >= 2;
    (a.start - b.start).abs() <= SAME_START
        && a.key.chars().count().max(b.key.chars().count()) >= 3
        && spelled(&a.key)
        && spelled(&b.key)
        && one_edit_apart(&a.key, &b.key)
}

fn center(word: &Entry) -> f64 {
    (word.start_time + word.end_time) / 2.0
}

/// `mergeAlignedWindows`: match only the shared audio interval. Text repetition elsewhere is never deduplicated.
pub fn merge_aligned_windows(
    left: &[Entry],
    right: &[Entry],
    bounds: &SeamBounds<'_>,
) -> SeamMerge {
    let plan = plan_seam(left, right, bounds);
    let words = if plan.consistent {
        left[..plan.take_left]
            .iter()
            .chain(&right[plan.skip_right..])
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    SeamMerge {
        consistent: plan.consistent,
        words,
        reason: plan.reason,
    }
}

pub(super) fn plan_seam(left: &[Entry], right: &[Entry], bounds: &SeamBounds<'_>) -> SeamPlan {
    let (start, end, boundary) = (
        bounds.overlap_start_time,
        bounds.overlap_end_time,
        bounds.boundary_time,
    );
    let failure = |reason, anchors| SeamPlan {
        consistent: false,
        anchors,
        reason,
        take_left: 0,
        skip_right: 0,
    };
    let finite = start.is_finite() && end.is_finite() && boundary.is_finite();
    if !finite || end <= start || boundary < start || boundary > end {
        return failure(Reason::MissingAnchor, 0);
    }
    let in_overlap = |words: &[Entry]| -> Vec<Item> {
        let inside = |c: f64| c >= start - 0.03 && c <= end + 0.03;
        words
            .iter()
            .enumerate()
            .filter(|(_, word)| inside(center(word)))
            .map(|(index, word)| Item {
                index,
                key: seam_comparison_key(&word.text, bounds.language),
                start: word.start_time,
                center: center(word),
            })
            .filter(|item| !item.key.is_empty())
            .collect()
    };
    let (a, b) = (in_overlap(left), in_overlap(right));
    if a.is_empty() && b.is_empty() {
        // Missing ASR words are not evidence of silence. The caller must inspect source PCM.
        if bounds.silence_verified
            && left.iter().all(|w| w.end_time <= boundary)
            && right.iter().all(|w| w.start_time >= boundary)
        {
            return SeamPlan {
                consistent: true,
                anchors: 0,
                reason: Reason::Silence,
                take_left: left.len(),
                skip_right: 0,
            };
        }
        return failure(Reason::MissingAnchor, 0);
    }
    if a.is_empty() || b.is_empty() || a.len() > MAX_OVERLAP_WORDS || b.len() > MAX_OVERLAP_WORDS {
        return failure(Reason::MissingAnchor, 0);
    }
    let a = join_splits(&a, left, &b);
    let b = join_splits(&b, right, &a);
    let can_match = |i: usize, j: usize| same_word(&a[i], &b[j]);
    // Longest common subsequence, scores[i][j] for a[i..] and b[j..].
    let width = b.len() + 1;
    let mut scores = vec![0u16; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            scores[i * width + j] = if can_match(i, j) {
                scores[(i + 1) * width + j + 1] + 1
            } else {
                scores[(i + 1) * width + j].max(scores[i * width + j + 1])
            };
        }
    }
    let score = |i: usize, j: usize| scores[i * width + j];
    let mut matches: Vec<(usize, usize)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if can_match(i, j) && score(i, j) == score(i + 1, j + 1) + 1 {
            matches.push((i, j));
            i += 1;
            j += 1;
        } else if score(i + 1, j) > score(i, j + 1) {
            i += 1;
        } else {
            j += 1;
        }
    }
    let anchors = matches.len();
    let (Some(&first), Some(&last)) = (matches.first(), matches.last()) else {
        return failure(Reason::MissingAnchor, anchors);
    };
    if anchors < 2 {
        return failure(Reason::MissingAnchor, anchors);
    }
    let (inner_a, inner_b) = (&a[first.0..=last.0], &b[first.1..=last.1]);
    let same_key = |x: &Item, y: &Item| x.key == y.key || same_word(x, y);
    if inner_a.len() != inner_b.len() || inner_a.iter().zip(inner_b).any(|(x, y)| !same_key(x, y)) {
        return failure(Reason::Disagreement, anchors);
    }
    let mut a_matched = vec![false; a.len()];
    let mut b_matched = vec![false; b.len()];
    for &(i, j) in &matches {
        a_matched[i] = true;
        b_matched[j] = true;
    }
    let left_final_end = left[left.len() - 1].end_time;
    let right_suffix = &b[last.1 + 1..];
    let keeps_right_continuation = !right_suffix.is_empty()
        && a[last.0].index == left.len() - 1
        && right_suffix
            .iter()
            .all(|x| x.start + 1e-6 >= left_final_end);
    // A clipped edge word may differ; an extra or missing word near the actual cut may not.
    let edge_margin = 0.45f64.min((end - start) / 5.0);
    // A word the cut itself clipped may span more of the other window's words than the
    // margin ("Reconsumption" against "memory consumption."), so it moves its edge to its
    // own far end, at most a third of the overlap in. An intended difference from Electron
    // (ADR-028).
    let reach = (end - start) / 3.0;
    let at_cut = |time: f64, cut: f64| (time - cut).abs() <= CUT_TOLERANCE;
    let start_edge = match b.first() {
        Some(x) if !b_matched[0] && at_cut(x.start, start) => {
            (start + edge_margin).max(right[x.index].end_time.min(start + reach))
        }
        _ => start + edge_margin,
    };
    let end_edge = match a.last() {
        Some(x) if !a_matched[a.len() - 1] && at_cut(left[x.index].end_time, end) => {
            (end - edge_margin).min(x.start.max(end - reach))
        }
        _ => end - edge_margin,
    };
    let unmatched_interior = |items: &[Item], matched: &[bool], ignore: &dyn Fn(usize) -> bool| {
        items.iter().enumerate().any(|(index, x)| {
            !matched[index] && !ignore(index) && x.center > start_edge && x.center < end_edge
        })
    };
    if unmatched_interior(&a, &a_matched, &|_| false)
        || unmatched_interior(&b, &b_matched, &|index| {
            keeps_right_continuation && index > last.1
        })
    {
        return failure(Reason::Disagreement, anchors);
    }
    let mut nearest = matches;
    nearest.sort_by(|x, y| {
        (a[x.0].center - boundary)
            .abs()
            .total_cmp(&(a[y.0].center - boundary).abs())
    });
    let mut first_compatible = None;
    for (i, j) in nearest {
        let (left_index, right_index) = (a[i].index, b[j].index);
        // ASR words may agree while their independent alignments overlap. Choose an actual compatible splice.
        let words = || left[..=left_index].iter().chain(&right[right_index + 1..]);
        if words()
            .zip(words().skip(1))
            .any(|(previous, word)| word.start_time + 1e-6 < previous.end_time)
        {
            continue;
        }
        let splice_gap = right.get(right_index + 1).map_or(f64::INFINITY, |next| {
            (next.start_time - left[left_index].end_time).max(0.0)
        });
        let plan = SeamPlan {
            consistent: true,
            anchors,
            reason: Reason::Matched,
            take_left: left_index + 1,
            skip_right: right_index + 1,
        };
        if splice_gap + 1e-6 < COVERAGE_SAFE_SPLICE_GAP {
            return plan;
        }
        first_compatible.get_or_insert(plan);
    }
    first_compatible.unwrap_or_else(|| failure(Reason::Disagreement, anchors))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alignment::Kind;

    fn words(spec: &str) -> Vec<Entry> {
        spec.split_whitespace()
            .map(|item| {
                let (text, times) = item.split_once('@').unwrap_or_default();
                let (start, end) = times.split_once('-').unwrap_or_default();
                Entry {
                    kind: Kind::Word,
                    text: text.into(),
                    start_time: start.parse().unwrap_or(f64::NAN),
                    end_time: end.parse().unwrap_or(f64::NAN),
                    timeline: Vec::new(),
                    offsets: None,
                }
            })
            .collect()
    }

    fn items(words: &[Entry]) -> Vec<Item> {
        let item = |(index, w): (usize, &Entry)| Item {
            index,
            key: lexical_key(&w.text),
            start: w.start_time,
            center: center(w),
        };
        words.iter().enumerate().map(item).collect()
    }

    #[test]
    fn a_word_one_window_heard_as_two_still_anchors_the_seam() {
        // The 176.17-180.17 s seam of the 270 s library video on the local nemotron server.
        let left = words(
            "highly@175.48-175.68 recommend@175.69-176.16 using@176.16-176.32 it@176.32-176.35 \
             in@176.35-176.48 their@176.49-176.63 antigravity@176.72-177.54 IDE@177.59-178.15 \
             because@178.25-178.47 its@178.47-178.59 orchestrator@178.59-179.31 can@179.36-179.53 \
             use@179.53-179.69 neon@179.70-180.08",
        );
        let right = words(
            "Using@176.17-176.32 it@176.32-176.35 in@176.35-176.47 their@176.48-176.64 \
             anti@176.67-177.11 gravity@177.11-177.55 IDE@177.59-178.14 because@178.25-178.47 \
             its@178.47-178.59 orchestrator@178.59-179.30 can@179.36-179.53 use@179.53-179.69 \
             neon@179.70-180.06 to@180.11-180.23 direct@180.23-180.59",
        );
        let bounds = SeamBounds {
            overlap_start_time: 176.17,
            overlap_end_time: 180.17,
            boundary_time: 178.17,
            silence_verified: false,
            language: Some("en"),
        };
        let merged = merge_aligned_windows(&left, &right, &bounds);
        assert_eq!(merged.reason, Reason::Matched);
        let texts: Vec<&str> = merged.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            texts.iter().filter(|t| **t == "IDE").count(),
            1,
            "{texts:?}"
        );
        assert_eq!(texts.last(), Some(&"direct"));

        // Both windows hearing the same split join nothing, so Electron's merges stay as recorded.
        let split = words("twenty@1.0-1.3 one@1.35-1.6 seven@1.7-2.0");
        let other = words("twentyone@0.9-1.1 twenty@1.0-1.3 one@1.35-1.6 seven@1.7-2.0");
        assert_eq!(join_splits(&items(&split), &split, &items(&other)).len(), 3);
    }

    #[test]
    fn a_word_the_cut_clipped_may_cover_more_than_the_edge_margin() {
        // The 43-47 s seam of "Tauri in 100 Seconds" on the local nemotron server: the right
        // window starts inside "memory consumption" and hears one word.
        let left = words(
            "and@41.92-42.14 more@42.14-42.34 efficient@42.34-42.80 memory@42.98-43.18 \
             consumption.@43.18-43.76 It@43.76-43.94 also@43.94-44.26 takes@44.26-44.48 \
             security@44.48-44.90 very@44.90-45.16 seriously@45.16-45.78 and@45.78-46.02 \
             provides@46.02-46.36 an@46.36-46.48 isolation.@46.48-46.98",
        );
        let right = |first: &str| {
            words(&format!(
                "{first} it@43.72-43.92 also@43.92-44.14 takes@44.14-44.48 \
                 security@44.48-44.88 very@44.88-45.16 seriously@45.16-45.78 and@45.78-45.98 \
                 provides@45.98-46.34 an@46.34-46.50 isolation@46.50-47.00 pattern@47.00-47.42"
            ))
        };
        let bounds = SeamBounds {
            overlap_start_time: 43.0,
            overlap_end_time: 47.0,
            boundary_time: 45.0,
            silence_verified: false,
            language: Some("en"),
        };
        let merged = merge_aligned_windows(&left, &right("Reconsumption@43.00-43.72"), &bounds);
        assert_eq!(merged.reason, Reason::Matched);
        let texts: Vec<&str> = merged.words.iter().map(|w| w.text.as_str()).collect();
        assert!(texts.starts_with(&["and", "more", "efficient", "memory", "consumption."]));
        assert_eq!(
            texts.iter().filter(|t| **t == "very").count(),
            1,
            "{texts:?}"
        );
        assert_eq!(texts.last(), Some(&"pattern"));

        // A different word that starts after the cut is a real disagreement, as before.
        // (`late` keeps its clipped word unmatched: "reconsumption" is no edit of "it".)
        let late = merge_aligned_windows(&left, &right("Reconsumption@43.20-43.72"), &bounds);
        assert_eq!(late.reason, Reason::Disagreement);
    }

    #[test]
    fn a_word_spelled_one_edit_apart_at_the_same_time_still_anchors_the_seam() {
        // The 133-137 s seam of "Tauri in 100 Seconds": "and access" against "an access".
        let left = words(
            "with@132.98-133.15 a@133.15-133.22 single@133.23-133.52 line@133.53-133.73 \
             of@133.78-133.80 code@133.83-134.10 from@134.10-134.33 the@134.33-134.40 \
             Tower@134.43-134.73 API@134.78-135.31 and@135.43-135.62 access@135.62-136.15 \
             to@136.17-136.30 any@136.30-136.51 API.@136.55-137.00",
        );
        let right = |an: &str| {
            words(&format!(
                "With@133.00-133.15 a@133.15-133.22 single@133.24-133.52 line@133.53-133.72 \
                 of@133.77-133.81 code@133.83-134.10 from@134.10-134.30 the@134.30-134.39 \
                 Tower@134.44-134.73 API,@134.78-135.33 {an} access@135.61-136.15 \
                 to@136.17-136.31 any@136.31-136.52 API@136.56-136.93 method@136.94-137.32"
            ))
        };
        let bounds = SeamBounds {
            overlap_start_time: 133.0,
            overlap_end_time: 137.0,
            boundary_time: 135.0,
            silence_verified: false,
            language: Some("en"),
        };
        let merged = merge_aligned_windows(&left, &right("an@135.45-135.52"), &bounds);
        assert_eq!(merged.reason, Reason::Matched);
        let texts: Vec<&str> = merged.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            texts.iter().filter(|t| t.starts_with("access")).count(),
            1,
            "{texts:?}"
        );
        assert_eq!(texts.last(), Some(&"method"));

        // The same spelling difference 0.3 s apart, or two edits apart, still disagrees.
        let later = merge_aligned_windows(&left, &right("an@135.73-135.80"), &bounds);
        assert_eq!(later.reason, Reason::Disagreement);
        let other = merge_aligned_windows(&left, &right("in@135.45-135.52"), &bounds);
        assert_eq!(other.reason, Reason::Disagreement);
        assert!(one_edit_apart("tauri", "taui") && one_edit_apart("rye", "rae"));
        assert!(!one_edit_apart("rye", "rai") && !one_edit_apart("and", "in"));
        assert!(!one_edit_apart("api", "api"));
    }
}
