//! `src/main/providers/audible-provider.ts`: the Audible best-sellers page.

use super::ted::{attr_of, selector, text_of};
use scraper::Html;
use serde::Serialize;
use serde_json::Value;
use url::Url;

const BASE_URL: &str = "https://www.audible.com";

#[derive(Debug, Serialize, PartialEq)]
pub struct Category {
    /// `parseInt` of the id, `NaN` (JSON `null`) when it has no leading digits.
    pub id: Option<i64>,
    pub label: String,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Book {
    pub title: String,
    pub subtitle: String,
    pub author: String,
    pub narrator: String,
    pub language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample: Option<String>,
    pub url: String,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Bestsellers {
    pub books: Vec<Book>,
    pub page: i64,
    #[serde(rename = "nextPage", skip_serializing_if = "Option::is_none")]
    pub next_page: Option<i64>,
}

/// JavaScript `parseInt(text)` for base 10.
fn parse_int(text: &str) -> Option<i64> {
    let text = text.trim_start();
    let digits_start = usize::from(text.starts_with(['+', '-']));
    let digits = text[digits_start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .count();
    text[..digits_start + digits].parse().ok()
}

pub fn categories_url() -> String {
    format!("{BASE_URL}/adblbestsellers")
}

/// `bestsellers` defaults: no category, page 1, 20 per page. JavaScript interpolates the
/// category as given, so a number or string works and `undefined` becomes empty.
pub fn bestsellers_url(params: &Value) -> (String, i64) {
    let page = params.get("page").and_then(Value::as_i64).unwrap_or(1);
    let size = params.get("pageSize").and_then(Value::as_i64).unwrap_or(20);
    let category = match params.get("category") {
        Some(Value::String(category)) => category.clone(),
        Some(Value::Number(category)) => category.to_string(),
        _ => String::new(),
    };
    (
        format!("{BASE_URL}/adblbestsellers?searchCategory={category}&page={page}&pageSize={size}"),
        page,
    )
}

/// `extractCategories`
pub fn extract_categories(html: &str) -> Result<Vec<Category>, String> {
    if html.is_empty() {
        return Ok(Vec::new());
    }
    let link = selector(".leftSlot a.refinementFormLink")?;
    let doc = Html::parse_document(html);
    Ok(doc
        .select(&link)
        .filter_map(|el| {
            let href = el.value().attr("href").unwrap_or_default();
            let query = href.rsplit('?').next().unwrap_or_default();
            let id = url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "searchCategory")
                .map(|(_, value)| value.into_owned())
                .filter(|id| !id.is_empty())?;
            let label = el.text().collect::<String>().trim().to_string();
            (!label.is_empty()).then(|| Category {
                id: parse_int(&id),
                label,
            })
        })
        .collect())
}

/// `extractAudios`: the books and whether a next page exists. An `href` that is not a URL
/// fails the whole page, as `new URL` throws in the original.
pub fn extract_audios(html: &str) -> Result<(Vec<Book>, bool), String> {
    if html.is_empty() {
        return Ok((Vec::new(), false));
    }
    let item = selector("li.bc-list-item.productListItem")?;
    let img = selector("img")?;
    let heading = selector("h3.bc-heading a.bc-link")?;
    let subtitle = selector(".subtitle")?;
    let author = selector(".authorLabel a.bc-link")?;
    let narrator = selector(".narratorLabel a.bc-link")?;
    let language = selector(".languageLabel")?;
    let sample = selector("button[data-mp3]")?;
    let next = selector(".nextButton a")?;
    let base = Url::parse(BASE_URL).map_err(|error| error.to_string())?;
    let doc = Html::parse_document(html);

    let mut books = Vec::new();
    for el in doc.select(&item) {
        let href = attr_of(el, &heading, "href").unwrap_or_default();
        let path = base
            .join(&href)
            .map_err(|_| "Invalid URL".to_string())?
            .path()
            .to_string();
        books.push(Book {
            title: text_of(el, &heading).trim().into(),
            subtitle: text_of(el, &subtitle).trim().into(),
            author: text_of(el, &author).trim().into(),
            narrator: text_of(el, &narrator),
            language: text_of(el, &language)
                .rsplit(':')
                .next()
                .unwrap_or_default()
                .trim()
                .into(),
            cover: attr_of(el, &img, "src"),
            sample: attr_of(el, &sample, "data-mp3"),
            url: format!("{BASE_URL}{path}"),
        });
    }
    let has_next = attr_of(doc.root_element(), &next, "aria-disabled").as_deref() != Some("true");
    Ok((books, has_next))
}

/// `bestsellers` after the page was scraped.
pub fn bestsellers(html: &str, page: i64) -> Result<Bestsellers, String> {
    let (books, has_next) = extract_audios(html)?;
    Ok(Bestsellers {
        books,
        page,
        next_page: has_next.then_some(page + 1),
    })
}
