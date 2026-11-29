//! Local TTS (`createLocalServerSpeechProvider` in `src/main/speech/provider.ts`,
//! `src/lib/speech-models.ts`, `src/main/learning/speech-configuration.ts`): any local
//! OpenAI-compatible `POST {baseUrl}/audio/speech`, keyless, default Kokoro on rapid-mlx.
//!
//! The renderer reaches it through `speeches-generate` and `messages-create-speech`, which
//! also write a `speeches` row and the audio file. That row belongs to W2.4 (speeches), so
//! no channel is claimed here: W2.4 calls [`generate`] for the audio bytes. Azure is dropped
//! (ADR-004) and answers `speech_not_configured`; the OpenAI TTS engine is not ported.

use crate::http;
use serde_json::{Value, json};
use std::time::Duration;

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:15002/v1";
pub const MAX_SPEECH_BYTES: usize = 64 * 1024 * 1024;
const MAX_TEXT_CHARACTERS: usize = 4096;
const MAX_TIMEOUT: Duration = Duration::from_secs(60);

/// `SpeechProviderError`: a stable code the renderer maps to a message.
#[derive(Debug, PartialEq)]
pub struct TtsError {
    pub code: &'static str,
    pub message: String,
}

fn fail<T>(code: &'static str, message: &str) -> Result<T, TtsError> {
    Err(TtsError {
        code,
        message: message.into(),
    })
}

#[derive(Debug, PartialEq)]
pub struct Synthesis {
    pub bytes: Vec<u8>,
    pub mime_type: &'static str,
    pub engine: &'static str,
    pub model: String,
    pub voice: String,
}

fn trimmed(value: &Value, field: &str) -> String {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

/// `normalizeLocalServerBaseUrl`.
pub fn normalize_base_url(value: &str) -> Result<String, TtsError> {
    let Ok(url) = reqwest::Url::parse(value.trim()) else {
        return fail("speech_failed", "Local speech server URL is invalid");
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return fail(
            "speech_failed",
            "Local speech server URL must be an http(s) URL without credentials or query",
        );
    }
    Ok(format!(
        "{}{}",
        url.origin().ascii_serialization(),
        url.path().trim_end_matches('/')
    ))
}

/// `isMp3`: an ID3v2 header or an MPEG audio frame header.
fn is_mp3(bytes: &[u8]) -> bool {
    if bytes.len() >= 10 && &bytes[0..3] == b"ID3" {
        return bytes[3] < 0xff && bytes[4] < 0xff && bytes[6..10].iter().all(|b| *b < 0x80);
    }
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] & 0xe0 != 0xe0 {
        return false;
    }
    let (version, layer) = ((bytes[1] >> 3) & 3, (bytes[1] >> 1) & 3);
    let (bitrate, rate) = ((bytes[2] >> 4) & 0x0f, (bytes[2] >> 2) & 3);
    version != 1 && layer != 0 && bitrate != 0 && bitrate != 0x0f && rate != 3
}

