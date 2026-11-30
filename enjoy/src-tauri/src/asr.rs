//! Learning ASR providers (`src/main/learning-asr/providers.ts`): local OpenAI-compatible
//! server, MAI Transcribe (OpenRouter), Cloudflare Worker and OpenAI. Azure is dropped
//! (ADR-004). Each provider turns audio into text plus segment timings; word timings
//! come from alignment (W5.1) and are not made here.

use crate::http;
use base64::Engine as _;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use std::time::Duration;

pub type AsrResult<T> = Result<T, AsrError>;

/// `LearningAsrError`: a stable code the renderer maps to a message, never the provider's text.
#[derive(Debug, PartialEq)]
pub struct AsrError {
    pub code: &'static str,
    pub message: String,
    pub retry_after_ms: Option<u64>,
    /// `LearningAsrError.range`: the seconds a review error points at, sent to the renderer.
    pub range: Option<(f64, f64)>,
}

fn fail<T>(code: &'static str, message: impl Into<String>) -> AsrResult<T> {
    Err(AsrError {
        code,
        message: message.into(),
        retry_after_ms: None,
        range: None,
    })
}

#[derive(Debug, PartialEq, Clone)]
pub struct Segment {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, PartialEq)]
pub struct Transcript {
    pub transcript: String,
    pub segments: Vec<Segment>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Wav,
    Mp3,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Format::Wav => "wav",
            Format::Mp3 => "mp3",
        }
    }
    fn mime(self) -> &'static str {
        match self {
            Format::Wav => "audio/wav",
            Format::Mp3 => "audio/mpeg",
        }
    }
}

pub struct Options<'a> {
    pub format: Format,
    pub language: &'a str,
    pub duration: f64,
}

#[derive(Debug)]
pub enum Provider {
    LocalServer {
        endpoint: String,
        model: String,
    },
    Mai {
        endpoint: String,
        key: String,
    },
    Cloudflare {
        base_url: String,
        token: Option<String>,
    },
    OpenAi {
        endpoint: String,
        key: String,
        model: &'static str,
    },
}

/// The local server's forced aligner: times known text against audio, one segment per Han character.
const LOCAL_ALIGNER_MODEL: &str = "qwen3-aligner";
pub const MAI_MODEL: &str = "microsoft/mai-transcribe-2";
pub const MAI_ENDPOINT: &str = "https://openrouter.ai/api/v1/audio/transcriptions";
const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const RESPONSE_LIMIT_BYTES: u64 = 8 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(16 * 60);
const SHORT_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_RETRY_AFTER_MS: u64 = 120_000;
const MAX_CLOUDFLARE_MP3_BYTES: usize = 30_000_000;
const MAX_CLOUDFLARE_JSON_BYTES: usize = 40_000_000;
const MAX_CLOUDFLARE_AUDIO_SECONDS: f64 = 3_601.0;
const MAX_MAI_JSON_BYTES: usize = 8_000_000;
pub const MAX_OPENAI_AUDIO_BYTES: usize = 25_000_000;
const TIMESTAMP_TOLERANCE_SECONDS: f64 = 0.25;

impl Provider {
    /// The provider's `engine` and `model`, as the result reports them.
    pub fn engine_and_model(&self) -> (&'static str, &str) {
        match self {
            Provider::LocalServer { model, .. } => ("local_server", model),
            Provider::Mai { .. } => ("mai_transcribe", MAI_MODEL),
            Provider::Cloudflare { .. } => {
                ("cloudflare_workers_ai", "@cf/openai/whisper-large-v3-turbo")
            }
            Provider::OpenAi { model, .. } => ("openai", model),
        }
    }

    /// `preferWhole`: try one request for the whole audio before source windows.
    pub fn prefers_whole(&self) -> bool {
        match self {
            Provider::LocalServer { .. } | Provider::Cloudflare { .. } => true,
            Provider::Mai { .. } => false,
            Provider::OpenAi { model, .. } => *model == "whisper-1",
        }
    }

    /// `maxWholeRequestBytes`.
    pub fn max_whole_request_bytes(&self) -> Option<usize> {
        match self {
            Provider::LocalServer { .. } | Provider::OpenAi { .. } => Some(MAX_OPENAI_AUDIO_BYTES),
            Provider::Mai { .. } | Provider::Cloudflare { .. } => None,
        }
    }

    /// `minRequestIntervalMs`.
    pub fn min_request_interval(&self) -> Duration {
        match self {
            Provider::Mai { .. } => Duration::from_secs(7),
            _ => Duration::ZERO,
        }
    }

