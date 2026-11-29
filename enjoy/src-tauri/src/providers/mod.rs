//! Page parsers of `src/main/providers/*`. They are pure functions of the scraped HTML;
//! the scraping itself is `commands::views`. `rust/app-cases/providers` holds the pages and
//! the answers the Electron providers gave for them (`scripts/providers-record.mjs`).

pub mod audible;
pub mod ted;
pub mod youtube;

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::path::PathBuf;

    fn cases_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/providers")
    }

    fn to_value<T: serde::Serialize, E: std::fmt::Debug>(result: Result<T, E>) -> Result<Value, E> {
        result.map(|value| serde_json::to_value(value).unwrap())
    }

    #[test]
    fn parsers_answer_what_the_electron_providers_answered() {
        let cases: Vec<Value> =
            serde_json::from_slice(&std::fs::read(cases_dir().join("cases.json")).unwrap())
                .unwrap();
        assert!(cases.len() > 20);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let html = std::fs::read_to_string(
                cases_dir().join(format!("fixtures/{}.html", case["page"].as_str().unwrap())),
            )
            .unwrap();
            let after_click = case["afterClick"].as_str().map(|page| {
                std::fs::read_to_string(cases_dir().join(format!("fixtures/{page}.html"))).unwrap()
            });
            let args = case["args"].as_array().unwrap();
            let mut urls = Vec::new();
            let actual: Result<Value, String> = match case["method"].as_str().unwrap() {
                "categories" => {
                    urls.push(audible::categories_url());
                    to_value(audible::extract_categories(&html))
                }
                "bestsellers" => {
                    let (url, page) = audible::bestsellers_url(args.first().unwrap_or(&json!({})));
                    urls.push(url);
                    to_value(audible::bestsellers(&html, page))
                }
                "talks" => {
                    urls.push(ted::TALKS_URL.into());
                    Ok(ted::extract_talks(&html))
                }
                "ideas" => {
                    urls.push(ted::IDEAS_URL.into());
                    to_value(ted::extract_ideas(&html))
                }
                "downloadTalk" => {
                    let url = args[0].as_str().unwrap();
                    if ted::is_talk_url(url) {
                        urls.push(url.into());
                        to_value(ted::extract_talk_links(
                            after_click.as_deref().unwrap_or(&html),
                        ))
                    } else {
                        Ok(Value::Null)
                    }
                }
                "videos" => {
                    urls.push(youtube::videos_url(args[0].as_str().unwrap()));
                    to_value(Ok::<_, String>(youtube::extract_channel(&html)))
                }
                other => panic!("{name}: unknown method {other}"),
            };
            let recorded: Vec<&str> = case["urls"]
                .as_array()
                .unwrap()
                .iter()
                .map(|url| url.as_str().unwrap())
                .collect();
            assert_eq!(urls, recorded, "{name}: requested URLs");
            match case.get("error") {
                Some(_) => assert!(actual.is_err(), "{name}: expected an error"),
                None => assert_eq!(actual.unwrap(), case["result"], "{name}"),
            }
        }
    }
}
