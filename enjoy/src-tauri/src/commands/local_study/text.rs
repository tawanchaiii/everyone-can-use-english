//! The pure half of `src/main/db/local-study-repository.ts`: JS string rules, the retired-host
//! URL policy (`src/lib/network-policy.ts`), story sanitizing and source keys.

use crate::network_policy::is_retired_enjoy_hostname;
use serde_json::{Map, Value};

const BLOCKED_RESOURCE_LABEL: &str = "[Tài nguyên Enjoy chưa có bản local]";

/// JS `String.prototype.trim`: Unicode white space plus the byte order mark.
pub fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// JS truthiness.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// JS `String(value)` for a value that is not null or undefined.
pub fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
        other => other.to_string(),
    }
}

/// `a ?? b`: the first value that is not null or undefined.
fn pick<'a>(input: Option<&'a Value>, current: Option<&'a Value>) -> Option<&'a Value> {
    input
        .filter(|value| !value.is_null())
        .or(current.filter(|value| !value.is_null()))
}

pub fn is_retired_url(value: &str) -> bool {
    url::Url::parse(value)
        .ok()
        .and_then(|parsed| parsed.host_str().map(is_retired_enjoy_hostname))
        .unwrap_or(false)
}

/// Matches of `/https?:\/\/[^\s"'<>()[\]]+/giu` as byte ranges.
fn url_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let starts_with = |at: usize, word: &str| {
        bytes
            .get(at..at + word.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(word.as_bytes()))
    };
    let stops = |c: char| c.is_whitespace() || c == '\u{feff}' || "\"'<>()[]".contains(c);
    let mut spans = Vec::new();
    let mut at = 0;
    while at < text.len() {
        if text.is_char_boundary(at) && starts_with(at, "http") {
            let scheme = if starts_with(at + 4, "s://") {
                Some(at + 8)
            } else if starts_with(at + 4, "://") {
                Some(at + 7)
            } else {
                None
            };
            if let Some(body) = scheme {
                let length: usize = text[body..]
                    .chars()
                    .take_while(|c| !stops(*c))
                    .map(char::len_utf8)
                    .sum();
                if length > 0 {
                    spans.push((at, body + length));
                    at = body + length;
                    continue;
                }
            }
        }
        at += 1;
    }
    spans
}

fn blocked_urls_in(text: &str) -> Vec<String> {
    url_spans(text)
        .into_iter()
        .map(|(from, to)| &text[from..to])
        .filter(|candidate| is_retired_url(candidate))
        .map(str::to_string)
        .collect()
}