    /// `localServerProvider`: any http(s) base URL, and a model id.
    pub fn local_server(base_url: &str, model: &str) -> AsrResult<Self> {
        let base = normalize_local_server_base_url(base_url)?;
        let model = model.trim();
        if model.is_empty() {
            return fail(
                "asr_model_unsupported",
                "Local transcription server model is required.",
            );
        }
        Ok(Provider::LocalServer {
            endpoint: format!("{base}/audio/transcriptions"),
            model: model.to_string(),
        })
    }

    pub fn mai(key: &str) -> Self {
        Provider::Mai {
            endpoint: MAI_ENDPOINT.into(),
            key: key.trim().to_string(),
        }
    }

    pub fn cloudflare(base_url: &str, token: Option<&str>) -> AsrResult<Self> {
        Ok(Provider::Cloudflare {
            base_url: normalize_cloudflare_base_url(base_url)?,
            token: token.map(str::to_string),
        })
    }

    pub fn openai(key: &str, base_url: Option<&str>, model: &str) -> AsrResult<Self> {
        let model = match model.trim().to_lowercase().as_str() {
            "" | "whisper-1" => "whisper-1",
            "gpt-transcribe" => "gpt-transcribe",
            _ => {
                return fail(
                    "asr_model_unsupported",
                    "Configured OpenAI transcription model is unsupported.",
                );
            }
        };
        let base = normalize_https_url(
            base_url
                .filter(|value| !value.trim().is_empty())
                .unwrap_or(DEFAULT_OPENAI_BASE_URL),
            "OpenAI",
        )?;
        let base = format!("{}{}", base.origin().ascii_serialization(), base.path());
        Ok(Provider::OpenAi {
            endpoint: format!("{}/audio/transcriptions", base.trim_end_matches('/')),
            key: key.trim().to_string(),
            model,
        })
    }

    /// Only the local server has a forced aligner.
    pub fn can_force_align(&self) -> bool {
        matches!(self, Provider::LocalServer { .. })
    }

    /// Time `text` inside `audio` (WAV) with the local server's aligner: the segments it
    /// returns, in order and relative to the audio start.
    pub async fn force_align(
        &self,
        audio: &[u8],
        text: &str,
        language: &str,
    ) -> AsrResult<Vec<Segment>> {
        let Provider::LocalServer { endpoint, .. } = self else {
            return fail("asr_failed", "This provider has no forced aligner.");
        };
        // The server rejects word granularity; it answers one segment per character.
        let form = Form::new()
            .part("file", audio_part(audio, Format::Wav))
            .text("model", LOCAL_ALIGNER_MODEL)
            .text("response_format", "verbose_json")
            .text("language", language.to_string())
            .text("text", text.to_string());
        let request = client()?.post(guard(endpoint)?).multipart(form);
        let response = send_json(request, SHORT_TIMEOUT, "Local forced aligner", true).await?;
        let invalid = || -> AsrResult<Vec<Segment>> {
            fail(
                "asr_invalid_response",
                "Local forced aligner returned invalid segments.",
            )
        };
        let Some(items) = response["segments"].as_array() else {
            return invalid();
        };
        let mut segments = Vec::with_capacity(items.len());
        for item in items {
            let (Some(text), Some(start), Some(end)) = (
                item["text"].as_str(),
                item["start"].as_f64(),
                item["end"].as_f64(),
            ) else {
                return invalid();
            };
            segments.push(Segment {
                text: text.to_string(),
                start,
                end,
            });
        }
        Ok(segments)
    }

