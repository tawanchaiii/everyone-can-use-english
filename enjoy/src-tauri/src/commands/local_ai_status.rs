//! `localAi` namespace (new, no Electron counterpart): are the local engines' servers
//! running and ready? One entry per engine (translation, transcription, speech), each at the
//! base URL saved in settings.
//!
//! `ready`: `GET {base}/models` lists the model. With `deep`, one tiny real request works too.
//! `not_running`: the connection was refused or timed out. `not_ready`: the server answered
//! but the model is missing or a request fails. A server takes one request at a time, so the
//! engines are probed one after another and the tiny request runs only when asked.

use crate::backend::Backend;
use crate::commands::{translation_engine, user_settings};
use crate::ipc::{IpcResult, json};
use crate::{http, tts};
use reqwest::multipart::{Form, Part};
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

const CHANNEL: &str = "local-ai-status";
const MODELS_TIMEOUT: Duration = Duration::from_secs(3);
// The first request after a model was idle can take 20 s on a 16 GB Mac.
const TINY_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Translation,
    Asr,
    Tts,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ready,
    NotRunning,
    NotReady,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub role: Role,
    pub base_url: String,
    pub model: String,
    pub state: State,
    pub reason: Option<String>,
}

pub struct Target {
    pub role: Role,
    pub base_url: String,
    pub model: String,
    /// Speech only.
    pub voice: String,
}

type Failure = (State, String);

fn not_ready(reason: impl Into<String>) -> Failure {
    (State::NotReady, reason.into())
}

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    if channel != CHANNEL {
        return None;
    }
    let deep = args.first().and_then(Value::as_bool).unwrap_or(false);
    Some(
        async {
            let connected = backend.connected().await?;
            let mut statuses = Vec::new();
            for target in targets(&connected).await? {
                statuses.push(probe(&target, deep).await);
            }
            json(statuses)
        }
        .await,
    )
}

/// The engines as the settings screens configure them, defaults where nothing is saved.
async fn targets(connected: &crate::backend::Connected) -> Result<Vec<Target>, String> {
    let saved = |key: &'static str| async move { user_settings::get(connected, key).await };
    let text = |value: &Value, field: &str| {
        value
            .get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    let engine = translation_engine::resolve_engine(&saved("translation_engine").await?);
    let asr_saved = saved("local_asr_server").await?;
    let tts_saved = saved("tts_config").await?;
    // Another speech engine saved means the local server runs with its defaults.
    let tts_local =
        text(&tts_saved, "engine").is_some_and(|name| name.eq_ignore_ascii_case("local_server"));
    let tts_field = |field: &str, default: &str| {
        text(&tts_saved, field)
            .filter(|_| tts_local)
            .unwrap_or_else(|| default.to_string())
    };
    Ok(vec![
        Target {
            role: Role::Translation,
            base_url: engine.base_url,
            model: engine.model,
            voice: String::new(),
        },
        Target {
            role: Role::Asr,
            base_url: text(&asr_saved, "baseUrl")
                .unwrap_or_else(|| crate::commands::learning_asr::LOCAL_ASR_DEFAULT_URL.into()),
            model: text(&asr_saved, "model")
                .unwrap_or_else(|| crate::commands::learning_asr::LOCAL_ASR_DEFAULT_MODEL.into()),
            voice: String::new(),
        },
        Target {
            role: Role::Tts,
            base_url: tts_field("baseUrl", tts::DEFAULT_BASE_URL),
            model: tts_field("model", "kokoro"),
            voice: tts_field("voice", "af_heart"),
        },
    ])
}

pub async fn probe(target: &Target, deep: bool) -> Status {
    let outcome = check(target, deep).await;
    let (state, reason) = match outcome {
        Ok(()) => (State::Ready, None),
        Err((state, reason)) => (state, Some(reason)),
    };
    Status {
        role: target.role,
        base_url: target.base_url.clone(),
        model: target.model.clone(),
        state,
        reason,
    }
}

async fn check(target: &Target, deep: bool) -> Result<(), Failure> {
    let base =
        tts::normalize_base_url(&target.base_url).map_err(|error| not_ready(error.message))?;
    let models = list_models(&base).await?;
    // The audio servers answer to aliases ("kokoro", "nemotron-asr"), so any model with the
    // right capability counts; a text model must be served under its exact id.
    let capability = match target.role {
        Role::Translation => None,
        Role::Asr => Some("audio.transcription"),
        Role::Tts => Some("audio.speech"),
    };
    let served = models.iter().any(|(id, capabilities)| {
        *id == target.model
            || capability.is_some_and(|wanted| capabilities.iter().any(|c| c == wanted))
    });
    if !served {
        let ids: Vec<&str> = models.iter().map(|(id, _)| id.as_str()).collect();
        return Err(not_ready(format!(
            "the server does not serve {} (it serves: {})",
            target.model,
            ids.join(", ")
        )));
    }
    if deep {
        match tokio::time::timeout(TINY_TIMEOUT, tiny_request(target, &base)).await {
            Ok(result) => result?,
            Err(_) => return Err(not_ready("the test request timed out")),
        }
    }
    Ok(())
}

/// `(id, capabilities)` of each served model.
async fn list_models(base: &str) -> Result<Vec<(String, Vec<String>)>, Failure> {
    let url = http::guard(&format!("{base}/models")).map_err(not_ready)?;
    let client = http::client().map_err(not_ready)?;
    let response = client
        .get(url)
        .timeout(MODELS_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                (
                    State::NotRunning,
                    "the server did not answer in time".to_string(),
                )
            } else if error.is_connect() {
                (State::NotRunning, "connection refused".to_string())
            } else {
                not_ready(format!("could not reach the server: {error}"))
            }
        })?;
    if !response.status().is_success() {
        return Err(not_ready(format!(
            "/models answered HTTP {}",
            response.status().as_u16()
        )));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| not_ready("/models did not return JSON"))?;
    let entries = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| not_ready("/models has no model list"))?;
    Ok(entries
        .iter()
        .filter_map(|entry| {
            let capabilities = entry
                .get("capabilities")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            Some((entry.get("id")?.as_str()?.to_string(), capabilities))
        })
        .collect())
}

