//! The pure scorer of `src/main/pronunciation/local-assessment.ts` (`tokenize`, `alignTokens`,
//! `scoreLocalAssessment`). This file also builds as the `pronunciation-rs` crate in
//! `rust/pronunciation-rs`, which `rust-anything diff` replays against the Node functions, so it
//! depends on std, serde, serde_json, regex and icu_normalizer only.

use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::LazyLock;

/// A gap longer than this between two timed words (not at punctuation) is a hesitation.
const LONG_PAUSE_SECONDS: f64 = 1.0;
const PAUSE_PENALTY: f64 = 10.0;
/// Azure stores offset and duration in 100-ns ticks; the renderer expects the same.
const TICKS_PER_SECOND: f64 = 1e7;

// JS `\s` spelled out: Rust's White_Space also holds U+0085 and lacks U+FEFF.
const JS_SPACE: &str = r"\t\n\u{B}\f\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| pattern(&format!("[{JS_SPACE}\\-–—]+")));
static EDGES: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$"));
static NON_WORD: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^\p{L}\p{N}]"));
static PAUSE_MARK: LazyLock<Regex> = LazyLock::new(|| pattern(r#"[.,;:!?]["')\]]*$"#));

#[expect(clippy::expect_used, reason = "the patterns are literals")]
fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("valid pattern")
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Token {
    pub word: String,
    pub key: String,
    pub pause_allowed: bool,
}

pub fn tokenize(text: &str) -> Vec<Token> {
    let text = ComposingNormalizerBorrowed::new_nfkc().normalize(text);
    SEPARATORS
        .split(&text)
        .map(|raw| Token {
            word: EDGES.replace_all(raw, "").into_owned(),
            key: NON_WORD.replace_all(&raw.to_lowercase(), "").into_owned(),
            pause_allowed: PAUSE_MARK.is_match(raw),
        })
        .filter(|token| !token.key.is_empty())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Match { reference: usize, hypothesis: usize },
    Sub { reference: usize, hypothesis: usize },
    Del { reference: usize },
    Ins { hypothesis: usize },
}

/// Word-level Levenshtein alignment; substitutions are preferred over delete+insert.
pub fn align_tokens<R: AsRef<str>, H: AsRef<str>>(reference: &[R], hypothesis: &[H]) -> Vec<Op> {
    let (rows, cols) = (reference.len() + 1, hypothesis.len() + 1);
    let mut cost = vec![vec![0usize; cols]; rows];
    for (i, row) in cost.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            if i == 0 || j == 0 {
                *cell = i.max(j);
            }
        }
    }
    let same = |i: usize, j: usize| reference[i].as_ref() == hypothesis[j].as_ref();
    for i in 1..rows {
        for j in 1..cols {
            cost[i][j] = (cost[i - 1][j - 1] + usize::from(!same(i - 1, j - 1)))
                .min(cost[i - 1][j] + 1)
                .min(cost[i][j - 1] + 1);
        }
    }
    let (mut i, mut j) = (reference.len(), hypothesis.len());
    let mut ops = Vec::new();
    while i > 0 || j > 0 {
        let equal = i > 0 && j > 0 && same(i - 1, j - 1);
        if i > 0 && j > 0 && cost[i][j] == cost[i - 1][j - 1] + usize::from(!equal) {
            i -= 1;
            j -= 1;
            let (reference, hypothesis) = (i, j);
            ops.push(if equal {
                Op::Match {
                    reference,
                    hypothesis,
                }
            } else {
                Op::Sub {
                    reference,
                    hypothesis,
                }
            });
        } else if i > 0 && cost[i][j] == cost[i - 1][j] + 1 {
            i -= 1;
            ops.push(Op::Del { reference: i });
        } else {
            j -= 1;
            ops.push(Op::Ins { hypothesis: j });
        }
    }
    ops.reverse();
    ops
}

