//! Pure learning-studio contract: the zod schemas of `src/lib/learning-schemas.ts`, the structural
//! validators there, the lesson evaluator of `src/lib/learning-validator.ts` and the CEFR rubric of
//! `src/lib/cefr-rubrics.ts`. `rust/app-cases/learning-contract/cases.jsonl` (recorded from the
//! TypeScript by `scripts/learning-contract-record.mjs`) pins every function to the original.
//!
//! JavaScript quirks kept on purpose: string lengths count UTF-16 code units, `trim()` and `\s` use the
//! ECMAScript white-space set (not Rust's), `z.number().int()` accepts `2.0`, strict objects reject
//! unknown keys, and optional fields reject `null`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Issue {
    pub code: String,
    pub path: Vec<Value>,
    pub message: String,
}

pub struct Evaluation {
    pub issues: Vec<Issue>,
    pub warnings: Vec<Issue>,
}

impl Evaluation {
    pub fn ok(&self) -> bool {
        self.issues.is_empty()
    }
}

macro_rules! path_slice {
    ($($part:expr),* $(,)?) => { [$(Value::from($part)),*] };
}

macro_rules! path {
    ($($part:expr),* $(,)?) => { vec![$(Value::from($part)),*] };
}

fn issue(code: &str, path: Vec<Value>, message: String) -> Issue {
    Issue {
        code: code.to_string(),
        path,
        message,
    }
}

fn schema_issue(part: &str) -> Issue {
    issue("schema_invalid", path![part], SCHEMA_MESSAGE.to_string())
}

/// The recorder writes this message for every schema issue; zod's own messages are not reproduced.
const SCHEMA_MESSAGE: &str = "does not match the learning contract schema";

// ---------------------------------------------------------------------------------------------
// JavaScript text semantics
// ---------------------------------------------------------------------------------------------

/// ECMAScript WhiteSpace plus LineTerminator: what `trim()` removes and `\s` matches.
pub(super) fn is_js_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// The same set as a regex class, for the patterns that use `\s`.
const WS_CLASS: &str = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";

pub(super) fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_ws)
}

/// `value.replace(/\s+/gu, " ")`.
pub(super) fn collapse_ws(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut in_run = false;
    for c in value.chars() {
        if is_js_ws(c) {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            in_run = false;
            out.push(c);
        }
    }
    out
}

pub(super) fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

pub(super) fn nfc(value: &str) -> String {
    ComposingNormalizerBorrowed::new_nfc()
        .normalize(value)
        .into_owned()
}

fn nfkc(value: &str) -> String {
    ComposingNormalizerBorrowed::new_nfkc()
        .normalize(value)
        .into_owned()
}

pub fn count_words(value: &str) -> usize {
    value
        .split(is_js_ws)
        .filter(|word| !word.is_empty())
        .count()
}

fn normalize_with(value: &str, apostrophes: &[char]) -> String {
    let folded: String = nfkc(value)
        .chars()
        .map(|c| if apostrophes.contains(&c) { '\'' } else { c })
        .collect();
    collapse_ws(js_trim(&folded.to_lowercase()))
}

/// `normalizeMatchText` of learning-validator.ts.
fn normalize_match_text(value: &str) -> String {
    normalize_with(
        value,
        &['\u{2018}', '\u{2019}', '\u{201b}', '\u{2bc}', '\u{ff07}'],
    )
}

static LETTER_OR_NUMBER: LazyLock<Regex> = LazyLock::new(|| compile(r"^[\p{L}\p{N}]$"));
static BOUNDARY: LazyLock<Regex> = LazyLock::new(|| compile(r"^[\p{L}\p{N}_']$"));

/// Every pattern here is a fixed literal; a failure to compile is a build-time bug that tests catch.
fn compile(pattern: &str) -> Regex {
    match Regex::new(pattern) {
        Ok(regex) => regex,
        Err(error) => panic!("invalid built-in pattern {pattern}: {error}"),
    }
}

fn char_matches(regex: &Regex, c: char) -> bool {
    let mut buffer = [0u8; 4];
    regex.is_match(c.encode_utf8(&mut buffer))
}

// ---------------------------------------------------------------------------------------------
// Schema checks (zod 3.25.76 semantics; valid input comes back unchanged, so a bool is enough)
// ---------------------------------------------------------------------------------------------

fn object_of<'a>(
    value: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Option<&'a Map<String, Value>> {
    let map = value.as_object()?;
    if map
        .keys()
        .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return None;
    }
    required
        .iter()
        .all(|key| map.contains_key(*key))
        .then_some(map)
}

fn req(map: &Map<String, Value>, key: &str, check: impl Fn(&Value) -> bool) -> bool {
    map.get(key).is_some_and(check)
}

/// An optional field: absent passes, `null` and every other wrong type fail.
fn opt(map: &Map<String, Value>, key: &str, check: impl Fn(&Value) -> bool) -> bool {
    map.get(key).is_none_or(check)
}

fn string_max(value: &Value, max: usize) -> bool {
    value.as_str().is_some_and(|text| utf16_len(text) <= max)
}

fn bounded(max: usize) -> impl Fn(&Value) -> bool {
    move |value| {
        value
            .as_str()
            .is_some_and(|text| utf16_len(text) <= max && !js_trim(text).is_empty())
    }
}

fn lesson_text(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        utf16_len(text) <= 24_000
            && !js_trim(text).is_empty()
            && count_words(text) <= MAX_LESSON_WORDS
    })
}

const MAX_LESSON_WORDS: usize = 1_200;

fn array_of(value: &Value, min: usize, max: usize, check: impl Fn(&Value) -> bool) -> bool {
    value
        .as_array()
        .is_some_and(|items| (min..=max).contains(&items.len()) && items.iter().all(check))
}

fn one_of(value: &Value, options: &[&str]) -> bool {
    value.as_str().is_some_and(|text| options.contains(&text))
}

fn int_in(value: &Value, min: f64, max: f64) -> bool {
    value
        .as_number()
        .and_then(|number| number.as_f64())
        .is_some_and(|n| n.is_finite() && n.fract() == 0.0 && n >= min && n <= max)
}

fn unique(values: &[&str]) -> bool {
    values.iter().collect::<HashSet<_>>().len() == values.len()
}

pub fn is_content_id(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        let bytes = text.as_bytes();
        (1..=64).contains(&bytes.len())
            && bytes[0].is_ascii_alphanumeric()
            && bytes[1..]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    })
}

/// zod 3.25.76 `z.string().uuid()`: 8-4-4-4-12 hexadecimal groups, any version.
pub fn is_resource_id(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        let groups: Vec<&str> = text.split('-').collect();
        groups.len() == 5
            && [8, 4, 4, 4, 12].iter().zip(&groups).all(|(len, group)| {
                group.len() == *len && group.bytes().all(|b| b.is_ascii_hexdigit())
            })
    })
}

const CEFR_LEVELS: [&str; 6] = ["A1", "A2", "B1", "B2", "C1", "C2"];

pub fn is_cefr_level(value: &Value) -> bool {
    one_of(value, &CEFR_LEVELS)
}

fn evidence(value: &Value) -> bool {
    object_of(value, &["status"], &["source"]).is_some_and(|map| {
        req(map, "status", |v| {
            one_of(v, &["dictionary", "user", "unverified"])
        }) && opt(map, "source", bounded(300))
    })
}

fn learning_target(value: &Value) -> bool {
    object_of(
        value,
        &[
            "id",
            "term",
            "sense",
            "definition",
            "translationVi",
            "example",
        ],
        &["inflections", "evidence"],
    )
    .is_some_and(|map| {
        req(map, "id", is_content_id)
            && req(map, "term", bounded(80))
            && req(map, "sense", bounded(500))
            && req(map, "definition", bounded(600))
            && req(map, "translationVi", bounded(600))
            && req(map, "example", bounded(600))
            && opt(map, "inflections", |v| array_of(v, 0, 12, bounded(80)))
            && opt(map, "evidence", evidence)
    })
}

fn is_length(value: &Value) -> bool {
    one_of(value, &["short", "medium", "long"])
}

