//! The Rust port of `src/main/pronunciation/`.
//!
//! The scorer lives once, in the app (`src-tauri/src/pronunciation/score.rs`), and is built
//! here too so `rust-anything diff` replays the Node functions against the exact code the app
//! runs. This file only turns its types into the JSON values the bindings exchange.

#![forbid(unsafe_code)]

use serde_json::json;

#[path = "../../../src-tauri/src/pronunciation/score.rs"]
mod score;

use score::{Op, TimedWord};

/// Port of `tokenize` (`src/main/pronunciation/local-assessment.ts:26`).
pub fn tokenize(text: String) -> Result<Vec<serde_json::Value>, String> {
    score::tokenize(&text)
        .iter()
        .map(|token| serde_json::to_value(token).map_err(|error| error.to_string()))
        .collect()
}

/// Port of `alignTokens` (`src/main/pronunciation/local-assessment.ts:39`).
pub fn align_tokens(
    r#ref: Vec<String>,
    hyp: Vec<String>,
) -> Result<Vec<serde_json::Value>, String> {
    Ok(score::align_tokens(&r#ref, &hyp)
        .into_iter()
        .map(|op| match op {
            Op::Match {
                reference,
                hypothesis,
            } => {
                json!({ "type": "match", "ref": reference, "hyp": hypothesis })
            }
            Op::Sub {
                reference,
                hypothesis,
            } => {
                json!({ "type": "sub", "ref": reference, "hyp": hypothesis })
            }
            Op::Del { reference } => json!({ "type": "del", "ref": reference }),
            Op::Ins { hypothesis } => json!({ "type": "ins", "hyp": hypothesis }),
        })
        .collect())
}

/// Port of `scoreLocalAssessment` (`src/main/pronunciation/local-assessment.ts:76`).
pub fn score_local_assessment(
    reference: String,
    recognized: String,
    timeline: Option<Vec<serde_json::Value>>,
) -> Result<serde_json::Value, String> {
    let timeline: Vec<TimedWord> = timeline
        .unwrap_or_default()
        .iter()
        .map(|entry| {
            // The wire writes -0, NaN and the infinities as {"$num": "..."}.
            let number = |name: &str| {
                let value = &entry[name];
                match value["$num"].as_str() {
                    Some(text) => text.parse().ok(),
                    None => value.as_f64(),
                }
                .ok_or("TypeError: timeline entry")
            };
            Ok(TimedWord {
                text: entry["text"]
                    .as_str()
                    .ok_or("TypeError: timeline entry")?
                    .to_string(),
                start_time: number("startTime")?,
                end_time: number("endTime")?,
            })
        })
        .collect::<Result<_, &str>>()?;
    let assessment = score::score_local_assessment(&reference, &recognized, &timeline)?;
    serde_json::to_value(assessment).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_reading_scores_full_marks() {
        let result =
            score_local_assessment("The quick fox.".into(), "the QUICK fox".into(), None).unwrap();
        assert_eq!(result["scores"]["pronunciationScore"], 100);
        assert_eq!(result["words"][2]["word"], "fox");
    }

    #[test]
    fn an_empty_reference_is_an_error() {
        assert_eq!(
            score_local_assessment("...".into(), "hello".into(), None).unwrap_err(),
            "Error: Reference text has no words."
        );
    }
}