/// A word of the forced alignment of the recognized text.
#[derive(Clone, Debug, PartialEq)]
pub struct TimedWord {
    pub text: String,
    pub start_time: f64,
    pub end_time: f64,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scores {
    pub pronunciation_score: i64,
    pub accuracy_score: i64,
    pub completeness_score: i64,
    pub fluency_score: i64,
    pub prosody_score: Option<i64>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WordAssessment {
    pub accuracy_score: i64,
    pub error_type: &'static str,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WordResult {
    pub word: String,
    pub offset: i64,
    pub duration: i64,
    pub pronunciation_assessment: WordAssessment,
    pub phonemes: Vec<()>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Assessment {
    pub scores: Scores,
    pub words: Vec<WordResult>,
}

/// JS `Math.round`: halves go up.
fn round(value: f64) -> i64 {
    (value + 0.5).floor() as i64
}

fn clamp_score(value: f64) -> i64 {
    round(value.clamp(0.0, 100.0))
}

/// `scoreLocalAssessment`. `timeline` is the forced alignment of the recognized text; when it
/// is empty every offset and duration is 0 and no pause penalty applies.
pub fn score_local_assessment(
    reference: &str,
    recognized: &str,
    timeline: &[TimedWord],
) -> Result<Assessment, String> {
    let ref_tokens = tokenize(reference);
    let hyp_tokens = tokenize(recognized);
    if ref_tokens.is_empty() {
        return Err("Error: Reference text has no words.".into());
    }

    // Map recognized tokens to timeline words by their own alignment, since tokenizers can differ.
    let time_keys: Vec<String> = timeline
        .iter()
        .map(|entry| {
            tokenize(&entry.text)
                .iter()
                .map(|t| t.key.as_str())
                .collect()
        })
        .collect();
    let hyp_keys: Vec<&str> = hyp_tokens.iter().map(|t| t.key.as_str()).collect();
    let mut hyp_times: HashMap<usize, &TimedWord> = HashMap::new();
    for op in align_tokens(&hyp_keys, &time_keys) {
        if let Op::Match {
            reference,
            hypothesis,
        } = op
        {
            hyp_times.insert(reference, &timeline[hypothesis]);
        }
    }

    let ref_keys: Vec<&str> = ref_tokens.iter().map(|t| t.key.as_str()).collect();
    let (mut last_end, mut matched, mut omissions, mut insertions, mut long_pauses) =
        (0.0f64, 0usize, 0usize, 0usize, 0usize);
    let mut previous: Option<(f64, bool)> = None;
    let mut words = Vec::new();
    for op in align_tokens(&ref_keys, &hyp_keys) {
        let time = match op {
            Op::Del { .. } => None,
            Op::Match { hypothesis, .. } | Op::Sub { hypothesis, .. } | Op::Ins { hypothesis } => {
                hyp_times.get(&hypothesis).copied()
            }
        };
        let token = match op {
            Op::Ins { hypothesis } => &hyp_tokens[hypothesis],
            Op::Match { reference, .. } | Op::Sub { reference, .. } | Op::Del { reference } => {
                &ref_tokens[reference]
            }
        };
        let error_type = match op {
            Op::Match { .. } => {
                matched += 1;
                "None"
            }
            Op::Sub { .. } => "Mispronunciation",
            Op::Del { .. } => {
                omissions += 1;
                "Omission"
            }
            Op::Ins { .. } => {
                insertions += 1;
                "Insertion"
            }
        };
        if let Some(time) = time {
            if let Some((end, pause_allowed)) = previous
                && !pause_allowed
                && time.start_time - end > LONG_PAUSE_SECONDS
            {
                long_pauses += 1;
            }
            previous = Some((time.end_time, token.pause_allowed));
            last_end = time.end_time;
        }
        words.push(WordResult {
            word: token.word.clone(),
            // Omitted words sit at the end of the previous timed word with zero duration.
            offset: round(time.map_or(last_end, |t| t.start_time) * TICKS_PER_SECOND),
            duration: time.map_or(0, |t| round((t.end_time - t.start_time) * TICKS_PER_SECOND)),
            pronunciation_assessment: WordAssessment {
                accuracy_score: if error_type == "None" { 100 } else { 0 },
                error_type,
            },
            phonemes: Vec::new(),
        });
    }

    let total = ref_tokens.len() as f64;
    let accuracy_score = clamp_score(100.0 * matched as f64 / total);
    let completeness_score = clamp_score(100.0 * (total - omissions as f64) / total);
    // Fluency: share of spoken words that belong to the reference, minus 10 per long mid-phrase pause.
    let fluency_score = clamp_score(
        100.0 * (hyp_tokens.len() - insertions) as f64 / hyp_tokens.len().max(1) as f64
            - PAUSE_PENALTY * long_pauses as f64,
    );
    // Accuracy dominates because it is the only per-word signal.
    let pronunciation_score = clamp_score(
        0.5 * accuracy_score as f64
            + 0.25 * completeness_score as f64
            + 0.25 * fluency_score as f64,
    );
    Ok(Assessment {
        scores: Scores {
            pronunciation_score,
            accuracy_score,
            completeness_score,
            fluency_score,
            prosody_score: None,
        },
        words,
    })
}
