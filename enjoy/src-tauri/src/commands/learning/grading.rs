//! `gradePractice` of `src/lib/practice-grading.ts`: validates the exercise, normalizes the answer
//! per exercise kind and grades it. `Err` carries the `PracticeGradingError` code.

use serde_json::{Value, json};

use super::contract::{collapse_ws, exercise, js_trim, nfc, utf16_len};

const MAX_FIXED_ANSWER_LENGTH: usize = 300;
const MAX_RECALL_ANSWER_LENGTH: usize = 24_000;
const APOSTROPHES: [char; 9] = [
    '\u{2018}', '\u{2019}', '\u{2bc}', '\u{ff07}', '\u{275b}', '\u{275c}', '\u{a78c}', '\u{2032}',
    '\u{b4}',
];

const INVALID_ANSWER: &str = "invalid_answer";

type Graded<T> = Result<T, &'static str>;

fn normalize_apostrophes(value: &str) -> String {
    nfc(value)
        .chars()
        .map(|c| if APOSTROPHES.contains(&c) { '\'' } else { c })
        .collect()
}

fn normalize_fill_answer(answer: &Value) -> Graded<String> {
    let text = answer.as_str().ok_or(INVALID_ANSWER)?;
    if utf16_len(text) > MAX_FIXED_ANSWER_LENGTH {
        return Err(INVALID_ANSWER);
    }
    let spaced = collapse_ws(&normalize_apostrophes(text).replace(',', " "));
    let normalized = js_trim(js_trim(&spaced).trim_end_matches(['.', '!', '?'])).to_lowercase();
    if normalized.is_empty() {
        Err(INVALID_ANSWER)
    } else {
        Ok(normalized)
    }
}

fn strings<'a>(value: &'a Value, key: &str) -> Vec<&'a str> {
    value[key]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Every element must be a known, distinct string; `max` bounds the array length.
fn normalize_id_answer(items: &[Value], max: usize, known: &[&str]) -> Graded<Vec<String>> {
    if items.is_empty() || items.len() > max {
        return Err(INVALID_ANSWER);
    }
    let mut seen: Vec<&str> = Vec::new();
    for item in items {
        let id = item.as_str().ok_or(INVALID_ANSWER)?;
        if !known.contains(&id) || seen.contains(&id) {
            return Err(INVALID_ANSWER);
        }
        seen.push(id);
    }
    Ok(items
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect())
}

fn normalize_retell_answer(answer: &Value) -> Graded<String> {
    let text = answer.as_str().ok_or(INVALID_ANSWER)?;
    if utf16_len(text) > MAX_RECALL_ANSWER_LENGTH {
        return Err(INVALID_ANSWER);
    }
    let normalized = js_trim(&collapse_ws(&normalize_apostrophes(text))).to_string();
    if normalized.is_empty() {
        Err(INVALID_ANSWER)
    } else {
        Ok(normalized)
    }
}

fn grade(
    kind: &str,
    correct: bool,
    normalized: Value,
    expected: Value,
    target_ids: &Value,
) -> Value {
    json!({
        "kind": kind,
        "correct": correct,
        "normalizedAnswer": normalized,
        "expectedAnswer": expected,
        "feedbackCode": if correct { "correct" } else { "incorrect" },
        "targetIds": target_ids,
    })
}

pub fn grade_practice(exercise_value: &Value, answer: &Value) -> Result<Value, &'static str> {
    if !exercise(exercise_value) {
        return Err("invalid_exercise");
    }
    let target_ids = &exercise_value["targetIds"];
    match exercise_value["kind"].as_str().unwrap_or("") {
        "meaning" => {
            let choice_ids: Vec<&str> = exercise_value["choices"]
                .as_array()
                .map(|c| c.iter().filter_map(|x| x["id"].as_str()).collect())
                .unwrap_or_default();
            let single;
            let items = match answer {
                Value::String(_) => {
                    single = [answer.clone()];
                    &single[..]
                }
                Value::Array(items) => items,
                _ => return Err(INVALID_ANSWER),
            };
            let mut normalized = normalize_id_answer(items, 8, &choice_ids)?;
            // Choice IDs are ASCII, so the default string sort (UTF-16 order) equals byte order.
            normalized.sort();
            let expected = exercise_value["answerChoiceIds"].clone();
            let mut expected_sorted: Vec<String> = strings(exercise_value, "answerChoiceIds")
                .iter()
                .map(|s| s.to_string())
                .collect();
            expected_sorted.sort();
            let correct = normalized == expected_sorted;
            Ok(grade(
                "meaning",
                correct,
                json!(normalized),
                expected,
                target_ids,
            ))
        }
        "fill" => {
            let normalized = normalize_fill_answer(answer)?;
            let accepted: Vec<String> = exercise_value["acceptedAnswers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(normalize_fill_answer)
                        .collect::<Graded<Vec<String>>>()
                })
                .transpose()?
                .unwrap_or_default();
            let correct = accepted.contains(&normalized);
            Ok(grade(
                "fill",
                correct,
                json!(normalized),
                exercise_value["acceptedAnswers"].clone(),
                target_ids,
            ))
        }
        "order" => {
            let token_ids: Vec<&str> = exercise_value["tokens"]
                .as_array()
                .map(|t| t.iter().filter_map(|x| x["id"].as_str()).collect())
                .unwrap_or_default();
            let items = answer.as_array().ok_or(INVALID_ANSWER)?;
            let normalized = normalize_id_answer(items, 32, &token_ids)?;
            let accepted = exercise_value["acceptedOrders"].clone();
            let correct = accepted
                .as_array()
                .is_some_and(|orders| orders.iter().any(|order| *order == json!(normalized)));
            Ok(grade(
                "order",
                correct,
                json!(normalized),
                accepted,
                target_ids,
            ))
        }
        _ => Ok(json!({
            "kind": "retell",
            "correct": null,
            "normalizedAnswer": normalize_retell_answer(answer)?,
            "expectedAnswer": null,
            "feedbackCode": "self_review",
            "targetIds": target_ids,
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::learning::contract::tests::recorded_cases;

    #[test]
    fn matches_the_recorded_typescript() -> Result<(), String> {
        let cases = recorded_cases()?;
        let mut checked = 0;
        let mut failures = Vec::new();
        for case in cases.iter().filter(|case| case["fn"] == "grade_practice") {
            let args = case["args"].as_array().cloned().unwrap_or_default();
            let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
            let actual = match grade_practice(arg(0), arg(1)) {
                Ok(grade) => json!({ "ok": true, "grade": grade }),
                Err(code) => json!({ "ok": false, "code": code }),
            };
            checked += 1;
            if actual != case["result"] {
                failures.push(format!(
                    "{}\n  expected {}\n  actual   {actual}",
                    case["args"], case["result"]
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {checked} cases differ:\n{}",
            failures.len(),
            failures
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(checked > 0, "no grade_practice cases recorded");
        Ok(())
    }
}