    pub async fn transcribe(&self, audio: &[u8], options: &Options<'_>) -> AsrResult<Transcript> {
        let language = validate_request(audio, options)?;
        let long = options.duration > 120.0;
        let timeout = if long { REQUEST_TIMEOUT } else { SHORT_TIMEOUT };
        match self {
            Provider::LocalServer { endpoint, model } => {
                if audio.len() > MAX_OPENAI_AUDIO_BYTES {
                    return fail(
                        "asr_invalid_audio",
                        "Local server audio exceeds the upload size limit.",
                    );
                }
                let mut form = Form::new()
                    .part("file", audio_part(audio, options.format))
                    .text("model", model.clone())
                    .text("response_format", "verbose_json")
                    // Word granularity is rejected by servers like rapid-mlx; words are aligned locally.
                    .text("timestamp_granularities[]", "segment");
                if !language.is_empty() {
                    form = form.text("language", language);
                }
                let request = client()?.post(guard(endpoint)?).multipart(form);
                let response =
                    send_json(request, timeout, "Local transcription server", true).await?;
                transcript_from(&response["text"], &response["segments"], options.duration)
            }
            Provider::Mai { endpoint, key } => {
                let mut body = json!({
                    "model": MAI_MODEL,
                    "input_audio": { "data": base64(audio), "format": options.format.name() },
                });
                if !language.is_empty() {
                    body["language"] = language.into();
                }
                body["response_format"] = "verbose_json".into();
                body["timestamp_granularities"] = json!(["segment", "word"]);
                body["provider"] =
                    json!({ "options": { "azure": { "diarization": { "enabled": true } } } });
                let body = body.to_string();
                if body.len() > MAX_MAI_JSON_BYTES {
                    return fail(
                        "asr_invalid_audio",
                        "MAI Transcribe audio exceeds the request limit.",
                    );
                }
                let request = client()?
                    .post(guard(endpoint)?)
                    .header(
                        "Authorization",
                        format!("Bearer {}", credential(key, "MAI Transcribe")?),
                    )
                    .header("Content-Type", "application/json")
                    .body(body);
                let response = send_json(request, SHORT_TIMEOUT, "MAI Transcribe", false).await?;
                transcript_from(&response["text"], &response["segments"], options.duration)
            }
            Provider::Cloudflare { base_url, token } => {
                if options.duration > MAX_CLOUDFLARE_AUDIO_SECONDS {
                    return fail(
                        "asr_invalid_audio",
                        "Cloudflare audio exceeds the duration limit.",
                    );
                }
                let bearer = format!(
                    "Bearer {}",
                    credential(token.as_deref().unwrap_or_default(), "Cloudflare Worker")?
                );
                let mut request = client()?
                    .post(guard(&format!("{base_url}/v1/transcriptions"))?)
                    .header("Authorization", bearer);
                if options.format == Format::Mp3 {
                    if audio.len() > MAX_CLOUDFLARE_MP3_BYTES {
                        return fail(
                            "asr_invalid_audio",
                            "Cloudflare MP3 audio exceeds the request limit.",
                        );
                    }
                    request = request.header("Content-Type", "audio/mpeg");
                    if !language.is_empty() {
                        request = request.header("X-Audio-Language", language);
                    }
                    request = request.body(audio.to_vec());
                } else {
                    let mut body = json!({ "audio": base64(audio) });
                    if !language.is_empty() {
                        body["language"] = language.into();
                    }
                    let body = body.to_string();
                    if body.len() > MAX_CLOUDFLARE_JSON_BYTES {
                        return fail(
                            "asr_invalid_audio",
                            "Cloudflare WAV audio exceeds the request limit.",
                        );
                    }
                    request = request
                        .header("Content-Type", "application/json")
                        .body(body);
                }
                let envelope = send_json(request, timeout, "Cloudflare Worker", false).await?;
                let result = &envelope["result"];
                if envelope["ok"] != json!(true) || !result.is_object() {
                    return fail(
                        "asr_invalid_response",
                        "Cloudflare Worker returned an invalid response.",
                    );
                }
                transcript_from(&result["text"], &result["segments"], options.duration)
            }
            Provider::OpenAi {
                endpoint,
                key,
                model,
            } => {
                if audio.len() > MAX_OPENAI_AUDIO_BYTES {
                    return fail(
                        "asr_invalid_audio",
                        "OpenAI audio exceeds the upload size limit.",
                    );
                }
                let whisper = *model == "whisper-1";
                let mut form = Form::new()
                    .part("file", audio_part(audio, options.format))
                    .text("model", *model)
                    .text(
                        "response_format",
                        if whisper { "verbose_json" } else { "json" },
                    );
                if !language.is_empty() {
                    form = form.text("language", language);
                }
                if whisper {
                    form = form
                        .text("timestamp_granularities[]", "word")
                        .text("timestamp_granularities[]", "segment");
                }
                let request = client()?
                    .post(guard(endpoint)?)
                    .header(
                        "Authorization",
                        format!("Bearer {}", credential(key, "OpenAI")?),
                    )
                    .multipart(form);
                let response = send_json(request, SHORT_TIMEOUT, "OpenAI", false).await?;
                transcript_from(&response["text"], &response["segments"], options.duration)
            }
        }
    }
}

fn client() -> AsrResult<reqwest::Client> {
    http::client().or_else(|error| fail("asr_failed", error))
}

fn guard(url: &str) -> AsrResult<String> {
    // assertAllowedNetworkUrl throws NetworkPolicyError, which the IPC turns into asr_failed.
    http::guard(url).or_else(|error| fail("asr_failed", error))
}