pub fn lesson_brief(value: &Value) -> bool {
    object_of(
        value,
        &["level", "length", "imageCount", "audio", "targets"],
        &["topic", "keywords"],
    )
    .is_some_and(|map| {
        opt(map, "topic", |v| string_max(v, 500))
            && opt(map, "keywords", |v| array_of(v, 0, 12, bounded(80)))
            && req(map, "level", is_cefr_level)
            && req(map, "length", is_length)
            && req(map, "imageCount", |v| int_in(v, 0.0, 4.0))
            && req(map, "audio", Value::is_boolean)
            && req(map, "targets", |v| array_of(v, 1, 12, learning_target))
    })
}

pub fn map_brief(value: &Value) -> bool {
    object_of(value, &["level", "illustrations"], &[]).is_some_and(|map| {
        req(map, "level", is_cefr_level) && req(map, "illustrations", Value::is_boolean)
    })
}

fn content_ids(min: usize, max: usize) -> impl Fn(&Value) -> bool {
    move |value| array_of(value, min, max, is_content_id)
}

fn text_strings<'a>(value: &'a Value, key: &str) -> Vec<&'a str> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn lesson_section(value: &Value) -> bool {
    object_of(value, &["id", "text", "targetIds"], &[]).is_some_and(|map| {
        req(map, "id", is_content_id)
            && req(map, "text", lesson_text)
            && req(map, "targetIds", content_ids(0, 12))
    })
}

fn glossary_entry(value: &Value) -> bool {
    object_of(
        value,
        &["targetId", "definition", "translationVi", "example"],
        &[],
    )
    .is_some_and(|map| {
        req(map, "targetId", is_content_id)
            && req(map, "definition", bounded(600))
            && req(map, "translationVi", bounded(600))
            && req(map, "example", bounded(600))
    })
}

fn lesson_scene(value: &Value) -> bool {
    object_of(
        value,
        &["id", "description", "sectionIds", "targetIds"],
        &["entityDescriptionIds"],
    )
    .is_some_and(|map| {
        req(map, "id", is_content_id)
            && req(map, "description", lesson_text)
            && req(map, "sectionIds", content_ids(0, 12))
            && req(map, "targetIds", content_ids(0, 12))
            && opt(map, "entityDescriptionIds", content_ids(0, 24))
    })
}

fn entity_description(value: &Value) -> bool {
    object_of(value, &["id", "description"], &["entityResourceId"]).is_some_and(|map| {
        req(map, "id", is_content_id)
            && req(map, "description", lesson_text)
            && opt(map, "entityResourceId", is_resource_id)
    })
}

fn id_text_pair(value: &Value, text_max: usize) -> bool {
    object_of(value, &["id", "text"], &[])
        .is_some_and(|map| req(map, "id", is_content_id) && req(map, "text", bounded(text_max)))
}

