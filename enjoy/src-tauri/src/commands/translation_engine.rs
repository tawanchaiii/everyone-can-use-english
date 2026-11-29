//! `translationEngine` namespace (`src/main/translation-engine.ts` and
//! `src/commands/machine-translate.command.ts`): a dedicated MT model (Hy-MT3 on
//! rapid-mlx) behind an OpenAI-compatible `/chat/completions`, called from the main
//! process because local servers reject browser CORS.

use crate::backend::Backend;
use crate::http;
use crate::ipc::{IpcResult, json};
use serde_json::{Value, json};

const CHANNEL: &str = "translation-engine-translate";
const DEFAULT_BASE_URL: &str = "http://localhost:15000/v1";
const DEFAULT_MODEL: &str = "netprojects/Hy-MT3-1.8B-MLX-8bit";
const TEMPERATURE: f64 = 0.7;
// shortcut: no SDK-style retries (the OpenAI client retries 5xx and socket errors twice); add them if the server proves flaky.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

#[derive(Debug, PartialEq)]
pub struct Engine {
    pub enabled: bool,
    pub base_url: String,
    pub model: String,
}

/// `resolveTranslationEngine`: saved fields over the defaults.
pub fn resolve_engine(saved: &Value) -> Engine {
    let text = |field: &str, default: &str| {
        saved
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    };
    Engine {
        enabled: saved
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        base_url: text("baseUrl", DEFAULT_BASE_URL),
        model: text("model", DEFAULT_MODEL),
    }
}

/// `englishLanguageName`. shortcut: a fixed table of the common ISO 639-1 codes instead of
/// `Intl.DisplayNames`; an unknown code stays as the code, which Electron does for an unknown tag too.
pub fn english_language_name(code: &str) -> String {
    let base = code.split('-').next().unwrap_or(code);
    let name = match base.to_lowercase().as_str() {
        "ar" => "Arabic",
        "bn" => "Bengali",
        "cs" => "Czech",
        "da" => "Danish",
        "de" => "German",
        "el" => "Greek",
        "en" => "English",
        "es" => "Spanish",
        "fa" => "Persian",
        "fi" => "Finnish",
        "fr" => "French",
        "he" => "Hebrew",
        "hi" => "Hindi",
        "hu" => "Hungarian",
        "id" => "Indonesian",
        "it" => "Italian",
        "ja" => "Japanese",
        "km" => "Khmer",
        "ko" => "Korean",
        "lo" => "Lao",
        "ms" => "Malay",
        "my" => "Burmese",
        "nl" => "Dutch",
        "no" | "nb" => "Norwegian",
        "pl" => "Polish",
        "pt" => "Portuguese",
        "ro" => "Romanian",
        "ru" => "Russian",
        "sv" => "Swedish",
        "th" => "Thai",
        "tl" | "fil" => "Filipino",
        "tr" => "Turkish",
        "uk" => "Ukrainian",
        "ur" => "Urdu",
        "vi" => "Vietnamese",
        "zh" => "Chinese",
        _ => return base.to_string(),
    };
    name.to_string()
}

/// The Hy-MT3 model-card template; the model has no system prompt.
pub fn prompt(text: &str, target_language: &str) -> String {
    format!(
        "Translate the following text into {target_language}. Note that you should only output the translated result without any additional explanation:\n\n{text}"
    )
}

pub async fn handle(_backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if channel != CHANNEL {
        return None;
    }
    let (Some(text), Some(native)) = (
        args.first().and_then(Value::as_str),
        args.get(1).and_then(Value::as_str),
    ) else {
        return Some(Err("invalid_translation_request".into()));
    };
    let engine = resolve_engine(args.get(2).unwrap_or(&Value::Null));
    let lower = engine.base_url.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Some(Err("invalid_translation_engine_url".into()));
    }
    Some(translate(text, native, &engine).await.and_then(json))
}

/// `machineTranslateCommand` through the keyless "lmstudio" chat client.
pub async fn translate(
    text: &str,
    native_language: &str,
    engine: &Engine,
) -> Result<String, String> {
    if text.trim().is_empty() {
        return Err("Text is required".into());
    }
    let url = http::guard(&format!(
        "{}/chat/completions",
        engine.base_url.trim().trim_end_matches('/')
    ))?;
    let body = json!({
        "model": engine.model,
        "messages": [{ "role": "user", "content": prompt(text, &english_language_name(native_language)) }],
        "temperature": TEMPERATURE,
        "stream": false,
    });
    let response = http::client()?
        .post(url)
        .timeout(REQUEST_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            if http::is_connection_refused(&error) {
                // A code the renderer turns into "start the server"; Electron showed the raw error.
                "translation_engine_unavailable".to_string()
            } else {
                format!("Connection error: {error}")
            }
        })?;
    let status = response.status();
    let payload: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let detail = payload
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("(no body)");
        return Err(format!("{} {detail}", status.as_u16()));
    }
    let choice = payload.pointer("/choices/0").unwrap_or(&Value::Null);
    if let Some(issue) = response_issue(choice) {
        return Err(format!("AI response was incomplete or refused ({issue})"));
    }
    let content = match choice.pointer("/message/content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let content = content.trim();
    if content.is_empty() {
        return Err("AI returned an empty response".into());
    }
    Ok(content.to_string())
}