fn base64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn audio_part(audio: &[u8], format: Format) -> Part {
    Part::bytes(audio.to_vec())
        .file_name(format!("audio.{}", format.name()))
        .mime_str(format.mime())
        .unwrap_or_else(|_| Part::bytes(audio.to_vec()))
}

fn credential(value: &str, provider: &str) -> AsrResult<String> {
    let key = value.trim();
    if key.is_empty() {
        return fail("asr_auth", format!("{provider} credentials are required."));
    }
    Ok(key.to_string())
}

/// `validateRequest`: the base language code (possibly empty).
fn validate_request(audio: &[u8], options: &Options<'_>) -> AsrResult<String> {
    if audio.is_empty() {
        return fail(
            "asr_invalid_audio",
            "Transcription audio is empty or invalid.",
        );
    }
    if !options.duration.is_finite() || options.duration <= 0.0 {
        return fail(
            "asr_invalid_audio",
            "Transcription audio duration is invalid.",
        );
    }
    let language = options
        .language
        .trim()
        .split('-')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if !language.is_empty()
        && !((2..=3).contains(&language.len()) && language.chars().all(|c| c.is_ascii_lowercase()))
    {
        return fail("asr_invalid_audio", "Transcription language is invalid.");
    }
    Ok(language)
}

fn normalize_https_url(value: &str, label: &str) -> AsrResult<reqwest::Url> {
    let Ok(url) = reqwest::Url::parse(value.trim()) else {
        return fail("asr_failed", format!("{label} endpoint is invalid."));
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return fail(
            "asr_failed",
            format!("{label} endpoint must be a secure HTTPS URL."),
        );
    }
    Ok(url)
}

/// `normalizeCloudflareBaseUrl`: a `workers.dev` root URL, lowercased, no trailing slash.
pub fn normalize_cloudflare_base_url(value: &str) -> AsrResult<String> {
    let url = normalize_https_url(value, "Cloudflare Worker")?;
    let host = url.host_str().unwrap_or_default().to_lowercase();
    if !host.ends_with(".workers.dev") || !(url.path() == "/" || url.path().is_empty()) {
        return fail(
            "asr_failed",
            "Cloudflare Worker endpoint must be a workers.dev root URL.",
        );
    }
    Ok(format!("https://{host}"))
}

/// `normalizeLocalServerBaseUrl`: origin plus path without trailing slashes.
pub fn normalize_local_server_base_url(value: &str) -> AsrResult<String> {
    let Ok(url) = reqwest::Url::parse(value.trim()) else {
        return fail("asr_failed", "Local transcription server URL is invalid.");
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return fail(
            "asr_failed",
            "Local transcription server URL must be an http(s) URL.",
        );
    }
    Ok(format!(
        "{}{}",
        url.origin().ascii_serialization(),
        url.path().trim_end_matches('/')
    ))
}

/// `Retry-After` in seconds, capped. shortcut: the HTTP-date form is ignored (no date parser dependency).
fn retry_after_ms(response: &reqwest::Response) -> Option<u64> {
    let seconds: f64 = response
        .headers()
        .get("retry-after")?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    (seconds.is_finite() && seconds >= 0.0)
        .then(|| ((seconds * 1000.0).ceil() as u64).min(MAX_RETRY_AFTER_MS))
}

/// `throwStatus`.
fn status_error(response: &reqwest::Response, provider: &str) -> AsrError {
    let status = response.status().as_u16();
    let (code, message, retry) = match status {
        401 | 403 => (
            "asr_auth",
            format!("{provider} authorization was rejected."),
            None,
        ),
        402 => (
            "asr_quota",
            format!("{provider} quota is unavailable."),
            None,
        ),
        429 => (
            "asr_rate_limit",
            format!("{provider} is rate limited."),
            retry_after_ms(response),
        ),
        408 | 504 => (
            "asr_timeout",
            format!("{provider} transcription timed out."),
            None,
        ),
        500.. => (
            "asr_network",
            format!("{provider} transcription service is unavailable."),
            None,
        ),
        400 | 413 | 415 => (
            "asr_invalid_audio",
            format!("{provider} rejected the audio request."),
            None,
        ),
        _ => (
            "asr_failed",
            format!("{provider} transcription request failed."),
            None,
        ),
    };
    AsrError {
        code,
        message,
        retry_after_ms: retry,
        range: None,
    }
}