fn choice_ids(value: &Value) -> Vec<&str> {
    value
        .get("choices")
        .or_else(|| value.get("tokens"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("id").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

pub fn exercise(value: &Value) -> bool {
    let Some(kind) = value.get("kind").and_then(Value::as_str) else {
        return false;
    };
    let base = ["kind", "id", "prompt", "targetIds"];
    let with =
        |extra: &[&'static str]| -> Vec<&str> { base.iter().chain(extra).copied().collect() };
    let base_ok = |map: &Map<String, Value>| {
        req(map, "id", is_content_id)
            && req(map, "prompt", bounded(1_200))
            && req(map, "targetIds", content_ids(1, 12))
    };
    match kind {
        "meaning" => {
            object_of(value, &with(&["choices", "answerChoiceIds"]), &[]).is_some_and(|map| {
                base_ok(map)
                    && req(map, "choices", |v| {
                        array_of(v, 2, 8, |c| id_text_pair(c, 300))
                    })
                    && req(map, "answerChoiceIds", content_ids(1, 8))
                    && {
                        let ids = choice_ids(value);
                        let texts: Vec<&str> = value["choices"]
                            .as_array()
                            .map(|c| {
                                c.iter()
                                    .filter_map(|x| x.get("text").and_then(Value::as_str))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let answers = text_strings(value, "answerChoiceIds");
                        unique(&ids)
                            && unique(&texts)
                            && unique(&answers)
                            && answers.iter().all(|a| ids.contains(a))
                    }
            })
        }
        "fill" => object_of(value, &with(&["acceptedAnswers"]), &[]).is_some_and(|map| {
            base_ok(map)
                && req(map, "acceptedAnswers", |v| array_of(v, 1, 8, bounded(300)))
                && unique(&text_strings(value, "acceptedAnswers"))
        }),
        "order" => object_of(value, &with(&["tokens", "acceptedOrders"]), &[]).is_some_and(|map| {
            base_ok(map)
                && req(map, "tokens", |v| {
                    array_of(v, 2, 32, |t| id_text_pair(t, 120))
                })
                && req(map, "acceptedOrders", |v| {
                    array_of(v, 1, 8, content_ids(2, 32))
                })
                && {
                    let ids = choice_ids(value);
                    unique(&ids)
                        && value["acceptedOrders"].as_array().is_some_and(|orders| {
                            orders.iter().all(|order| {
                                let order: Vec<&str> = order
                                    .as_array()
                                    .map(|o| o.iter().filter_map(Value::as_str).collect())
                                    .unwrap_or_default();
                                order.len() == ids.len()
                                    && unique(&order)
                                    && order.iter().all(|id| ids.contains(id))
                            })
                        })
                }
        }),
        "retell" => object_of(value, &with(&[]), &["hints"]).is_some_and(|map| {
            base_ok(map) && opt(map, "hints", |v| array_of(v, 0, 8, bounded(300)))
        }),
        _ => false,
    }
}

pub fn lesson_draft(value: &Value) -> bool {
    object_of(
        value,
        &[
            "title",
            "sections",
            "glossary",
            "scenes",
            "exercises",
            "entityDescriptions",
        ],
        &[],
    )
    .is_some_and(|map| {
        req(map, "title", bounded(200))
            && req(map, "sections", |v| array_of(v, 1, 12, lesson_section))
            && req(map, "glossary", |v| array_of(v, 1, 12, glossary_entry))
            && req(map, "scenes", |v| array_of(v, 0, 4, lesson_scene))
            && req(map, "exercises", |v| array_of(v, 0, 48, exercise))
            && req(map, "entityDescriptions", |v| {
                array_of(v, 0, 24, entity_description)
            })
            && value["sections"].as_array().is_some_and(|sections| {
                sections
                    .iter()
                    .map(|s| count_words(s["text"].as_str().unwrap_or("")))
                    .sum::<usize>()
                    <= MAX_LESSON_WORDS
            })
    })
}

fn mindmap_node(value: &Value) -> bool {
    object_of(
        value,
        &[
            "id",
            "term",
            "sense",
            "definition",
            "translationVi",
            "example",
            "evidence",
        ],
        &["partOfSpeech", "ipa"],
    )
    .is_some_and(|map| {
        req(map, "id", is_content_id)
            && req(map, "term", bounded(80))
            && req(map, "sense", bounded(500))
            && req(map, "definition", bounded(600))
            && req(map, "translationVi", bounded(600))
            && opt(map, "partOfSpeech", bounded(40))
            && opt(map, "ipa", bounded(120))
            && req(map, "example", bounded(600))
            && req(map, "evidence", evidence)
    })
}

fn mindmap_edge(value: &Value) -> bool {
    object_of(value, &["id", "source", "target", "kind", "evidence"], &[]).is_some_and(|map| {
        req(map, "id", is_content_id)
            && req(map, "source", is_content_id)
            && req(map, "target", is_content_id)
            && req(map, "kind", |v| {
                one_of(
                    v,
                    &[
                        "category",
                        "synonym",
                        "antonym",
                        "word-family",
                        "collocation",
                        "situation",
                        "related-concept",
                    ],
                )
            })
            && req(map, "evidence", evidence)
    })
}

fn study_group(value: &Value) -> bool {
    object_of(
        value,
        &[
            "id",
            "title",
            "translationVi",
            "nodeIds",
            "example",
            "exampleTranslationVi",
        ],
        &["illustration"],
    )
    .is_some_and(|map| {
        req(map, "id", is_content_id)
            && req(map, "title", bounded(120))
            && req(map, "translationVi", bounded(300))
            && req(map, "nodeIds", content_ids(1, 6))
            && req(map, "example", bounded(600))
            && req(map, "exampleTranslationVi", bounded(600))
            && opt(map, "illustration", |v| {
                object_of(v, &["prompt", "alt"], &[]).is_some_and(|m| {
                    req(m, "prompt", bounded(1_200)) && req(m, "alt", bounded(500))
                })
            })
    })
}

pub fn mindmap_graph(value: &Value) -> bool {
    object_of(value, &["rootNodeId", "nodes", "edges"], &["studyGroups"]).is_some_and(|map| {
        req(map, "rootNodeId", is_content_id)
            && req(map, "nodes", |v| array_of(v, 1, 40, mindmap_node))
            && req(map, "edges", |v| array_of(v, 0, 120, mindmap_edge))
            && opt(map, "studyGroups", |v| array_of(v, 1, 8, study_group))
    })
}

// ---------------------------------------------------------------------------------------------
// Typed views of values the schema checks already accepted
// ---------------------------------------------------------------------------------------------

fn parse<T: DeserializeOwned>(value: &Value) -> Option<T> {
    serde_json::from_value(value.clone()).ok()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Brief {
    level: String,
    length: String,
    image_count: f64,
    keywords: Option<Vec<String>>,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    id: String,
    term: String,
    sense: String,
    inflections: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Draft {
    sections: Vec<Section>,
    glossary: Vec<GlossaryEntry>,
    scenes: Vec<Scene>,
    exercises: Vec<Exercise>,
    entity_descriptions: Vec<IdOnly>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Section {
    id: String,
    text: String,
    target_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GlossaryEntry {
    target_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scene {
    id: String,
    section_ids: Vec<String>,
    target_ids: Vec<String>,
    entity_description_ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

#[derive(Deserialize)]
struct TextItem {
    text: String,
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
enum Exercise {
    Meaning {
        id: String,
        prompt: String,
        target_ids: Vec<String>,
        choices: Vec<TextItem>,
    },
    Fill {
        id: String,
        prompt: String,
        target_ids: Vec<String>,
        accepted_answers: Vec<String>,
    },
    Order {
        id: String,
        prompt: String,
        target_ids: Vec<String>,
        tokens: Vec<TextItem>,
    },
    Retell {
        id: String,
        target_ids: Vec<String>,
    },
}

impl Exercise {
    fn id(&self) -> &str {
        match self {
            Self::Meaning { id, .. }
            | Self::Fill { id, .. }
            | Self::Order { id, .. }
            | Self::Retell { id, .. } => id,
        }
    }

    fn target_ids(&self) -> &[String] {
        match self {
            Self::Meaning { target_ids, .. }
            | Self::Fill { target_ids, .. }
            | Self::Order { target_ids, .. }
            | Self::Retell { target_ids, .. } => target_ids,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Meaning { .. } => "meaning",
            Self::Fill { .. } => "fill",
            Self::Order { .. } => "order",
            Self::Retell { .. } => "retell",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Graph {
    root_node_id: String,
    nodes: Vec<IdOnly>,
    edges: Vec<Edge>,
    study_groups: Option<Vec<Group>>,
}

#[derive(Deserialize)]
struct Edge {
    id: String,
    source: String,
    target: String,
    kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Group {
    id: String,
    node_ids: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// validateLessonDraft / validateMindmapGraph
// ---------------------------------------------------------------------------------------------

fn duplicate_id_issues<'a>(ids: impl Iterator<Item = &'a str>, base: &[Value]) -> Vec<Issue> {
    let mut seen = HashSet::new();
    let mut issues = Vec::new();
    for (index, id) in ids.enumerate() {
        if !seen.insert(id) {
            let mut path = base.to_vec();
            path.extend(path![index, "id"]);
            issues.push(issue("duplicate_id", path, format!("duplicate ID: {id}")));
        }
    }
    issues
}

fn indexed(base: &[Value], index: usize) -> Vec<Value> {
    let mut path = base.to_vec();
    path.push(Value::from(index));
    path
}

fn target_reference_issues(
    ids: &[String],
    brief_ids: &HashSet<&str>,
    base: &[Value],
) -> Vec<Issue> {
    ids.iter()
        .enumerate()
        .filter(|(_, id)| !brief_ids.contains(id.as_str()))
        .map(|(index, id)| {
            issue(
                "target_out_of_scope",
                indexed(base, index),
                format!("target ID is outside the finalized brief: {id}"),
            )
        })
        .collect()
}

fn duplicate_reference_issues(values: &[String], base: &[Value]) -> Vec<Issue> {
    let mut seen = HashSet::new();
    let mut issues = Vec::new();
    for (index, value) in values.iter().enumerate() {
        if !seen.insert(value.as_str()) {
            issues.push(issue(
                "duplicate_reference",
                indexed(base, index),
                format!("duplicate reference: {value}"),
            ));
        }
    }
    issues
}

fn parse_lesson(draft: &Value, brief: &Value) -> Result<(Draft, Brief), Vec<Issue>> {
    let mut issues = Vec::new();
    if !lesson_brief(brief) {
        issues.push(schema_issue("brief"));
    }
    if !lesson_draft(draft) {
        issues.push(schema_issue("draft"));
    }
    if !issues.is_empty() {
        return Err(issues);
    }
    match (parse::<Draft>(draft), parse::<Brief>(brief)) {
        (Some(draft), Some(brief)) => Ok((draft, brief)),
        _ => Err(vec![schema_issue("draft")]),
    }
}

/// Empty means the draft is structurally valid against the brief.
pub fn validate_lesson_draft(draft: &Value, brief: &Value) -> Vec<Issue> {
    match parse_lesson(draft, brief) {
        Ok((draft, brief)) => structural_issues(&draft, &brief),
        Err(issues) => issues,
    }
}

fn structural_issues(draft: &Draft, brief: &Brief) -> Vec<Issue> {
    let mut issues = Vec::new();
    let brief_ids: HashSet<&str> = brief.targets.iter().map(|t| t.id.as_str()).collect();
    if draft.scenes.len() as f64 > brief.image_count {
        issues.push(issue(
            "scene_count_exceeds_brief",
            path!["draft", "scenes"],
            format!(
                "draft contains {} scenes but brief allows {}",
                draft.scenes.len(),
                brief.image_count
            ),
        ));
    }
    issues.extend(duplicate_id_issues(
        brief.targets.iter().map(|t| t.id.as_str()),
        &path_slice!["brief", "targets"],
    ));
    issues.extend(duplicate_id_issues(
        draft.sections.iter().map(|s| s.id.as_str()),
        &path_slice!["draft", "sections"],
    ));
    issues.extend(duplicate_id_issues(
        draft.scenes.iter().map(|s| s.id.as_str()),
        &path_slice!["draft", "scenes"],
    ));
    issues.extend(duplicate_id_issues(
        draft.exercises.iter().map(Exercise::id),
        &path_slice!["draft", "exercises"],
    ));
    issues.extend(duplicate_id_issues(
        draft.entity_descriptions.iter().map(|e| e.id.as_str()),
        &path_slice!["draft", "entityDescriptions"],
    ));

    let section_ids: HashSet<&str> = draft.sections.iter().map(|s| s.id.as_str()).collect();
    let entity_ids: HashSet<&str> = draft
        .entity_descriptions
        .iter()
        .map(|e| e.id.as_str())
        .collect();
    let mut section_target_ids = HashSet::new();
    for (index, section) in draft.sections.iter().enumerate() {
        section_target_ids.extend(section.target_ids.iter().map(String::as_str));
        let base = path!["draft", "sections", index, "targetIds"];
        issues.extend(duplicate_reference_issues(&section.target_ids, &base));
        issues.extend(target_reference_issues(
            &section.target_ids,
            &brief_ids,
            &base,
        ));
    }
    for (index, scene) in draft.scenes.iter().enumerate() {
        let targets = path!["draft", "scenes", index, "targetIds"];
        let sections = path!["draft", "scenes", index, "sectionIds"];
        let entities = path!["draft", "scenes", index, "entityDescriptionIds"];
        issues.extend(duplicate_reference_issues(&scene.target_ids, &targets));
        issues.extend(duplicate_reference_issues(&scene.section_ids, &sections));
        issues.extend(target_reference_issues(
            &scene.target_ids,
            &brief_ids,
            &targets,
        ));
        for (section_index, section_id) in scene.section_ids.iter().enumerate() {
            if !section_ids.contains(section_id.as_str()) {
                issues.push(issue(
                    "dangling_reference",
                    indexed(&sections, section_index),
                    format!("scene references missing section ID: {section_id}"),
                ));
            }
        }
        let entity_list = scene.entity_description_ids.as_deref().unwrap_or(&[]);
        for (entity_index, entity_id) in entity_list.iter().enumerate() {
            if !entity_ids.contains(entity_id.as_str()) {
                issues.push(issue(
                    "dangling_reference",
                    indexed(&entities, entity_index),
                    format!("scene references missing entity description ID: {entity_id}"),
                ));
            }
        }
        issues.extend(duplicate_reference_issues(entity_list, &entities));
    }
    for (index, entry) in draft.glossary.iter().enumerate() {
        if !brief_ids.contains(entry.target_id.as_str()) {
            issues.push(issue(
                "target_out_of_scope",
                path!["draft", "glossary", index, "targetId"],
                format!(
                    "glossary target ID is outside the finalized brief: {}",
                    entry.target_id
                ),
            ));
        }
    }
    for (index, exercise) in draft.exercises.iter().enumerate() {
        let base = path!["draft", "exercises", index, "targetIds"];
        issues.extend(duplicate_reference_issues(exercise.target_ids(), &base));
        issues.extend(target_reference_issues(
            exercise.target_ids(),
            &brief_ids,
            &base,
        ));
    }
    for target in &brief.targets {
        if !section_target_ids.contains(target.id.as_str()) {
            issues.push(issue(
                "target_missing_from_sections",
                path!["brief", "targets", target.id.as_str()],
                format!("target is not used in any lesson section: {}", target.id),
            ));
        }
        let entries = draft
            .glossary
            .iter()
            .filter(|entry| entry.target_id == target.id)
            .count();
        if entries == 0 {
            issues.push(issue(
                "missing_glossary_entry",
                path!["draft", "glossary"],
                format!("target is missing a glossary entry: {}", target.id),
            ));
        } else if entries > 1 {
            issues.push(issue(
                "duplicate_id",
                path!["draft", "glossary"],
                format!("target has multiple glossary entries: {}", target.id),
            ));
        }
    }
    issues
}

/// Empty means the graph is valid.
pub fn validate_mindmap_graph(graph: &Value) -> Vec<Issue> {
    if !mindmap_graph(graph) {
        return vec![schema_issue("graph")];
    }
    let Some(graph) = parse::<Graph>(graph) else {
        return vec![schema_issue("graph")];
    };
    let mut issues = Vec::new();
    issues.extend(duplicate_id_issues(
        graph.nodes.iter().map(|n| n.id.as_str()),
        &path_slice!["graph", "nodes"],
    ));
    issues.extend(duplicate_id_issues(
        graph.edges.iter().map(|e| e.id.as_str()),
        &path_slice!["graph", "edges"],
    ));
    let mut entity_ids = HashSet::new();
    let mut claim = |id: &str, path: Vec<Value>, issues: &mut Vec<Issue>| {
        if !entity_ids.insert(id.to_string()) {
            issues.push(issue(
                "duplicate_id",
                path,
                format!("duplicate graph entity ID: {id}"),
            ));
        }
    };
    for (index, node) in graph.nodes.iter().enumerate() {
        claim(&node.id, path!["graph", "nodes", index], &mut issues);
    }
    for (index, edge) in graph.edges.iter().enumerate() {
        claim(&edge.id, path!["graph", "edges", index], &mut issues);
    }
    for (index, group) in graph.study_groups.iter().flatten().enumerate() {
        claim(
            &group.id,
            path!["graph", "studyGroups", index, "id"],
            &mut issues,
        );
    }
    let node_ids: HashSet<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
    if !node_ids.contains(graph.root_node_id.as_str()) {
        issues.push(issue(
            "dangling_reference",
            path!["graph", "rootNodeId"],
            format!("root node ID does not exist: {}", graph.root_node_id),
        ));
    }
    let mut relations = HashSet::new();
    for (index, edge) in graph.edges.iter().enumerate() {
        let at = path!["graph", "edges", index];
        if !node_ids.contains(edge.source.as_str()) {
            let mut path = at.clone();
            path.push("source".into());
            issues.push(issue(
                "dangling_reference",
                path,
                format!("edge source ID does not exist: {}", edge.source),
            ));
        }
        if !node_ids.contains(edge.target.as_str()) {
            let mut path = at.clone();
            path.push("target".into());
            issues.push(issue(
                "dangling_reference",
                path,
                format!("edge target ID does not exist: {}", edge.target),
            ));
        }
        if edge.source == edge.target {
            issues.push(issue(
                "self_edge",
                at.clone(),
                "graph edges cannot connect a node to itself".to_string(),
            ));
        }
        if !relations.insert((
            edge.source.as_str(),
            edge.target.as_str(),
            edge.kind.as_str(),
        )) {
            issues.push(issue(
                "duplicate_edge",
                at,
                "duplicate graph relation".to_string(),
            ));
        }
    }
    if let Some(groups) = &graph.study_groups {
        let mut assigned = HashSet::new();
        for (group_index, group) in groups.iter().enumerate() {
            for (node_index, node_id) in group.node_ids.iter().enumerate() {
                let at = path!["graph", "studyGroups", group_index, "nodeIds", node_index];
                if *node_id == graph.root_node_id {
                    issues.push(issue(
                        "root_in_study_group",
                        at.clone(),
                        "study groups cannot contain the root node".to_string(),
                    ));
                } else if !node_ids.contains(node_id.as_str()) {
                    issues.push(issue(
                        "dangling_reference",
                        at.clone(),
                        format!("study group references missing node ID: {node_id}"),
                    ));
                }
                if !assigned.insert(node_id.as_str()) {
                    issues.push(issue(
                        "duplicate_reference",
                        at,
                        format!("study group node is assigned more than once: {node_id}"),
                    ));
                }
            }
        }
        for node in &graph.nodes {
            if node.id != graph.root_node_id && !assigned.contains(node.id.as_str()) {
                issues.push(issue(
                    "missing_study_group_member",
                    path!["graph", "studyGroups"],
                    format!("nonroot node is missing from study groups: {}", node.id),
                ));
            }
        }
    }
    issues
}

/// `validateGeneratedMindmapGraph`: a valid graph and brief, plus study groups, IPA on every
/// nonroot node and, for an illustrated brief, an illustration on every group.
pub fn validate_generated_mindmap_graph(graph: &Value, brief: &Value) -> Vec<Issue> {
    let mut issues = validate_mindmap_graph(graph);
    if !map_brief(brief) {
        issues.push(schema_issue("brief"));
    }
    if !issues.is_empty() {
        return issues;
    }
    if graph.get("studyGroups").is_none_or(Value::is_null) {
        issues.push(issue(
            "missing_study_groups",
            path!["graph", "studyGroups"],
            "newly generated mindmaps require study groups".into(),
        ));
    }
    for (index, node) in graph["nodes"].as_array().into_iter().flatten().enumerate() {
        let empty = node["ipa"].as_str().is_none_or(str::is_empty);
        if node["id"] != graph["rootNodeId"] && empty {
            issues.push(issue(
                "missing_ipa",
                path!["graph", "nodes", index, "ipa"],
                format!(
                    "newly generated nonroot node requires IPA: {}",
                    node["id"].as_str().unwrap_or_default()
                ),
            ));
        }
    }
    if brief["illustrations"] == true {
        let groups = graph["studyGroups"].as_array().into_iter().flatten();
        for (index, group) in groups.enumerate() {
            if group.get("illustration").is_none_or(Value::is_null) {
                issues.push(issue(
                    "missing_illustration",
                    path!["graph", "studyGroups", index, "illustration"],
                    format!(
                        "illustrated map group requires an illustration: {}",
                        group["id"].as_str().unwrap_or_default()
                    ),
                ));
            }
        }
    }
    issues
}

// ---------------------------------------------------------------------------------------------
// CEFR rubric
// ---------------------------------------------------------------------------------------------

/// `getCefrRubric` as the job context sends it.
pub fn rubric_json(level: &str, length: &str) -> Value {
    let rubric = rubric(level, length);
    serde_json::json!({
        "wordRange": [rubric.words.0, rubric.words.1],
        "maxSentenceWords": rubric.max_sentence_words,
    })
}

struct Rubric {
    words: (usize, usize),
    max_sentence_words: usize,
}

fn rubric(level: &str, length: &str) -> Rubric {
    let (short, medium, long) = match level {
        "A1" => ((60, 120, 12), (100, 180, 12), (150, 250, 14)),
        "A2" => ((100, 180, 16), (150, 250, 18), (220, 350, 20)),
        "B1" => ((140, 220, 20), (220, 350, 24), (320, 500, 28)),
        "B2" => ((180, 280, 24), (280, 450, 30), (420, 650, 34)),
        "C1" => ((220, 340, 28), (340, 550, 36), (500, 800, 40)),
        _ => ((260, 400, 32), (400, 650, 42), (600, 900, 48)),
    };
    let (min, max, sentence) = match length {
        "short" => short,
        "medium" => medium,
        _ => long,
    };
    Rubric {
        words: (min, max),
        max_sentence_words: sentence,
    }
}

fn level_index(level: &str) -> Option<usize> {
    CEFR_LEVELS.iter().position(|candidate| *candidate == level)
}

fn curated_target_level(term: &str) -> Option<&'static str> {
    let normalized = normalize_with(term, &['\u{2018}', '\u{2019}', '\u{2bc}', '\u{ff07}']);
    Some(match normalized.as_str() {
        "nevertheless" | "consequently" | "sustainable" | "ambiguous" => "B2",
        "meticulous" | "entrepreneurship" | "interdisciplinary" | "polysemy" | "circadian"
        | "photosynthesis" => "C1",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// evaluateLessonDraft
// ---------------------------------------------------------------------------------------------

const ENGLISH_FUNCTION_WORDS: [&str; 29] = [
    "a", "an", "and", "are", "at", "can", "do", "for", "from", "he", "i", "in", "is", "it", "my",
    "of", "on", "she", "that", "the", "their", "they", "this", "to", "was", "we", "were", "with",
    "you",
];
const VIETNAMESE_FUNCTION_WORDS: [&str; 15] = [
    "bạn", "cho", "có", "của", "đang", "đến", "đi", "là", "một", "mua", "những", "tôi", "trong",
    "và", "với",
];
const VIETNAMESE_DIACRITICS: &str =
    "ăâđêôơưáàảãạắằẳẵặấầẩẫậéèẻẽẹếềểễệíìỉĩịóòỏõọốồổỗộớờởỡợúùủũụứừửữựýỳỷỹỵ";

static THAI_LETTER: LazyLock<Regex> = LazyLock::new(|| compile(r"\p{Script=Thai}"));
static LATIN_LETTER: LazyLock<Regex> = LazyLock::new(|| compile(r"\p{Script=Latin}"));
static FILL_BLANK: LazyLock<Regex> = LazyLock::new(|| compile(r"_{2,}"));
static NOUN_PHRASE_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?iu)(?:^|[^\p{{L}}\p{{N}}'_])(a|an|the)(?:{WS_CLASS}+(large|flexible|small))?{WS_CLASS}*$"
    ))
});
static POSSESSIVE_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?:^|[^\p{{L}}\p{{N}}'_])([A-Z][a-z]{{1,31}})['’]s{WS_CLASS}*$"
    ))
});
static INFINITIVE_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| compile(&format!(r"(?iu)(?:^|[^\p{{L}}\p{{N}}'_])(to){WS_CLASS}*$")));
static ARTICLE_ANSWER: LazyLock<Regex> =
    LazyLock::new(|| compile(&format!(r"(?iu)^(a|an|the)(?:{WS_CLASS}+|$)")));
static INFINITIVE_ANSWER: LazyLock<Regex> =
    LazyLock::new(|| compile(&format!(r"(?iu)^(to)(?:{WS_CLASS}+|$)")));
static POSSESSIVE_INFLECTION: LazyLock<Regex> = LazyLock::new(|| compile(r"^[a-z]+(?:'s|s')$"));

fn is_vowel(c: char) -> bool {
    matches!(c, 'a' | 'e' | 'i' | 'o' | 'u')
}

fn irregular_forms(word: &str) -> Option<&'static [&'static str]> {
    Some(match word {
        "be" => &["am", "is", "are", "was", "were", "been", "being"],
        "go" => &["goes", "went", "gone", "going"],
        "do" => &["does", "did", "done", "doing"],
        "have" => &["has", "had", "having"],
        "take" => &["takes", "took", "taken", "taking"],
        "buy" => &["buys", "bought", "buying"],
        "bring" => &["brings", "brought", "bringing"],
        "come" => &["comes", "came", "coming"],
        "see" => &["sees", "saw", "seen", "seeing"],
        "make" => &["makes", "made", "making"],
        "say" => &["says", "said", "saying"],
        "tell" => &["tells", "told", "telling"],
        "get" => &["gets", "got", "gotten", "getting"],
        "give" => &["gives", "gave", "given", "giving"],
        "find" => &["finds", "found", "finding"],
        "think" => &["thinks", "thought", "thinking"],
        "know" => &["knows", "knew", "known", "knowing"],
        "write" => &["writes", "wrote", "written", "writing"],
        "read" => &["reads", "read", "reading"],
        "run" => &["runs", "ran", "run", "running"],
        "eat" => &["eats", "ate", "eaten", "eating"],
        "drink" => &["drinks", "drank", "drunk", "drinking"],
        "speak" => &["speaks", "spoke", "spoken", "speaking"],
        "teach" => &["teaches", "taught", "teaching"],
        "learn" => &["learns", "learnt", "learned", "learning"],
        "leave" => &["leaves", "left", "leaving"],
        "feel" => &["feels", "felt", "feeling"],
        "keep" => &["keeps", "kept", "keeping"],
        "sleep" => &["sleeps", "slept", "sleeping"],
        "sell" => &["sells", "sold", "selling"],
        "send" => &["sends", "sent", "sending"],
        "pay" => &["pays", "paid", "paying"],
        "meet" => &["meets", "met", "meeting"],
        "put" => &["puts", "put", "putting"],
        "cut" => &["cuts", "cut", "cutting"],
        "win" => &["wins", "won", "winning"],
        "lose" => &["loses", "lost", "losing"],
        "choose" => &["chooses", "chose", "chosen", "choosing"],
        "begin" => &["begins", "began", "begun", "beginning"],
        "become" => &["becomes", "became", "become", "becoming"],
        "understand" => &["understands", "understood", "understanding"],
        "show" => &["shows", "showed", "shown", "showing"],
        "hold" => &["holds", "held", "holding"],
        "build" => &["builds", "built", "building"],
        "break" => &["breaks", "broke", "broken", "breaking"],
        "drive" => &["drives", "drove", "driven", "driving"],
        "ride" => &["rides", "rode", "ridden", "riding"],
        "fly" => &["flies", "flew", "flown", "flying"],
        "swim" => &["swims", "swam", "swum", "swimming"],
        "sing" => &["sings", "sang", "sung", "singing"],
        "stand" => &["stands", "stood", "standing"],
        "sit" => &["sits", "sat", "sitting"],
        "prefer" => &["prefers", "preferred", "preferring"],
        "child" => &["children"],
        "person" => &["people"],
        "man" => &["men"],
        "woman" => &["women"],
        "mouse" => &["mice"],
        "goose" => &["geese"],
        "tooth" => &["teeth"],
        "foot" => &["feet"],
        _ => return None,
    })
}

fn generate_single_word_forms(word: &str) -> HashSet<String> {
    let normalized = normalize_match_text(word);
    let mut forms = HashSet::from([normalized.clone()]);
    if normalized.is_empty() || !normalized.bytes().all(|b| b.is_ascii_lowercase()) {
        return forms;
    }
    if let Some(irregular) = irregular_forms(&normalized) {
        forms.extend(irregular.iter().map(|form| form.to_string()));
        return forms;
    }
    let last = normalized.chars().last().unwrap_or(' ');
    let before_last = normalized.chars().rev().nth(1);
    let y_after_consonant = last == 'y' && before_last.is_some_and(|c| !is_vowel(c));
    let stem = |cut: usize| &normalized[..normalized.len() - cut];

    if y_after_consonant {
        forms.insert(format!("{}ies", stem(1)));
    } else if matches!(last, 's' | 'x' | 'z')
        || normalized.ends_with("ch")
        || normalized.ends_with("sh")
        || last == 'o'
    {
        forms.insert(format!("{normalized}es"));
    } else {
        forms.insert(format!("{normalized}s"));
    }
    if last == 'e' {
        forms.insert(format!("{normalized}d"));
    } else if y_after_consonant {
        forms.insert(format!("{}ied", stem(1)));
    } else {
        forms.insert(format!("{normalized}ed"));
    }
    if normalized.ends_with("ie") {
        forms.insert(format!("{}ying", stem(2)));
    } else if last == 'e' && !normalized.ends_with("ee") && !normalized.ends_with("ye") {
        forms.insert(format!("{}ing", stem(1)));
    } else {
        forms.insert(format!("{normalized}ing"));
    }
    let letters: Vec<char> = normalized.chars().collect();
    if letters.len() >= 3 {
        let (a, b, c) = (
            letters[letters.len() - 1],
            letters[letters.len() - 2],
            letters[letters.len() - 3],
        );
        if !is_vowel(a) && !matches!(a, 'w' | 'x' | 'y') && is_vowel(b) && !is_vowel(c) {
            forms.insert(format!("{normalized}{a}ed"));
            forms.insert(format!("{normalized}{a}ing"));
        }
    }
    forms
}

fn generate_deterministic_inflections(term: &str) -> HashSet<String> {
    let normalized = normalize_match_text(term);
    let mut forms = HashSet::from([normalized.clone()]);
    let words: Vec<&str> = normalized.split(' ').collect();
    let Some(first) = words
        .iter()
        .position(|word| word.bytes().any(|b| b.is_ascii_lowercase()))
    else {
        return forms;
    };
    for form in generate_single_word_forms(words[first]) {
        let mut inflected = words.clone();
        inflected[first] = &form;
        forms.insert(inflected.join(" "));
    }
    forms
}

/// The normalized term plus every explicit inflection that is a deterministic form (or an explicit
/// possessive), and per inflection whether it was rejected.
fn resolve_target_variants(target: &Target) -> (Vec<String>, Vec<bool>) {
    let deterministic = generate_deterministic_inflections(&target.term);
    let term = normalize_match_text(&target.term);
    let mut variants = vec![term.clone()];
    let mut invalid = Vec::new();
    for inflection in target.inflections.iter().flatten() {
        let normalized = normalize_match_text(inflection);
        let stem = if let Some(stem) = normalized.strip_suffix("'s") {
            stem
        } else if normalized.ends_with("s'") {
            &normalized[..normalized.len() - 1]
        } else {
            ""
        };
        let possessive = POSSESSIVE_INFLECTION.is_match(&normalized) && stem == term;
        if deterministic.contains(&normalized) || possessive {
            if !variants.contains(&normalized) {
                variants.push(normalized);
            }
            invalid.push(false);
        } else {
            invalid.push(true);
        }
    }
    (variants, invalid)
}

/// Counts matches of the TypeScript `buildWholeTermPattern` regex over normalized text: alternatives
/// in descending variant length (bare, then single-quoted), each fenced by a lookbehind and a
/// lookahead on `[\p{L}\p{N}_']`, leftmost first and resuming after each match.
fn count_whole_term_occurrences(text: &str, variants: &[String]) -> usize {
    let mut unique_variants: Vec<String> = Vec::new();
    for variant in variants {
        let normalized = normalize_match_text(variant);
        if !normalized.is_empty() && !unique_variants.contains(&normalized) {
            unique_variants.push(normalized);
        }
    }
    unique_variants.sort_by_key(|variant| std::cmp::Reverse(utf16_len(variant)));
    let alternatives: Vec<String> = unique_variants
        .iter()
        .flat_map(|variant| [variant.clone(), format!("'{variant}'")])
        .collect();
    let haystack = normalize_match_text(text);
    let mut count = 0;
    let mut at = 0;
    while at < haystack.len() {
        let behind_ok = haystack[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !char_matches(&BOUNDARY, c));
        let end = behind_ok
            .then(|| {
                alternatives.iter().find_map(|alternative| {
                    let rest = &haystack[at..];
                    let end = at + alternative.len();
                    (rest.starts_with(alternative.as_str())
                        && haystack[end..]
                            .chars()
                            .next()
                            .is_none_or(|c| !char_matches(&BOUNDARY, c)))
                    .then_some(end)
                })
            })
            .flatten();
        match end {
            Some(end) => {
                count += 1;
                at = end;
            }
            None => at += haystack[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    count
}

/// `text.trim().split(/(?<=[.!?])\s+|\r?\n+/u)`, each piece trimmed, empties dropped.
fn split_sentences(text: &str) -> Vec<String> {
    let chars: Vec<char> = js_trim(text).chars().collect();
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at < chars.len() {
        let after_stop = at > 0 && matches!(chars[at - 1], '.' | '!' | '?');
        let end = if after_stop && is_js_ws(chars[at]) {
            Some(chars[at..].iter().take_while(|c| is_js_ws(**c)).count() + at)
        } else {
            let newline_at = match chars[at] {
                '\n' => Some(at),
                '\r' if chars.get(at + 1) == Some(&'\n') => Some(at + 1),
                _ => None,
            };
            newline_at.map(|from| chars[from..].iter().take_while(|c| **c == '\n').count() + from)
        };
        match end {
            Some(end) => {
                pieces.push(chars[start..at].iter().collect::<String>());
                start = end;
                at = end;
            }
            None => at += 1,
        }
    }
    pieces.push(chars[start..].iter().collect::<String>());
    pieces
        .iter()
        .map(|piece| js_trim(piece).to_string())
        .filter(|piece| !piece.is_empty())
        .collect()
}

/// `match(/[\p{L}\p{N}]+(?:['’][\p{L}\p{N}]+)*/gu)`.
fn word_tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let is_word = |c: char| char_matches(&LETTER_OR_NUMBER, c);
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        if !is_word(chars[at]) {
            at += 1;
            continue;
        }
        let begin = at;
        while at < chars.len() && is_word(chars[at]) {
            at += 1;
        }
        while at + 1 < chars.len()
            && matches!(chars[at], '\'' | '\u{2019}')
            && is_word(chars[at + 1])
        {
            at += 1;
            while at < chars.len() && is_word(chars[at]) {
                at += 1;
            }
        }
        tokens.push(chars[begin..at].iter().collect());
    }
    tokens
}

fn language_issue(story: &str) -> (Option<Issue>, Option<Issue>) {
    let tokens = word_tokens(&normalize_match_text(story));
    let english = tokens
        .iter()
        .filter(|t| ENGLISH_FUNCTION_WORDS.contains(&t.as_str()))
        .count();
    let vietnamese = tokens
        .iter()
        .filter(|t| VIETNAMESE_FUNCTION_WORDS.contains(&t.as_str()))
        .count();
    let diacritics = story
        .to_lowercase()
        .chars()
        .filter(|c| VIETNAMESE_DIACRITICS.contains(*c))
        .count();
    let clearly_vietnamese =
        tokens.len() >= 4 && diacritics >= 2 && vietnamese >= 1 && english == 0;
    let thai = THAI_LETTER.find_iter(story).count();
    let latin = LATIN_LETTER.find_iter(story).count();
    let clearly_not_english = clearly_vietnamese || (thai >= 8 && thai > latin);
    let uncertain = !clearly_not_english && (english == 0 || (diacritics > 0 && vietnamese > 0));
    if clearly_not_english {
        let message =
            "story has strong Vietnamese or Thai language signals and is not sufficiently English";
        (
            Some(issue(
                "story_language_mismatch",
                path!["draft", "sections"],
                message.to_string(),
            )),
            None,
        )
    } else if uncertain {
        let message = "story language is uncertain from the deterministic lexical heuristic";
        (
            None,
            Some(issue(
                "story_language_uncertain",
                path!["draft", "sections"],
                message.to_string(),
            )),
        )
    } else {
        (None, None)
    }
}

struct FillContext {
    kind: FillKind,
    supplied_phrase: String,
}

#[derive(Clone, Copy, PartialEq)]
enum FillKind {
    Determiner,
    Possessive,
    Infinitive,
}

fn fill_blank_context(prompt: &str, blank_start: usize) -> Option<FillContext> {
    let prefix = &prompt[..blank_start];
    if let Some(captures) = NOUN_PHRASE_PREFIX.captures(prefix) {
        let determiner = captures[1].to_lowercase();
        let phrase = match captures.get(2) {
            Some(adjective) => format!("{determiner} {}", adjective.as_str().to_lowercase()),
            None => determiner,
        };
        return Some(FillContext {
            kind: FillKind::Determiner,
            supplied_phrase: phrase,
        });
    }
    if let Some(captures) = POSSESSIVE_PREFIX.captures(prefix) {
        return Some(FillContext {
            kind: FillKind::Possessive,
            supplied_phrase: format!("{}'s", &captures[1]),
        });
    }
    INFINITIVE_PREFIX
        .captures(prefix)
        .map(|captures| FillContext {
            kind: FillKind::Infinitive,
            supplied_phrase: captures[1].to_lowercase(),
        })
}

fn fill_prefix_issues(draft: &Draft, issues: &mut Vec<Issue>) {
    for (exercise_index, exercise) in draft.exercises.iter().enumerate() {
        let Exercise::Fill {
            prompt,
            accepted_answers,
            ..
        } = exercise
        else {
            continue;
        };
        let contexts: Vec<FillContext> = FILL_BLANK
            .find_iter(prompt)
            .filter_map(|blank| fill_blank_context(prompt, blank.start()))
            .collect();
        if contexts.is_empty() {
            continue;
        }
        let pattern = |kind: FillKind| {
            if kind == FillKind::Infinitive {
                &*INFINITIVE_ANSWER
            } else {
                &*ARTICLE_ANSWER
            }
        };
        for (answer_index, answer) in accepted_answers.iter().enumerate() {
            let normalized = normalize_match_text(answer);
            let Some(context) = contexts
                .iter()
                .find(|candidate| pattern(candidate.kind).is_match(&normalized))
            else {
                continue;
            };
            let Some(matched) = pattern(context.kind).captures(&normalized) else {
                continue;
            };
            let marker = &matched[1];
            let (code, message) = if context.kind == FillKind::Infinitive {
                (
                    "fill_answer_repeats_infinitive_marker",
                    format!(
                        "accepted answer \"{answer}\" starts with infinitive marker \"{marker}\" after the prompt already supplies \"{}\" before the blank; remove the repeated marker so the answer fills only the blank",
                        context.supplied_phrase
                    ),
                )
            } else {
                let noun = if context.kind == FillKind::Possessive {
                    "possessive name"
                } else {
                    "noun phrase"
                };
                (
                    "fill_answer_leading_article",
                    format!(
                        "accepted answer \"{answer}\" starts with article \"{marker}\" after the prompt already supplies {noun} \"{}\" before the blank; remove the leading article so the answer fills only the blank",
                        context.supplied_phrase
                    ),
                )
            };
            issues.push(issue(
                code,
                path![
                    "draft",
                    "exercises",
                    exercise_index,
                    "acceptedAnswers",
                    answer_index
                ],
                message,
            ));
        }
    }
}

fn ambiguous_answer_issues(draft: &Draft, issues: &mut Vec<Issue>) {
    for (exercise_index, exercise) in draft.exercises.iter().enumerate() {
        let (key, values): (&str, Vec<&str>) = match exercise {
            Exercise::Meaning { choices, .. } => {
                ("choices", choices.iter().map(|c| c.text.as_str()).collect())
            }
            Exercise::Fill {
                accepted_answers, ..
            } => (
                "acceptedAnswers",
                accepted_answers.iter().map(String::as_str).collect(),
            ),
            _ => continue,
        };
        let mut seen: HashMap<String, usize> = HashMap::new();
        for (value_index, value) in values.iter().enumerate() {
            let normalized = normalize_match_text(value);
            if let Some(previous) = seen.get(&normalized) {
                issues.push(issue(
                    "ambiguous_answers",
                    path!["draft", "exercises", exercise_index, key, value_index],
                    format!("answer text duplicates answer at index {previous} after case and whitespace normalization"),
                ));
            }
            seen.insert(normalized, value_index);
        }
    }
}

fn binding_text(exercise: &Exercise) -> String {
    match exercise {
        Exercise::Meaning {
            prompt, choices, ..
        } => std::iter::once(prompt.as_str())
            .chain(choices.iter().map(|c| c.text.as_str()))
            .collect::<Vec<_>>()
            .join(" "),
        Exercise::Fill {
            prompt,
            accepted_answers,
            ..
        } => std::iter::once(prompt.as_str())
            .chain(accepted_answers.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        Exercise::Order { prompt, tokens, .. } => std::iter::once(prompt.as_str())
            .chain(tokens.iter().map(|t| t.text.as_str()))
            .collect::<Vec<_>>()
            .join(" "),
        Exercise::Retell { .. } => String::new(),
    }
}

/// `evaluateLessonDraft`: structural issues stop the run, otherwise the content issues and warnings.
pub fn evaluate_lesson_draft(draft: &Value, brief: &Value) -> Evaluation {
    let (draft, brief) = match parse_lesson(draft, brief) {
        Ok(parsed) => parsed,
        Err(issues) => {
            return Evaluation {
                issues,
                warnings: Vec::new(),
            };
        }
    };
    let structural = structural_issues(&draft, &brief);
    if !structural.is_empty() {
        return Evaluation {
            issues: structural,
            warnings: Vec::new(),
        };
    }
    let mut issues = Vec::new();
    let mut warnings = Vec::new();

    let mut variants: HashMap<&str, Vec<String>> = HashMap::new();
    for (index, target) in brief.targets.iter().enumerate() {
        let (target_variants, invalid) = resolve_target_variants(target);
        variants.insert(&target.id, target_variants);
        for (inflection_index, inflection) in target.inflections.iter().flatten().enumerate() {
            if invalid[inflection_index] {
                issues.push(issue(
                    "unverified_inflection",
                    path!["brief", "targets", index, "inflections", inflection_index],
                    format!(
                        "inflection is not a deterministic form of {}: {inflection}",
                        target.term
                    ),
                ));
            }
        }
    }
    let story = draft
        .sections
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let occurrences: Vec<usize> = brief
        .targets
        .iter()
        .map(|t| count_whole_term_occurrences(&story, &variants[t.id.as_str()]))
        .collect();
    let word_count = count_words(&story);
    let max_sentence_words = split_sentences(&story)
        .iter()
        .map(|s| count_words(s))
        .max()
        .unwrap_or(0);
    let mut exposure: HashMap<&str, usize> =
        brief.targets.iter().map(|t| (t.id.as_str(), 0)).collect();

    if draft.scenes.len() as f64 != brief.image_count {
        issues.push(issue(
            "scene_count_mismatch",
            path!["draft", "scenes"],
            format!(
                "draft contains {} scenes but brief requests {}",
                draft.scenes.len(),
                brief.image_count
            ),
        ));
    }
    let mut seen_targets: HashMap<(String, String), usize> = HashMap::new();
    for (index, target) in brief.targets.iter().enumerate() {
        let identity = (
            normalize_match_text(&target.term),
            normalize_match_text(&target.sense),
        );
        if let Some(previous) = seen_targets.get(&identity) {
            issues.push(issue(
                "duplicate_target",
                path!["brief", "targets", index],
                format!("target duplicates brief target at index {previous} after term and sense normalization"),
            ));
        }
        seen_targets.insert(identity, index);
    }
    let mut seen_keywords: HashMap<String, usize> = HashMap::new();
    for (index, keyword) in brief.keywords.iter().flatten().enumerate() {
        let normalized = normalize_match_text(keyword);
        if let Some(previous) = seen_keywords.get(&normalized) {
            issues.push(issue(
                "duplicate_keyword",
                path!["brief", "keywords", index],
                format!("keyword duplicates brief keyword at index {previous}"),
            ));
        }
        seen_keywords.insert(normalized, index);
    }
    ambiguous_answer_issues(&draft, &mut issues);
    fill_prefix_issues(&draft, &mut issues);

    let targets_by_id: HashMap<&str, &Target> =
        brief.targets.iter().map(|t| (t.id.as_str(), t)).collect();
    for (exercise_index, exercise) in draft.exercises.iter().enumerate() {
        if matches!(exercise, Exercise::Meaning { .. }) && exercise.target_ids().len() != 1 {
            issues.push(issue(
                "meaning_target_ambiguous",
                path!["draft", "exercises", exercise_index, "targetIds"],
                "meaning exercises must identify exactly one target because choices have no per-target mapping".to_string(),
            ));
            continue;
        }
        let unique_targets: Vec<&String> = {
            let mut seen = HashSet::new();
            exercise
                .target_ids()
                .iter()
                .filter(|id| seen.insert(id.as_str()))
                .collect()
        };
        if matches!(exercise, Exercise::Retell { .. }) {
            for id in unique_targets {
                if let Some(count) = exposure.get_mut(id.as_str()) {
                    *count += 1;
                }
            }
            continue;
        }
        let text = binding_text(exercise);
        for id in unique_targets {
            let Some(target) = targets_by_id.get(id.as_str()) else {
                continue;
            };
            if count_whole_term_occurrences(&text, &variants[id.as_str()]) < 1 {
                issues.push(issue(
                    "exercise_target_missing",
                    path!["draft", "exercises", exercise_index, "targetIds"],
                    format!("exercise does not contain the claimed target in its prompt or answer content: {}", target.term),
                ));
                continue;
            }
            if let Some(count) = exposure.get_mut(id.as_str()) {
                *count += 1;
            }
        }
    }

    for (index, target) in brief.targets.iter().enumerate() {
        if occurrences[index] < 1 {
            issues.push(issue(
                "target_story_missing",
                path!["brief", "targets", index, "term"],
                format!(
                    "target does not occur as a whole English term in the story: {}",
                    target.term
                ),
            ));
        }
    }
    for (section_index, section) in draft.sections.iter().enumerate() {
        for (target_index, id) in section.target_ids.iter().enumerate() {
            let Some(target) = targets_by_id.get(id.as_str()) else {
                continue;
            };
            if count_whole_term_occurrences(&section.text, &variants[id.as_str()]) < 1 {
                issues.push(issue(
                    "section_target_missing",
                    path![
                        "draft",
                        "sections",
                        section_index,
                        "targetIds",
                        target_index
                    ],
                    format!(
                        "section claims target without an exact occurrence: {}",
                        target.term
                    ),
                ));
            }
        }
    }
    for (index, target) in brief.targets.iter().enumerate() {
        if exposure[target.id.as_str()] < 2 {
            issues.push(issue(
                "practice_coverage_missing",
                path!["brief", "targets", index, "id"],
                format!(
                    "target needs at least two practice exercise exposures: {}",
                    target.id
                ),
            ));
        }
    }
    let present: HashSet<&str> = draft.exercises.iter().map(Exercise::kind).collect();
    for kind in ["meaning", "fill", "order", "retell"] {
        if !present.contains(kind) {
            issues.push(issue(
                "exercise_kind_missing",
                path!["draft", "exercises"],
                format!("ready lesson requires an exercise of kind {kind}"),
            ));
        }
    }

    let (language_error, language_warning) = language_issue(&story);
    issues.extend(language_error);
    warnings.extend(language_warning);

    let rubric = rubric(&brief.level, &brief.length);
    let (minimum, maximum) = rubric.words;
    if word_count < minimum || word_count > maximum {
        warnings.push(issue(
            "cefr_length_outside_rubric",
            path!["draft", "sections"],
            format!(
                "story has {word_count} words; {} {} guidance is {minimum}-{maximum}",
                brief.level, brief.length
            ),
        ));
    }
    if max_sentence_words > rubric.max_sentence_words {
        warnings.push(issue(
            "cefr_sentence_length_above_rubric",
            path!["draft", "sections"],
            format!(
                "longest sentence has {max_sentence_words} words; guidance is at most {}",
                rubric.max_sentence_words
            ),
        ));
    }
    let requested = level_index(&brief.level);
    for (index, target) in brief.targets.iter().enumerate() {
        if let Some(known) = curated_target_level(&target.term)
            && level_index(known) > requested
        {
            warnings.push(issue(
                "target_above_requested_level",
                path!["brief", "targets", index, "term"],
                format!(
                    "curated vocabulary evidence places {} at {known}, above requested {}",
                    target.term, brief.level
                ),
            ));
        }
    }
    Evaluation { issues, warnings }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::commands::learning) fn recorded_cases() -> Result<Vec<Value>, String> {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rust/app-cases/learning-contract/cases.jsonl");
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).map_err(|e| e.to_string()))
            .collect()
    }

    fn issues_json(issues: Vec<Issue>) -> Value {
        serde_json::to_value(issues).unwrap_or(Value::Null)
    }

    #[test]
    fn matches_the_recorded_typescript() -> Result<(), String> {
        let cases = recorded_cases()?;
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut failures = Vec::new();
        for case in &cases {
            let name = case["fn"].as_str().unwrap_or("");
            let args = case["args"].as_array().cloned().unwrap_or_default();
            let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
            let actual = match name {
                "is_content_id" => Value::from(is_content_id(arg(0))),
                "is_resource_id" => Value::from(is_resource_id(arg(0))),
                "is_cefr_level" => Value::from(is_cefr_level(arg(0))),
                "lesson_brief" => Value::from(lesson_brief(arg(0))),
                "map_brief" => Value::from(map_brief(arg(0))),
                "lesson_draft" => Value::from(lesson_draft(arg(0))),
                "mindmap_graph" => Value::from(mindmap_graph(arg(0))),
                "exercise" => Value::from(exercise(arg(0))),
                "validate_lesson_draft" => issues_json(validate_lesson_draft(arg(0), arg(1))),
                "validate_mindmap_graph" => issues_json(validate_mindmap_graph(arg(0))),
                "evaluate_lesson_draft" => {
                    let evaluation = evaluate_lesson_draft(arg(0), arg(1));
                    serde_json::json!({
                        "ok": evaluation.ok(),
                        "issues": issues_json(evaluation.issues),
                        "warnings": issues_json(evaluation.warnings),
                    })
                }
                "grade_practice" => continue,
                other => return Err(format!("unknown recorded function {other}")),
            };
            *counts.entry(name.to_string()).or_default() += 1;
            if actual != case["result"] {
                failures.push(format!(
                    "{name} {}\n  expected {}\n  actual   {actual}",
                    case["args"], case["result"]
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {} cases differ:\n{}",
            failures.len(),
            cases.len(),
            failures
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(
            counts.len() >= 11,
            "recorded corpus is missing functions: {counts:?}"
        );
        Ok(())
    }
}