/// `getChatModelResponseIssue` for a chat-completions choice.
fn response_issue(choice: &Value) -> Option<String> {
    const UNSUCCESSFUL: [&str; 21] = [
        "length",
        "max_tokens",
        "max_output_tokens",
        "content_filter",
        "incomplete",
        "cancelled",
        "canceled",
        "refusal",
        "error",
        "empty",
        "safety",
        "recitation",
        "other",
        "blocklist",
        "prohibited_content",
        "spii",
        "malformed_function_call",
        "image_safety",
        "unexpected_tool_call",
        "no_image",
        "image_prohibited_content",
    ];
    if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str)
        && UNSUCCESSFUL.contains(&reason.to_lowercase().as_str())
    {
        return Some(format!("finish_reason:{reason}"));
    }
    let refusal = choice.pointer("/message/refusal").and_then(Value::as_str);
    refusal
        .is_some_and(|text| !text.trim().is_empty())
        .then(|| "refusal".to_string())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use crate::http::test_http::{MockServer, Reply};

    fn engine(base_url: String) -> Engine {
        Engine {
            enabled: true,
            base_url,
            model: "fixture-mt".into(),
        }
    }

    fn completion(content: &str, finish: &str) -> Reply {
        Reply::json(
            200,
            json!({
                "id": "fixture", "object": "chat.completion", "created": 0, "model": "fixture-mt",
                "choices": [{ "index": 0, "finish_reason": finish, "message": { "role": "assistant", "content": content } }],
            }),
        )
    }

    #[test]
    fn names_defaults_and_opt_in() {
        assert_eq!(english_language_name("th-TH"), "Thai");
        assert_eq!(english_language_name("vi-VN"), "Vietnamese");
        assert_eq!(english_language_name("xx-YY"), "xx");
        assert_eq!(
            resolve_engine(&Value::Null),
            Engine {
                enabled: false,
                base_url: "http://localhost:15000/v1".into(),
                model: "netprojects/Hy-MT3-1.8B-MLX-8bit".into()
            }
        );
        assert_eq!(
            resolve_engine(&json!({ "enabled": true })).base_url,
            "http://localhost:15000/v1"
        );
    }

    #[tokio::test]
    async fn posts_one_user_message_and_trims_the_answer() {
        let server = MockServer::start(vec![completion("  สวัสดีตอนเช้า  ", "stop")]).await;
        let result = translate("Good morning", "th-TH", &engine(server.base_url("/v1")))
            .await
            .unwrap();
        assert_eq!(result, "สวัสดีตอนเช้า");
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/v1/chat/completions");
        assert_eq!(requests[0].header("authorization"), None);
        let body = requests[0].json();
        assert_eq!(body["model"], "fixture-mt");
        assert_eq!(body["temperature"], 0.7);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "Hy-MT3 has no system prompt");
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(
            messages[0]["content"],
            "Translate the following text into Thai. Note that you should only output the translated result without any additional explanation:\n\nGood morning"
        );
    }

    #[tokio::test]
    async fn rejects_blank_text_and_incomplete_answers() {
        let server = MockServer::start(vec![
            completion("cut off", "length"),
            completion("  ", "stop"),
        ])
        .await;
        let engine = engine(server.base_url("/v1"));
        assert_eq!(
            translate("  ", "th", &engine).await.unwrap_err(),
            "Text is required"
        );
        assert_eq!(
            translate("Hi", "th", &engine).await.unwrap_err(),
            "AI response was incomplete or refused (finish_reason:length)"
        );
        assert_eq!(
            translate("Hi", "th", &engine).await.unwrap_err(),
            "AI returned an empty response"
        );
    }

    #[tokio::test]
    async fn a_refused_connection_says_the_server_is_not_running() {
        let port = crate::http::test_http::closed_port().await;
        let error = translate(
            "Hi",
            "th-TH",
            &engine(format!("http://127.0.0.1:{port}/v1")),
        )
        .await
        .unwrap_err();
        assert_eq!(error, "translation_engine_unavailable");
    }

    #[tokio::test]
    async fn refuses_retired_hosts() {
        let error = translate("Hi", "th", &engine("https://api.enjoy.bot/v1".into()))
            .await
            .unwrap_err();
        assert_eq!(error, "Blocked retired Enjoy host api.enjoy.bot.");
    }
}
