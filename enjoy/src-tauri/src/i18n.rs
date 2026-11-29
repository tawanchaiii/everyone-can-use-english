//! Main-process translations (`src/main/i18n.ts`): the same `src/i18n/*.json`
//! files, i18next dot keys, `{{name}}` interpolation without escaping, English fallback.

use serde_json::Value;
use std::sync::{LazyLock, RwLock};

static RESOURCES: LazyLock<Vec<(&'static str, Value)>> = LazyLock::new(|| {
    [
        ("th", include_str!("../../src/i18n/th.json")),
        ("en", include_str!("../../src/i18n/en.json")),
        ("vi", include_str!("../../src/i18n/vi.json")),
        ("es", include_str!("../../src/i18n/es.json")),
    ]
    .into_iter()
    .map(|(language, text)| (language, serde_json::from_str(text).unwrap_or(Value::Null)))
    .collect()
});

static LANGUAGE: RwLock<&'static str> = RwLock::new("th");

/// `resolveUiLanguage`: a supported language, else Thai.
pub fn resolve_ui_language(language: Option<&str>) -> &'static str {
    ["th", "en", "vi", "es"]
        .into_iter()
        .find(|supported| Some(*supported) == language)
        .unwrap_or("th")
}

/// `i18n(language)`, called after the database connects with the saved language.
pub fn set_language(language: Option<&str>) {
    if let Ok(mut current) = LANGUAGE.write() {
        *current = resolve_ui_language(language);
    }
}

fn lookup<'a>(language: &str, key: &str) -> Option<&'a str> {
    let (_, root) = RESOURCES.iter().find(|(name, _)| *name == language)?;
    key.split('.')
        .try_fold(root, |node, part| node.get(part))?
        .as_str()
}

/// `t(key, vars)`: a missing key returns the key itself, as i18next does.
pub fn t(key: &str, vars: &[(&str, &str)]) -> String {
    render(
        LANGUAGE.read().map(|current| *current).unwrap_or("th"),
        key,
        vars,
    )
}

fn render(language: &str, key: &str, vars: &[(&str, &str)]) -> String {
    let template = lookup(language, key)
        .or_else(|| lookup("en", key))
        .unwrap_or(key);
    // i18next allows spaces inside the braces: `{{ error }}`.
    vars.iter()
        .fold(template.to_string(), |text, (name, value)| {
            text.replace(&format!("{{{{{name}}}}}"), value)
                .replace(&format!("{{{{ {name} }}}}"), value)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_with_fallback_and_interpolation() {
        let english = lookup("en", "models.video.fileNotFound").unwrap_or_default();
        assert!(english.contains("{{file}}"));
        assert_eq!(
            render("en", "models.video.fileNotFound", &[("file", "/x.mp4")]),
            english.replace("{{file}}", "/x.mp4")
        );
        assert_eq!(render("th", "no.such.key", &[]), "no.such.key");
        assert!(lookup("th", "models.video.fileNotFound").is_some());
        assert_eq!(resolve_ui_language(Some("klingon")), "th");
        assert_eq!(resolve_ui_language(Some("en")), "en");
    }
}