/// `provider.synthesize` of the local server provider. `timeout` is capped at 60 s.
pub async fn synthesize_local(
    base_url: &str,
    model: &str,
    voice: &str,
    text: &str,
    timeout: Option<Duration>,
) -> Result<Synthesis, TtsError> {
    let base = normalize_base_url(base_url)?;
    let (model, voice) = (model.trim(), voice.trim());
    if model.is_empty() || voice.is_empty() {
        return fail(
            "speech_failed",
            "Local speech server configuration is invalid",
        );
    }
    if text.trim().is_empty() || text.chars().count() > MAX_TEXT_CHARACTERS {
        return fail("speech_failed", "Speech synthesis failed");
    }
    let timeout = timeout.unwrap_or(MAX_TIMEOUT).min(MAX_TIMEOUT);
    let url = http::guard(&format!("{base}/audio/speech"))
        .or_else(|error| fail("speech_failed", &error))?;
    let client = http::client().or_else(|error| fail("speech_failed", &error))?;
    let body = json!({ "input": text, "model": model, "voice": voice, "response_format": "mp3" });
    let sent = client
        .post(url)
        .timeout(timeout)
        .header("Accept", "audio/mpeg")
        .json(&body)
        .send()
        .await;
    let mut response = match sent {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            return fail("speech_timeout", "Speech synthesis timed out");
        }
        Err(error) if http::is_connection_refused(&error) => {
            return fail(
                "speech_local_server_unavailable",
                "The local speech server is not running. Start it, then retry.",
            );
        }
        Err(_) => return fail("speech_network", "Local speech server connection failed"),
    };
    let status = response.status().as_u16();
    if !response.status().is_success() {
        return match status {
            401 | 403 => fail("speech_auth", "Speech provider authorization was rejected"),
            402 | 429 => fail("speech_quota", "Speech provider quota was unavailable"),
            _ => fail("speech_failed", "Speech synthesis failed"),
        };
    }
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                bytes.extend_from_slice(&chunk);
                if bytes.len() > MAX_SPEECH_BYTES {
                    return fail("speech_failed", "Speech provider audio is too large");
                }
            }
            Ok(None) => break,
            Err(error) if error.is_timeout() => {
                return fail("speech_timeout", "Speech synthesis timed out");
            }
            Err(_) => return fail("speech_network", "Local speech server connection failed"),
        }
    }
    if !is_mp3(&bytes) {
        return fail(
            "speech_failed",
            "Speech provider returned invalid MP3 audio",
        );
    }
    Ok(Synthesis {
        bytes,
        mime_type: "audio/mpeg",
        engine: "local_server",
        model: model.to_string(),
        voice: voice.to_string(),
    })
}