/// `fetchJson`: send, map the status, read at most 8 MiB, parse JSON.
async fn send_json(
    request: reqwest::RequestBuilder,
    timeout: Duration,
    provider: &str,
    map_refused: bool,
) -> AsrResult<Value> {
    let mut response = match request.timeout(timeout).send().await {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            return fail(
                "asr_timeout",
                format!("{provider} transcription timed out."),
            );
        }
        Err(error) if map_refused && http::is_connection_refused(&error) => {
            return fail(
                "asr_local_server_unavailable",
                "The local transcription server is not running.",
            );
        }
        Err(_) => return fail("asr_network", format!("Could not connect to {provider}.")),
    };
    if !response.status().is_success() {
        return Err(status_error(&response, provider));
    }
    let oversized = || {
        fail(
            "asr_invalid_response",
            "Transcription provider returned an oversized response.",
        )
    };
    if response
        .content_length()
        .is_some_and(|length| length > RESPONSE_LIMIT_BYTES)
    {
        return oversized();
    }
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if (bytes.len() + chunk.len()) as u64 > RESPONSE_LIMIT_BYTES {
                    return oversized();
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(error) if error.is_timeout() => {
                return fail(
                    "asr_timeout",
                    format!("{provider} transcription timed out."),
                );
            }
            Err(_) => return fail("asr_network", format!("Could not connect to {provider}.")),
        }
    }
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(value),
        Err(_) => fail(
            "asr_invalid_response",
            "Transcription provider returned invalid JSON.",
        ),
    }
}

fn transcript_from(text: &Value, segments: &Value, duration: f64) -> AsrResult<Transcript> {
    validate_provider_transcript(text, segments, Some(duration))
}

