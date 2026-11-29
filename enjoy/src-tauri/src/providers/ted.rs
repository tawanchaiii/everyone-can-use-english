//! `src/main/providers/ted-provider.ts`: the parsing of the TED talks page, the TED
//! Ideas front page and a talk page's download links.

use regex::Regex;
use scraper::{Html, Selector};
use serde::Serialize;
use serde_json::Value;

pub const TALKS_URL: &str = "https://ted.com/talks";
pub const IDEAS_URL: &str = "https://ideas.ted.com";

#[derive(Debug, Serialize, PartialEq)]
pub struct Idea {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    pub title: String,
    pub description: String,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct TalkLinks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<String>,
}

pub fn selector(css: &str) -> Result<Selector, String> {
    Selector::parse(css).map_err(|error| format!("bad selector {css}: {error}"))
}

/// `cheerio(...).text()`: the text of every match, joined.
pub fn text_of(root: scraper::ElementRef<'_>, css: &Selector) -> String {
    root.select(css).flat_map(|el| el.text()).collect()
}

pub fn attr_of(root: scraper::ElementRef<'_>, css: &Selector, name: &str) -> Option<String> {
    root.select(css)
        .next()
        .and_then(|el| el.value().attr(name))
        .map(str::to_string)
}

/// `extractTalks`: `props.pageProps.talks` of the page's `__NEXT_DATA__`. `Value::Null`
/// stands for JavaScript's `undefined`; any failure answers an empty list.
pub fn extract_talks(html: &str) -> Value {
    let empty = || Value::Array(Vec::new());
    if html.is_empty() {
        return empty();
    }
    let Ok(css) = selector("#__NEXT_DATA__") else {
        return empty();
    };
    let doc = Html::parse_document(html);
    let json = text_of(doc.root_element(), &css);
    let Ok(data) = serde_json::from_str::<Value>(&json) else {
        return empty();
    };
    // Reading a key of null or undefined throws in JavaScript; of anything else gives undefined.
    fn step<'a>(value: Option<&'a Value>, key: &str) -> Option<Option<&'a Value>> {
        match value {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.get(key)),
        }
    }
    let talks = step(Some(&data), "props")
        .and_then(|props| step(props, "pageProps"))
        .and_then(|page| step(page, "talks"));
    match talks {
        None => empty(),
        Some(talks) => talks.cloned().unwrap_or(Value::Null),
    }
}

/// `extractIdeas`
pub fn extract_ideas(html: &str) -> Result<Vec<Idea>, String> {
    if html.is_empty() {
        return Ok(Vec::new());
    }
    let (post, link, img, heading, paragraph) = (
        selector(".post.block")?,
        selector("a.block-post-link")?,
        selector("img")?,
        selector("h2.block-entry-title")?,
        selector("p")?,
    );
    let doc = Html::parse_document(html);
    Ok(doc
        .select(&post)
        .filter_map(|el| {
            Some(Idea {
                url: attr_of(el, &link, "href").filter(|url| !url.is_empty())?,
                cover: attr_of(el, &img, "src"),
                title: text_of(el, &heading),
                description: text_of(el, &paragraph),
            })
        })
        .collect())
}

/// `downloadTalk`'s URL check. JavaScript's `match` is not anchored, and neither is this.
pub fn is_talk_url(url: &str) -> bool {
    Regex::new(r"https://(www\.)?ted.com/talks/\S+").is_ok_and(|talk| talk.is_match(url))
}

/// The links in the page after the download button was clicked: the closest `<a>` of the
/// headphones icon and of the video icon.
pub fn extract_talk_links(html: &str) -> Result<TalkLinks, String> {
    let doc = Html::parse_document(html);
    let closest_href = |icon: &str| -> Result<Option<String>, String> {
        let icon = selector(icon)?;
        fn closest(el: scraper::ElementRef<'_>) -> Option<scraper::ElementRef<'_>> {
            std::iter::once(el)
                .chain(el.ancestors().filter_map(scraper::ElementRef::wrap))
                .find(|el| el.value().name() == "a")
        }
        Ok(doc
            .select(&icon)
            .find_map(closest)
            .and_then(|a| a.value().attr("href"))
            .map(str::to_string))
    };
    Ok(TalkLinks {
        audio: closest_href(".icon-headphones")?,
        video: closest_href(".icon-video")?,
    })
}
