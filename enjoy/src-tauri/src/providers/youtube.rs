//! `src/main/providers/youtube-video-parser.ts`: the videos of a channel's `/videos` page,
//! read from the `ytInitialData` object the page embeds.

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};
use std::sync::LazyLock;

#[derive(Debug, Serialize, PartialEq)]
pub struct Video {
    pub title: String,
    pub thumbnail: String,
    #[serde(rename = "videoId")]
    pub video_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Channel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub videos: Vec<Video>,
}

static SCRIPT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?is)<script\b[^>]*>(.*?)</script>").ok());
static ASSIGNMENT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?:var\s+|let\s+|const\s+)?ytInitialData\s*=\s*").ok());

/// The first balanced `{...}` at or after `from`, skipping braces inside strings. The
/// delimiters are ASCII, so byte offsets stay on character boundaries.
fn read_json_object(source: &str, from: usize) -> Option<&str> {
    let bytes = source.as_bytes();
    let start = from + source[from..].find('{')?;
    let (mut depth, mut escaped, mut in_string) = (0usize, false, false);
    for (index, &byte) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else if byte == b'"' {
            in_string = true;
        } else if byte == b'{' {
            depth += 1;
        } else if byte == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(&source[start..=index]);
            }
        }
    }
    None
}

fn read_initial_data(html: &str) -> Option<Value> {
    let (Some(scripts), Some(assignments)) = (&*SCRIPT, &*ASSIGNMENT) else {
        return None;
    };
    for script in scripts.captures_iter(html) {
        let script = script.get(1).map_or("", |m| m.as_str());
        for assignment in assignments.find_iter(script) {
            let Some(json) = read_json_object(script, assignment.end()) else {
                continue;
            };
            if let Ok(value) = serde_json::from_str(json) {
                return Some(value);
            }
        }
    }
    None
}

fn text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.trim().to_string()),
        Value::Object(map) => {
            if let Some(Value::String(content)) = map.get("content") {
                return Some(content.trim().to_string());
            }
            if let Some(Value::String(simple)) = map.get("simpleText") {
                return Some(simple.trim().to_string());
            }
            let runs = map.get("runs")?.as_array()?;
            let joined: String = runs
                .iter()
                .filter_map(|run| run.get("text").and_then(Value::as_str))
                .collect();
            let joined = joined.trim();
            (!joined.is_empty()).then(|| joined.to_string())
        }
        _ => None,
    }
}

/// JavaScript truthiness of a read string: empty counts as missing.
fn present(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.is_empty())
}

fn thumbnail(value: Option<&Value>) -> Option<String> {
    let map = value?.as_object()?;
    let list = ["thumbnails", "sources"]
        .iter()
        .find_map(|key| map.get(*key).filter(|list| list.is_array()))?;
    list.as_array()?
        .iter()
        .rev()
        .filter_map(|item| item.get("url")?.as_str())
        .map(str::trim)
        .find(|url| !url.is_empty())
        .map(str::to_string)
}

fn lockup_duration(lockup: &Map<String, Value>) -> Option<String> {
    let thumbnail = lockup.get("contentImage")?.get("thumbnailViewModel")?;
    for overlay in thumbnail.get("overlays")?.as_array()? {
        let Some(badges) = overlay
            .get("thumbnailBottomOverlayViewModel")
            .and_then(|bottom| bottom.get("badges"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for badge in badges {
            let Some(model) = badge.get("thumbnailBadgeViewModel") else {
                continue;
            };
            if let Some(duration) = present(text(model.get("text"))) {
                return Some(duration);
            }
        }
    }
    None
}

fn video_contents(data: &Value) -> &[Value] {
    let tabs = data
        .get("contents")
        .and_then(|contents| contents.get("twoColumnBrowseResultsRenderer"))
        .and_then(|results| results.get("tabs"))
        .and_then(Value::as_array);
    for tab in tabs.into_iter().flatten() {
        let grid = tab
            .get("tabRenderer")
            .and_then(|renderer| renderer.get("content"))
            .and_then(|content| content.get("richGridRenderer"));
        if let Some(Value::Array(contents)) = grid.and_then(|grid| grid.get("contents")) {
            return contents;
        }
    }
    &[]
}

fn read_video(item: &Value) -> Option<Video> {
    let content = item.get("richItemRenderer")?.get("content")?;
    if let Some(Value::Object(lockup)) = content.get("lockupViewModel") {
        if lockup.get("contentType").and_then(Value::as_str) != Some("LOCKUP_CONTENT_TYPE_VIDEO") {
            return None;
        }
        let video_id = lockup.get("contentId").and_then(Value::as_str)?.trim();
        let title = present(text(
            lockup
                .get("metadata")
                .and_then(|metadata| metadata.get("lockupMetadataViewModel"))
                .and_then(|model| model.get("title")),
        ))?;
        let thumbnail = thumbnail(
            lockup
                .get("contentImage")
                .and_then(|image| image.get("thumbnailViewModel"))
                .and_then(|model| model.get("image")),
        )?;
        if video_id.is_empty() {
            return None;
        }
        return Some(Video {
            title,
            thumbnail,
            video_id: video_id.into(),
            duration: lockup_duration(lockup),
        });
    }
    let renderer = content.get("videoRenderer")?.as_object()?;
    let video_id = renderer.get("videoId").and_then(Value::as_str)?.trim();
    let title = present(text(renderer.get("title")))?;
    let thumbnail = thumbnail(renderer.get("thumbnail"))?;
    if video_id.is_empty() {
        return None;
    }
    Some(Video {
        title,
        thumbnail,
        video_id: video_id.into(),
        duration: present(text(renderer.get("lengthText"))),
    })
}

/// `extractYoutubeChannel`
pub fn extract_channel(html: &str) -> Channel {
    let Some(data) = read_initial_data(html) else {
        return Channel::default();
    };
    let name = data
        .get("metadata")
        .and_then(|metadata| metadata.get("channelMetadataRenderer"))
        .and_then(|renderer| renderer.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    Channel {
        name,
        videos: video_contents(&data)
            .iter()
            .filter_map(read_video)
            .collect(),
    }
}

/// The page `videos(channel)` scrapes.
pub fn videos_url(channel: &str) -> String {
    format!("https://www.youtube.com/{channel}/videos")
}