/// `validateProviderTranscript`: trimmed text, and segments that are ordered, inside the audio.
pub fn validate_provider_transcript(
    text: &Value,
    segments: &Value,
    duration: Option<f64>,
) -> AsrResult<Transcript> {
    let Some(text) = text.as_str() else {
        return fail(
            "asr_invalid_response",
            "Transcription provider returned invalid text.",
        );
    };
    let transcript = text.trim();
    if transcript.is_empty() {
        return fail(
            "asr_no_speech",
            "Transcription provider detected no speech.",
        );
    }
    if duration.is_some_and(|value| !value.is_finite() || value <= 0.0) {
        return fail("asr_invalid_response", "Transcription duration is invalid.");
    }
    let invalid = || {
        fail(
            "asr_invalid_response",
            "Transcription provider returned invalid segments.",
        )
    };
    let raw = match segments {
        Value::Null => &Vec::new(),
        Value::Array(list) => list,
        _ => return invalid(),
    };
    if raw.len() > 10_000 {
        return fail(
            "asr_invalid_response",
            "Transcription provider returned too many segments.",
        );
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut previous_start = -1.0;
    for segment in raw {
        let text = segment
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let (Some(start), Some(end)) = (
            segment.get("start").and_then(Value::as_f64),
            segment.get("end").and_then(Value::as_f64),
        ) else {
            return invalid();
        };
        if text.is_empty()
            || start < 0.0
            || end <= start
            || start < previous_start
            || duration.is_some_and(|d| start > d || end > d + TIMESTAMP_TOLERANCE_SECONDS)
        {
            return invalid();
        }
        previous_start = start;
        out.push(Segment {
            text: text.to_string(),
            start,
            end: duration.map_or(end, |d| end.min(d)),
        });
    }
    Ok(Transcript {
        transcript: transcript.to_string(),
        segments: out,
    })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use crate::http::test_http::{MockServer, Reply, closed_port};

    const AUDIO: &[u8] = b"synthetic audio";

    fn wav(language: &str, duration: f64) -> Options<'_> {
        Options {
            format: Format::Wav,
            language,
            duration,
        }
    }

    fn local(server: &MockServer, base: &str) -> Provider {
        Provider::local_server(&server.base_url(base), "nemotron-asr").unwrap()
    }

    fn mai_at(server: &MockServer, key: &str) -> Provider {
        Provider::Mai {
            endpoint: server.base_url("/api/v1/audio/transcriptions"),
            key: key.into(),
        }
    }

    fn cloudflare_at(server: &MockServer, token: &str) -> Provider {
        Provider::Cloudflare {
            base_url: server.base_url(""),
            token: Some(token.into()),
        }
    }

    #[tokio::test]
    async fn local_server_posts_the_multipart_form_without_authorization() {
        let reply = Reply::json(
            200,
            json!({ "text": " Local transcript ", "duration": 2,
                "segments": [{ "id": 0, "start": 0, "end": 1.9, "text": " Local transcript " }] }),
        );
        let server = MockServer::start(vec![reply]).await;
        let provider = local(&server, "/v1///");
        let result = provider
            .transcribe(AUDIO, &wav("en-US", 2.0))
            .await
            .unwrap();
        assert_eq!(
            result,
            Transcript {
                transcript: "Local transcript".into(),
                segments: vec![Segment {
                    text: "Local transcript".into(),
                    start: 0.0,
                    end: 1.9
                }]
            }
        );
        let request = &server.requests()[0];
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            ("POST", "/v1/audio/transcriptions")
        );
        assert_eq!(request.header("authorization"), None);
        let body = request.body_text();
        for expected in [
            "name=\"model\"\r\n\r\nnemotron-asr",
            "name=\"response_format\"\r\n\r\nverbose_json",
            "name=\"timestamp_granularities[]\"\r\n\r\nsegment",
            "name=\"language\"\r\n\r\nen\r\n",
            "name=\"file\"; filename=\"audio.wav\"",
            "Content-Type: audio/wav",
            "synthetic audio",
        ] {
            assert!(body.contains(expected), "missing {expected:?} in {body}");
        }
        provider
            .transcribe(
                AUDIO,
                &Options {
                    format: Format::Mp3,
                    language: "",
                    duration: 2.0,
                },
            )
            .await
            .unwrap();
        let second = server.requests()[1].body_text();
        assert!(!second.contains("name=\"language\""));
        assert!(second.contains("Content-Type: audio/mpeg"));
    }

    #[test]
    fn local_server_validates_its_configuration() {
        for url in [
            "",
            "not a url",
            "ftp://127.0.0.1/v1",
            "file:///tmp/v1",
            "http://user:pass@127.0.0.1/v1",
            "http://127.0.0.1/v1?x=1",
        ] {
            assert_eq!(
                Provider::local_server(url, "m").unwrap_err().code,
                "asr_failed",
                "{url}"
            );
        }
        assert_eq!(
            Provider::local_server("http://127.0.0.1:1/v1", " ")
                .unwrap_err()
                .code,
            "asr_model_unsupported"
        );
    }

    #[tokio::test]
    async fn a_refused_local_connection_is_unavailable_not_network() {
        let port = closed_port().await;
        for host in ["127.0.0.1", "localhost"] {
            let provider =
                Provider::local_server(&format!("http://{host}:{port}/v1"), "nemotron-asr")
                    .unwrap();
            let error = provider
                .transcribe(AUDIO, &wav("en", 1.0))
                .await
                .unwrap_err();
            assert_eq!(error.code, "asr_local_server_unavailable", "{host}");
        }
    }

    #[tokio::test]
    async fn mai_posts_the_verbose_json_request_with_a_bearer_key() {
        let reply = Reply::json(
            200,
            json!({ "text": "hello world", "segments": [{ "text": "hello world", "start": 0.1, "end": 1.5 }] }),
        );
        let server = MockServer::start(vec![reply]).await;
        let result = mai_at(&server, "secret-mai-key")
            .transcribe(AUDIO, &wav("en-US", 2.0))
            .await
            .unwrap();
        assert_eq!(result.transcript, "hello world");
        let request = &server.requests()[0];
        assert_eq!(
            request.header("authorization"),
            Some("Bearer secret-mai-key")
        );
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(
            request.json(),
            json!({
                "model": "microsoft/mai-transcribe-2",
                "input_audio": { "data": base64(AUDIO), "format": "wav" },
                "language": "en",
                "response_format": "verbose_json",
                "timestamp_granularities": ["segment", "word"],
                "provider": { "options": { "azure": { "diarization": { "enabled": true } } } },
            })
        );
        assert_eq!(
            Provider::mai(" ")
                .transcribe(AUDIO, &wav("en", 1.0))
                .await
                .unwrap_err()
                .code,
            "asr_auth"
        );
    }

    #[tokio::test]
    async fn cloudflare_sends_mp3_bytes_or_base64_wav_json() {
        let reply = Reply::json(
            200,
            json!({ "ok": true, "result": { "text": " Xin chào ", "segments": [{ "text": " Xin chào ", "start": 0, "end": 1.2 }] } }),
        );
        let server = MockServer::start(vec![reply]).await;
        let provider = cloudflare_at(&server, "secret-cf-token");
        let mp3 = Options {
            format: Format::Mp3,
            language: "vi-VN",
            duration: 1.2,
        };
        let result = provider.transcribe(AUDIO, &mp3).await.unwrap();
        assert_eq!(
            result,
            Transcript {
                transcript: "Xin chào".into(),
                segments: vec![Segment {
                    text: "Xin chào".into(),
                    start: 0.0,
                    end: 1.2
                }]
            }
        );
        provider
            .transcribe(AUDIO, &wav("en-US", 1.0))
            .await
            .unwrap();
        let requests = server.requests();
        assert_eq!(requests[0].path, "/v1/transcriptions");
        assert_eq!(
            requests[0].header("authorization"),
            Some("Bearer secret-cf-token")
        );
        assert_eq!(requests[0].header("content-type"), Some("audio/mpeg"));
        assert_eq!(requests[0].header("x-audio-language"), Some("vi"));
        assert_eq!(requests[0].body, AUDIO);
        assert_eq!(requests[1].header("content-type"), Some("application/json"));
        assert_eq!(
            requests[1].json(),
            json!({ "audio": base64(AUDIO), "language": "en" })
        );
    }

    #[tokio::test]
    async fn cloudflare_rejects_bad_envelopes_and_long_audio() {
        let server = MockServer::start(vec![Reply::json(200, json!({ "ok": false }))]).await;
        let provider = cloudflare_at(&server, "t");
        assert_eq!(
            provider
                .transcribe(AUDIO, &wav("en", 1.0))
                .await
                .unwrap_err()
                .code,
            "asr_invalid_response"
        );
        assert_eq!(
            provider
                .transcribe(AUDIO, &wav("en", 3602.0))
                .await
                .unwrap_err()
                .code,
            "asr_invalid_audio"
        );
        let tokenless = Provider::cloudflare("https://demo.workers.dev", None).unwrap();
        assert_eq!(
            tokenless
                .transcribe(AUDIO, &wav("en", 1.0))
                .await
                .unwrap_err()
                .code,
            "asr_auth"
        );
        assert_eq!(
            server.requests().len(),
            1,
            "invalid input is never uploaded"
        );
    }

    #[test]
    fn cloudflare_base_urls_are_workers_dev_roots() {
        assert_eq!(
            normalize_cloudflare_base_url("https://Enjoy-Test.Example.workers.dev/").unwrap(),
            "https://enjoy-test.example.workers.dev"
        );
        for invalid in [
            "http://demo.example.workers.dev",
            "https://workers.dev",
            "https://demo.example.workers.dev/path",
            "https://demo.example.workers.dev?token=x",
            "https://user:pass@demo.example.workers.dev",
            "https://demo.example.com",
        ] {
            assert!(normalize_cloudflare_base_url(invalid).is_err(), "{invalid}");
        }
    }

    #[tokio::test]
    async fn openai_builds_whisper_and_gpt_transcribe_forms() {
        let reply = Reply::json(
            200,
            json!({ "text": "OpenAI transcript", "segments": [{ "text": "OpenAI transcript", "start": 0, "end": 1 }] }),
        );
        let server = MockServer::start(vec![reply]).await;
        // The real provider is https only; this test points the same request code at the mock.
        let whisper = Provider::OpenAi {
            endpoint: server.base_url("/openai/v1/audio/transcriptions"),
            key: "secret-openai-key".into(),
            model: "whisper-1",
        };
        whisper.transcribe(AUDIO, &wav("fr-FR", 1.0)).await.unwrap();
        let gpt = Provider::OpenAi {
            endpoint: server.base_url("/openai/v1/audio/transcriptions"),
            key: "k".into(),
            model: "gpt-transcribe",
        };
        gpt.transcribe(
            AUDIO,
            &Options {
                format: Format::Mp3,
                language: "",
                duration: 1.0,
            },
        )
        .await
        .unwrap();
        let requests = server.requests();
        assert_eq!(
            requests[0].header("authorization"),
            Some("Bearer secret-openai-key")
        );
        let first = requests[0].body_text();
        assert!(first.contains("name=\"response_format\"\r\n\r\nverbose_json"));
        assert!(first.contains("name=\"language\"\r\n\r\nfr"));
        let word = first.find("granularities[]\"\r\n\r\nword").unwrap();
        let segment = first.find("granularities[]\"\r\n\r\nsegment").unwrap();
        assert!(word < segment);
        let second = requests[1].body_text();
        assert!(second.contains("name=\"response_format\"\r\n\r\njson"));
        assert!(!second.contains("granularities"));
        assert!(second.contains("Content-Type: audio/mpeg"));
        assert_eq!(
            Provider::openai("k", None, "invented-model")
                .unwrap_err()
                .code,
            "asr_model_unsupported"
        );
        assert_eq!(
            whisper
                .transcribe(&vec![0; 25_000_001], &wav("en", 3600.0))
                .await
                .unwrap_err()
                .code,
            "asr_invalid_audio"
        );
        assert_eq!(
            server.requests().len(),
            2,
            "oversized input is never uploaded"
        );
        let default =
            Provider::openai("k", Some("https://api.example.test/openai/v1/"), "").unwrap();
        assert!(
            matches!(&default, Provider::OpenAi { endpoint, model: "whisper-1", .. } if endpoint == "https://api.example.test/openai/v1/audio/transcriptions")
        );
    }

    #[tokio::test]
    async fn statuses_map_to_codes_without_leaking_the_body() {
        for (status, code) in [
            (401, "asr_auth"),
            (403, "asr_auth"),
            (402, "asr_quota"),
            (408, "asr_timeout"),
            (504, "asr_timeout"),
            (500, "asr_network"),
            (400, "asr_invalid_audio"),
            (418, "asr_failed"),
        ] {
            let server = MockServer::start(vec![Reply::bytes(
                status,
                "text/plain",
                b"raw provider secret detail",
            )])
            .await;
            let error = mai_at(&server, "key")
                .transcribe(AUDIO, &wav("en", 1.0))
                .await
                .unwrap_err();
            assert_eq!(error.code, code, "{status}");
            assert!(!error.message.contains("raw provider secret detail"));
        }
        let server = MockServer::start(vec![
            Reply::bytes(429, "text/plain", b"do not expose").with_header("retry-after", "999"),
        ])
        .await;
        let error = mai_at(&server, "key")
            .transcribe(AUDIO, &wav("en", 1.0))
            .await
            .unwrap_err();
        assert_eq!(
            (error.code, error.retry_after_ms),
            ("asr_rate_limit", Some(120_000))
        );
        let server =
            MockServer::start(vec![Reply::json(200, json!({})).with_header("x-pad", "1")]).await;
        assert_eq!(
            mai_at(&server, "key")
                .transcribe(AUDIO, &wav("en", 1.0))
                .await
                .unwrap_err()
                .code,
            "asr_invalid_response"
        );
        let port = closed_port().await;
        let dead = Provider::Mai {
            endpoint: format!("http://127.0.0.1:{port}/x"),
            key: "never leak this key".into(),
        };
        let error = dead.transcribe(AUDIO, &wav("en", 1.0)).await.unwrap_err();
        assert_eq!(error.code, "asr_network");
        assert!(!error.message.contains("never leak this key"));
    }

    #[tokio::test]
    async fn an_oversized_response_is_refused() {
        let big = vec![b' '; 8 * 1024 * 1024 + 1];
        let server = MockServer::start(vec![Reply::bytes(200, "application/json", &big)]).await;
        assert_eq!(
            mai_at(&server, "key")
                .transcribe(AUDIO, &wav("en", 1.0))
                .await
                .unwrap_err()
                .code,
            "asr_invalid_response"
        );
    }

    #[test]
    fn transcripts_are_validated() {
        let ok = validate_provider_transcript(
            &json!(" text "),
            &json!([{ "text": " text ", "start": 0, "end": 1.01 }]),
            Some(1.0),
        )
        .unwrap();
        assert_eq!(
            ok,
            Transcript {
                transcript: "text".into(),
                segments: vec![Segment {
                    text: "text".into(),
                    start: 0.0,
                    end: 1.0
                }]
            }
        );
        for (text, segments) in [
            (json!(null), json!(null)),
            (json!(42), json!(null)),
            (json!("text"), json!("bad")),
            (
                json!("text"),
                json!([{ "text": "x", "start": -1, "end": 1 }]),
            ),
            (
                json!("text"),
                json!([{ "text": "x", "start": 1, "end": 0 }]),
            ),
        ] {
            assert_eq!(
                validate_provider_transcript(&text, &segments, Some(1.0))
                    .unwrap_err()
                    .code,
                "asr_invalid_response"
            );
        }
        assert_eq!(
            validate_provider_transcript(&json!("  "), &json!(null), Some(1.0))
                .unwrap_err()
                .code,
            "asr_no_speech"
        );
    }

    #[test]
    fn requests_are_validated_before_any_upload() {
        let bad = |audio: &[u8], language: &str, duration: f64| {
            validate_request(audio, &wav(language, duration))
                .unwrap_err()
                .code
        };
        assert_eq!(bad(b"", "en", 1.0), "asr_invalid_audio");
        assert_eq!(bad(AUDIO, "en", 0.0), "asr_invalid_audio");
        assert_eq!(bad(AUDIO, "english", 1.0), "asr_invalid_audio");
        assert_eq!(validate_request(AUDIO, &wav("TH-th", 1.0)).unwrap(), "th");
    }
}