/// `Speech.generate`'s provider choice and synthesis. `configuration` is the request's
/// config (or the saved `tts_config` when it names no engine); `saved` is the saved
/// `tts_config`, used for the local server's base URL when the request has none.
pub async fn generate(
    configuration: &Value,
    saved: &Value,
    text: &str,
) -> Result<Synthesis, String> {
    let wire = |error: TtsError| error.code.to_string();
    let requested = if configuration.get("engine").is_some_and(|v| !v.is_null()) {
        configuration
    } else {
        saved
    };
    if !requested.is_object() {
        return Err("Speech synthesis provider selection is required.".into());
    }
    match trimmed(requested, "engine").to_lowercase().as_str() {
        "local_server" => {
            let global_base = if trimmed(saved, "engine") == "local_server" {
                trimmed(saved, "baseUrl")
            } else {
                String::new()
            };
            let base_url = [trimmed(requested, "baseUrl"), global_base]
                .into_iter()
                .find(|value| !value.is_empty())
                .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
            synthesize_local(
                &base_url,
                &trimmed(requested, "model"),
                &trimmed(requested, "voice"),
                text,
                None,
            )
            .await
            .map_err(wire)
        }
        "azure" => Err("speech_not_configured".into()),
        _ => Err(crate::ipc::not_ported("speeches-generate:openai")),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use crate::http::test_http::{MockServer, Reply, closed_port};

    const MP3: &[u8] = &[
        0x49, 0x44, 0x33, 0x04, 0, 0, 0, 0, 0, 0, 0xff, 0xfb, 0x90, 0x64,
    ];

    #[tokio::test]
    async fn posts_model_voice_input_and_mp3_format_without_authorization() {
        let server = MockServer::start(vec![Reply::bytes(200, "audio/mpeg", MP3)]).await;
        let result = synthesize_local(
            &format!("{}/", server.base_url("/v1")),
            "kokoro",
            "bm_custom",
            "Hello there",
            None,
        )
        .await
        .unwrap();
        assert_eq!(result.bytes, MP3);
        assert_eq!(
            (result.mime_type, result.engine),
            ("audio/mpeg", "local_server")
        );
        let request = &server.requests()[0];
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            ("POST", "/v1/audio/speech")
        );
        assert_eq!(request.header("authorization"), None);
        assert_eq!(
            request.json(),
            json!({ "input": "Hello there", "model": "kokoro", "voice": "bm_custom", "response_format": "mp3" })
        );
    }

    #[tokio::test]
    async fn rejects_non_mp3_audio_and_maps_http_errors() {
        let server = MockServer::start(vec![
            Reply::bytes(200, "audio/mpeg", b"not audio"),
            Reply::bytes(500, "text/plain", b"boom"),
        ])
        .await;
        let url = server.base_url("/v1");
        let error = synthesize_local(&url, "kokoro", "af_heart", "Hi", None)
            .await
            .unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (
                "speech_failed",
                "Speech provider returned invalid MP3 audio"
            )
        );
        let error = synthesize_local(&url, "kokoro", "af_heart", "Hi", None)
            .await
            .unwrap_err();
        assert_eq!(error.code, "speech_failed");
        for (status, code) in [(401, "speech_auth"), (429, "speech_quota")] {
            let server = MockServer::start(vec![Reply::bytes(status, "text/plain", b"")]).await;
            let error = synthesize_local(&server.base_url("/v1"), "kokoro", "af_heart", "Hi", None)
                .await
                .unwrap_err();
            assert_eq!(error.code, code);
        }
    }

    #[tokio::test]
    async fn rejects_bad_configuration_before_connecting() {
        for url in [
            "",
            "not a url",
            "ftp://127.0.0.1/v1",
            "http://user:pass@127.0.0.1/v1",
            "http://127.0.0.1/v1?key=x",
            "http://127.0.0.1/v1#x",
        ] {
            let error = synthesize_local(url, "kokoro", "af_heart", "Hi", None)
                .await
                .unwrap_err();
            assert_eq!(error.code, "speech_failed", "{url}");
        }
        for (model, voice, text) in [
            ("kokoro", " ", "Hi"),
            (" ", "af_heart", "Hi"),
            ("kokoro", "af_heart", " "),
        ] {
            let error = synthesize_local("http://127.0.0.1:1/v1", model, voice, text, None)
                .await
                .unwrap_err();
            assert_eq!(error.code, "speech_failed");
        }
        let error = synthesize_local("https://api.enjoy.bot/v1", "kokoro", "af_heart", "Hi", None)
            .await
            .unwrap_err();
        assert_eq!(error.message, "Blocked retired Enjoy host api.enjoy.bot.");
    }

    #[tokio::test]
    async fn a_refused_connection_says_the_server_is_not_running() {
        let port = closed_port().await;
        let error = synthesize_local(
            &format!("http://127.0.0.1:{port}/v1"),
            "kokoro",
            "af_heart",
            "Hi",
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "speech_local_server_unavailable");
        assert!(error.message.contains("local speech server is not running"));
    }

    #[tokio::test]
    async fn keeps_the_bounded_timeout() {
        let server = MockServer::start_hanging().await;
        let error = synthesize_local(
            &server.base_url("/v1"),
            "kokoro",
            "af_heart",
            "Hi",
            Some(Duration::from_millis(50)),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "speech_timeout");
    }

    #[tokio::test]
    async fn generate_picks_the_engine_and_the_saved_base_url() {
        let server = MockServer::start(vec![Reply::bytes(200, "audio/mpeg", MP3)]).await;
        let saved = json!({ "engine": "local_server", "model": "kokoro", "voice": "af_heart", "baseUrl": server.base_url("/v1") });
        // A per-agent form without baseUrl falls back to the saved local server.
        let request = json!({ "engine": "local_server", "model": "kokoro", "voice": "bm_x" });
        assert_eq!(
            generate(&request, &saved, "Hi").await.unwrap().voice,
            "bm_x"
        );
        // No engine in the request: the saved configuration is used.
        assert_eq!(
            generate(&Value::Null, &saved, "Hi").await.unwrap().voice,
            "af_heart"
        );
        assert_eq!(
            generate(&Value::Null, &Value::Null, "Hi")
                .await
                .unwrap_err(),
            "Speech synthesis provider selection is required."
        );
        assert_eq!(
            generate(&json!({ "engine": "azure" }), &Value::Null, "Hi")
                .await
                .unwrap_err(),
            "speech_not_configured"
        );
    }
}
