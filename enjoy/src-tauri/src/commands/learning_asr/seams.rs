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

struct Item {
    index: usize,
    key: String,
    center: f64,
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
    let can_match = |i: usize, j: usize| {
        a[i].key == b[j].key && (a[i].center - b[j].center).abs() <= TIME_TOLERANCE
    };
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
    let interior = |items: &[Item], from: usize, to: usize| {
        let keys: Vec<&str> = items[from..=to].iter().map(|x| x.key.as_str()).collect();
        keys.join(" ")
    };
    if interior(&a, first.0, last.0) != interior(&b, first.1, last.1) {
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
            .all(|x| right[x.index].start_time + 1e-6 >= left_final_end);
    // A clipped edge word may differ; an extra or missing word near the actual cut may not.
    let edge_margin = 0.45f64.min((end - start) / 5.0);
    let unmatched_interior = |items: &[Item], matched: &[bool], ignore: &dyn Fn(usize) -> bool| {
        items.iter().enumerate().any(|(index, x)| {
            !matched[index]
                && !ignore(index)
                && x.center > start + edge_margin
                && x.center < end - edge_margin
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