async fn tiny_request(target: &Target, base: &str) -> Result<(), Failure> {
    match target.role {
        Role::Translation => translation_engine::translate(
            "Good morning",
            "th-TH",
            &translation_engine::Engine {
                enabled: true,
                base_url: base.to_string(),
                model: target.model.clone(),
            },
        )
        .await
        .map(drop)
        .map_err(|error| not_ready(format!("test translation failed: {error}"))),
        Role::Tts => tts::synthesize_local(
            base,
            &target.model,
            &target.voice,
            "Hello",
            Some(TINY_TIMEOUT),
        )
        .await
        .map(drop)
        .map_err(|error| {
            if error.code == "speech_local_server_unavailable" {
                (State::NotRunning, "connection refused".to_string())
            } else {
                not_ready(format!("test speech failed: {}", error.message))
            }
        }),
        Role::Asr => silent_transcription(&target.model, base).await,
    }
}

/// One second of 16 kHz mono silence: the server only has to accept it and answer a transcript.
async fn silent_transcription(model: &str, base: &str) -> Result<(), Failure> {
    const SAMPLES: u32 = 16_000;
    let data_bytes = SAMPLES * 2;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&SAMPLES.to_le_bytes());
    wav.extend_from_slice(&(SAMPLES * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    wav.resize(wav.len() + data_bytes as usize, 0);
    let part = Part::bytes(wav)
        .file_name("check.wav")
        .mime_str("audio/wav")
        .map_err(|error| not_ready(error.to_string()))?;
    let form = Form::new()
        .part("file", part)
        .text("model", model.to_string())
        .text("response_format", "verbose_json");
    let url = http::guard(&format!("{base}/audio/transcriptions")).map_err(not_ready)?;
    let response = http::client()
        .map_err(not_ready)?
        .post(url)
        .multipart(form)
        .send()
        .await
        .map_err(|error| not_ready(format!("test transcription failed: {error}")))?;
    if !response.status().is_success() {
        return Err(not_ready(format!(
            "test transcription answered HTTP {}",
            response.status().as_u16()
        )));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| not_ready("test transcription did not return JSON"))?;
    if body.get("text").is_none() {
        return Err(not_ready("test transcription returned no transcript"));
    }
    Ok(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use crate::http::test_http::{MockServer, Reply, closed_port};
    use serde_json::json;

    fn target(role: Role, base_url: String, model: &str) -> Target {
        Target {
            role,
            base_url,
            model: model.into(),
            voice: "af_heart".into(),
        }
    }

    fn models(id: &str, capability: &str) -> Reply {
        Reply::json(
            200,
            json!({ "data": [{ "id": id, "capabilities": [capability] }] }),
        )
    }

    fn completion(content: &str) -> Reply {
        Reply::json(
            200,
            json!({ "choices": [{ "message": { "content": content }, "finish_reason": "stop" }] }),
        )
    }

    const HY: &str = "netprojects/Hy-MT3-1.8B-MLX-8bit";

    #[tokio::test]
    async fn a_refused_connection_is_not_running() {
        let port = closed_port().await;
        let status = probe(
            &target(Role::Translation, format!("http://127.0.0.1:{port}/v1"), HY),
            false,
        )
        .await;
        assert_eq!(status.state, State::NotRunning);
        assert_eq!(status.reason.as_deref(), Some("connection refused"));
    }

    #[tokio::test]
    async fn a_server_that_never_answers_is_not_running() {
        let server = MockServer::start_hanging().await;
        let status = probe(
            &target(Role::Translation, server.base_url("/v1"), HY),
            false,
        )
        .await;
        assert_eq!(status.state, State::NotRunning);
    }

    #[tokio::test]
    async fn a_missing_text_model_is_not_ready() {
        let server = MockServer::start(vec![models("other/model", "text")]).await;
        let status = probe(
            &target(Role::Translation, server.base_url("/v1"), HY),
            false,
        )
        .await;
        assert_eq!(status.state, State::NotReady);
        assert!(status.reason.unwrap().contains("other/model"));
    }

    #[tokio::test]
    async fn an_error_page_is_not_ready() {
        let server = MockServer::start(vec![Reply::bytes(500, "text/plain", b"nope")]).await;
        let status = probe(&target(Role::Tts, server.base_url("/v1"), "kokoro"), false).await;
        assert_eq!(status.state, State::NotReady);
    }

    #[tokio::test]
    async fn the_model_list_alone_is_ready_and_sends_no_test_request() {
        let server = MockServer::start(vec![models(HY, "text")]).await;
        let status = probe(
            &target(Role::Translation, server.base_url("/v1"), HY),
            false,
        )
        .await;
        assert_eq!(status.state, State::Ready);
        assert_eq!(status.reason, None);
        assert_eq!(server.requests().len(), 1);
        assert_eq!(server.requests()[0].path, "/v1/models");
    }

    #[tokio::test]
    async fn a_failing_test_request_is_not_ready() {
        let server = MockServer::start(vec![
            models(HY, "text"),
            Reply::json(500, json!({ "error": { "message": "boom" } })),
        ])
        .await;
        let status = probe(&target(Role::Translation, server.base_url("/v1"), HY), true).await;
        assert_eq!(status.state, State::NotReady);
        assert!(status.reason.unwrap().contains("boom"));
    }

    #[tokio::test]
    async fn a_working_test_translation_is_ready() {
        let server = MockServer::start(vec![models(HY, "text"), completion("สวัสดีตอนเช้า")]).await;
        let status = probe(&target(Role::Translation, server.base_url("/v1"), HY), true).await;
        assert_eq!(status.state, State::Ready);
        assert_eq!(server.requests()[1].path, "/v1/chat/completions");
    }

    #[tokio::test]
    async fn an_audio_server_serves_its_alias_by_capability() {
        let server = MockServer::start(vec![
            models(
                "mlx-community/nemotron-3.5-asr-streaming-0.6b",
                "audio.transcription",
            ),
            Reply::json(200, json!({ "text": "" })),
        ])
        .await;
        let status = probe(
            &target(Role::Asr, server.base_url("/v1"), "nemotron-asr"),
            true,
        )
        .await;
        assert_eq!(status.state, State::Ready);
        assert_eq!(server.requests()[1].path, "/v1/audio/transcriptions");
    }

    #[tokio::test]
    async fn a_speech_server_that_cannot_speak_is_not_ready() {
        let server = MockServer::start(vec![
            models("mlx-community/Kokoro-82M-bf16", "audio.speech"),
            Reply::json(500, json!({})),
        ])
        .await;
        let status = probe(&target(Role::Tts, server.base_url("/v1"), "kokoro"), true).await;
        assert_eq!(status.state, State::NotReady);
        assert_eq!(server.requests()[1].path, "/v1/audio/speech");
    }

    #[test]
    fn the_wire_shape_is_camel_case_with_snake_case_names() {
        let status = Status {
            role: Role::Asr,
            base_url: "http://x/v1".into(),
            model: "m".into(),
            state: State::NotRunning,
            reason: Some("connection refused".into()),
        };
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            json!({ "role": "asr", "baseUrl": "http://x/v1", "model": "m", "state": "not_running", "reason": "connection refused" })
        );
    }

    /// `cargo test live_local_servers -- --ignored --nocapture` with the servers running.
    #[tokio::test]
    #[ignore = "needs the local servers on :15000, :15001 and :15002"]
    async fn live_servers_are_ready() {
        let targets = [
            target(Role::Translation, "http://localhost:15000/v1".into(), HY),
            target(
                Role::Asr,
                "http://127.0.0.1:15001/v1".into(),
                "nemotron-asr",
            ),
            target(Role::Tts, "http://127.0.0.1:15002/v1".into(), "kokoro"),
        ];
        for target in &targets {
            let status = probe(target, true).await;
            println!("{status:?}");
            assert_eq!(status.state, State::Ready, "{status:?}");
        }
    }
}