fn sanitize_text(text: &str, replacement: &str) -> String {
    let mut out = String::new();
    let mut last = 0;
    for (from, to) in url_spans(text) {
        if is_retired_url(&text[from..to]) {
            out.push_str(&text[last..from]);
            out.push_str(replacement);
            last = to;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// `normalizeExtraction`: null stays null, anything else becomes `{ words, idioms }`.
pub fn normalize_extraction(extraction: Option<&Value>) -> Value {
    let Some(extraction) = extraction.filter(|value| truthy(Some(value))) else {
        return Value::Null;
    };
    let normalize = |key: &str| -> Value {
        let mut seen: Vec<String> = Vec::new();
        if let Some(Value::Array(values)) = extraction.get(key) {
            for value in values {
                let text = trim(&js_string(value)).to_string();
                if !text.is_empty() && !seen.contains(&text) {
                    seen.push(text);
                }
            }
        }
        seen.into_iter().map(Value::String).collect()
    };
    let mut out = Map::new();
    out.insert("words".into(), normalize("words"));
    out.insert("idioms".into(), normalize("idioms"));
    Value::Object(out)
}

/// `normalizeSourceKey`: a parsed URL without fragment and trailing slashes, else the trimmed text.
pub fn source_key(value: &str) -> Option<String> {
    if trim(value).is_empty() {
        return None;
    }
    let Ok(mut parsed) = url::Url::parse(trim(value)) else {
        return Some(trim(value).to_string());
    };
    parsed.set_fragment(None);
    let path = parsed.path();
    if path.len() > 1 {
        let stripped = path.trim_end_matches('/').to_string();
        parsed.set_path(&stripped);
    }
    Some(parsed.to_string())
}

pub struct Sanitized {
    pub title: String,
    pub content: String,
    pub url: String,
    pub html: String,
    pub metadata: Map<String, Value>,
    pub extraction: Value,
    pub extracted: bool,
    pub starred: bool,
    pub provenance: Map<String, Value>,
    pub source_key: Option<String>,
}

fn object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items.iter().map(js_string).collect(),
        _ => Vec::new(),
    }
}

/// `sanitizeStory(input, current)`; `current` is the story as `toStory` returned it.
pub fn sanitize_story(input: &Value, current: Option<&Map<String, Value>>) -> Sanitized {
    let current_value = |key: &str| current.and_then(|c| c.get(key));
    let text =
        |key: &str| pick(input.get(key), current_value(key)).map_or_else(String::new, js_string);
    let url = trim(&text("url")).to_string();
    let retired_source = !url.is_empty() && is_retired_url(&url);
    let content = text("content");
    let html = text("html");
    let mut metadata = object(current_value("metadata"))
        .cloned()
        .unwrap_or_default();
    if let Some(extra) = object(input.get("metadata")) {
        for (key, value) in extra {
            metadata.insert(key.clone(), value.clone());
        }
    }
    let current_provenance = object(current_value("provenance"));
    let input_provenance = object(input.get("provenance"));

    let mut blocked: Vec<String> = Vec::new();
    if retired_source {
        blocked.push(url.clone());
    }
    blocked.extend(blocked_urls_in(&content));
    blocked.extend(blocked_urls_in(&html));
    for value in metadata.values() {
        blocked.extend(blocked_urls_in(&js_string(value)));
    }
    blocked.extend(string_list(
        current_provenance.and_then(|p| p.get("blockedResourceUrls")),
    ));
    blocked.extend(string_list(
        input_provenance.and_then(|p| p.get("blockedResourceUrls")),
    ));
    metadata.retain(|_, value| blocked_urls_in(&js_string(value)).is_empty());

    let provenance_text = |key: &str| {
        input_provenance
            .and_then(|p| p.get(key))
            .filter(|v| truthy(Some(v)))
            .is_some()
            || current_provenance
                .and_then(|p| p.get(key))
                .filter(|v| truthy(Some(v)))
                .is_some()
    };
    let source = [input_provenance, current_provenance]
        .into_iter()
        .flatten()
        .find_map(|p| p.get("source").filter(|v| truthy(Some(v))).cloned())
        .unwrap_or_else(|| {
            (if url.starts_with("file:") {
                "file"
            } else {
                "website"
            })
            .into()
        });

    let mut provenance = current_provenance.cloned().unwrap_or_default();
    for (key, value) in input_provenance.into_iter().flatten() {
        provenance.insert(key.clone(), value.clone());
    }
    provenance.insert("source".into(), source);
    if retired_source && !provenance_text("sourceUrl") {
        provenance.insert("sourceUrl".into(), url.clone().into());
    }
    if !blocked.is_empty() {
        // JS `Array.prototype.sort` orders by UTF-16 code units.
        blocked.sort_by_key(|item| item.encode_utf16().collect::<Vec<_>>());
        blocked.dedup();
        provenance.insert(
            "blockedResourceUrls".into(),
            blocked.into_iter().map(Value::String).collect(),
        );
        let raw = current_provenance
            .and_then(|p| p.get("rawSnapshot"))
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or_else(|| {
                let snapshot_metadata = object(input.get("metadata").filter(|v| truthy(Some(v))))
                    .or_else(|| object(current_value("metadata")))
                    .cloned()
                    .unwrap_or_default();
                let mut snapshot = Map::new();
                snapshot.insert("content".into(), content.clone().into());
                snapshot.insert("html".into(), html.clone().into());
                snapshot.insert("metadata".into(), Value::Object(snapshot_metadata));
                Value::Object(snapshot)
            });
        provenance.insert("rawSnapshot".into(), raw);
    }

    let extraction = match input.get("extraction") {
        None => current_value("extraction")
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or(Value::Null),
        Some(value) => normalize_extraction(Some(value)),
    };
    let flag = |key: &str| {
        truthy(Some(
            pick(input.get(key), current_value(key)).unwrap_or(&Value::Bool(false)),
        ))
    };
    Sanitized {
        title: trim(&text("title")).to_string(),
        content: sanitize_text(&content, BLOCKED_RESOURCE_LABEL),
        source_key: source_key(&url),
        url: if retired_source { String::new() } else { url },
        html: sanitize_text(&html, ""),
        metadata,
        extraction,
        extracted: flag("extracted"),
        starred: flag("starred"),
        provenance,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_urls_like_the_js_pattern() {
        let text = "a HTTPS://x.io/a, (http://y.io/b) <http://z.io> http:// https://";
        let found: Vec<&str> = url_spans(text)
            .into_iter()
            .map(|(from, to)| &text[from..to])
            .collect();
        assert_eq!(found, ["HTTPS://x.io/a,", "http://y.io/b", "http://z.io"]);
    }

    #[test]
    fn retired_hosts_only() {
        assert!(is_retired_url("https://enjoy.bot/x"));
        assert!(is_retired_url("https://CDN.Enjoy.Bot./x"));
        assert!(is_retired_url("https://api.getenjoyapp.com/y"));
        assert!(!is_retired_url("https://notenjoy.bot/x"));
        assert!(!is_retired_url("enjoy.bot"));
    }

    #[test]
    fn source_keys_drop_fragment_and_trailing_slashes() {
        assert_eq!(
            source_key("HTTPS://EXAMPLE.com:443/a/b//#x").as_deref(),
            Some("https://example.com/a/b")
        );
        assert_eq!(
            source_key("https://example.com/?q=1#x").as_deref(),
            Some("https://example.com/?q=1")
        );
        assert_eq!(source_key(" not a url ").as_deref(), Some("not a url"));
        assert_eq!(source_key("   "), None);
    }

    #[test]
    fn sanitize_blocks_retired_resources() {
        let story = sanitize_story(
            &json!({"title": " T ", "content": "x https://enjoy.bot/a y", "url": "https://enjoy.bot/s", "metadata": {"k": "https://enjoy.bot/m", "ok": "v"}}),
            None,
        );
        assert_eq!(story.title, "T");
        assert_eq!(story.url, "");
        assert_eq!(story.content, format!("x {BLOCKED_RESOURCE_LABEL} y"));
        assert_eq!(story.metadata.len(), 1);
        assert_eq!(
            story.provenance["blockedResourceUrls"],
            json!([
                "https://enjoy.bot/a",
                "https://enjoy.bot/m",
                "https://enjoy.bot/s"
            ])
        );
    }
}
