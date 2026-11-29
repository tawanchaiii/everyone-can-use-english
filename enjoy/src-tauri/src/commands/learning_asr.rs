//! `learningAsr` namespace (`src/main/learning-asr/ipc.ts`): `learning-asr-start`,
//! `learning-asr-cancel` and the `learning-asr-progress` events.
//!
//! Ported: request validation, profile check, provider selection from user settings
//! (local server, MAI Transcribe, OpenAI; Cloudflare once its token can be decrypted),
//! trusted-cache audio, one provider request for the whole WAV, error codes, progress
//! and cancellation.
//!
//! Not ported: everything after the provider answers. `createLearningAsrService` windows
//! long audio, aligns the text to words with echogarden (W5.1), checks speech coverage and
//! builds the study timeline. [`align_and_build_timeline`] is that seam; it answers
//! `not_ported:learning-asr-align`, so a successful provider call ends the job there.

use crate::asr::{AsrError, Format, Options, Provider, Transcript};
use crate::backend::Backend;
use crate::commands::user_settings;
use crate::ipc::{IpcResult, json, not_ported};
use crate::media::paths::MediaPaths;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::Notify;

const START: &str = "learning-asr-start";
const CANCEL: &str = "learning-asr-cancel";
const PROGRESS: &str = "learning-asr-progress";
const CACHE_URL_PREFIX: &str = "enjoy://library/cache/";
const LOCAL_ASR_DEFAULT_URL: &str = "http://127.0.0.1:15001/v1";
const LOCAL_ASR_DEFAULT_MODEL: &str = "nemotron-asr";

/// Running jobs, `jobs` in ipc.ts: one at a time, cancellable by id.
static JOBS: LazyLock<Mutex<HashMap<String, Arc<Notify>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug)]
pub struct Request {
    pub job_id: String,
    pub profile_id: String,
    pub connection_id: String,
    pub audio_url: String,
    pub service: String,
    pub language: String,
}

pub async fn handle(backend: &Backend, channel: &str, args: &[Value]) -> Option<IpcResult> {
    match channel {
        START => Some(start(backend, args.first().unwrap_or(&Value::Null)).await),
        CANCEL => {
            let id = args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let job = JOBS.lock().ok().and_then(|jobs| jobs.get(id).cloned());
            if let Some(job) = &job {
                job.notify_one();
            }
            Some(json(job.is_some()))
        }
        _ => None,
    }
}

fn failure(error: &AsrError) -> IpcResult {
    Ok(json!({ "ok": false, "error": { "code": error.code } }))
}

fn code(code: &'static str, message: &str) -> AsrError {
    AsrError {
        code,
        message: message.into(),
        retry_after_ms: None,
    }
}

/// `validateRequest`.
pub fn validate_request(raw: &Value) -> Result<Request, AsrError> {
    let text = |field: &str| {
        raw.get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    let context_id = |field: &str| {
        raw.get(field)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 200)
            .map(str::to_string)
    };
    let job_id = text("jobId");
    let language = text("language");
    let service = text("service");
    let valid_job = (8..=128).contains(&job_id.len())
        && job_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let valid_service = matches!(
        service.as_str(),
        "cloudflare_workers_ai"
            | "mai_transcribe"
            | "openai"
            | "azure_mai"
            | "azure_speech"
            | "local_server"
    );
    let (Some(profile_id), Some(connection_id)) =
        (context_id("profileId"), context_id("connectionId"))
    else {
        return Err(code(
            "asr_model_unsupported",
            "Invalid learning transcription request.",
        ));
    };
    if !valid_job || text("audioUrl").is_empty() || !valid_service || !valid_language(&language) {
        return Err(code(
            "asr_model_unsupported",
            "Invalid learning transcription request.",
        ));
    }
    Ok(Request {
        job_id,
        profile_id,
        connection_id,
        audio_url: text("audioUrl"),
        service,
        language,
    })
}

/// `^[a-zA-Z]{2,3}(?:-[a-zA-Z0-9]{2,8})*$`
fn valid_language(value: &str) -> bool {
    let mut parts = value.split('-');
    let primary = parts.next().unwrap_or_default();
    (2..=3).contains(&primary.len())
        && primary.chars().all(|c| c.is_ascii_alphabetic())
        && parts.all(|part| {
            (2..=8).contains(&part.len()) && part.chars().all(|c| c.is_ascii_alphanumeric())
        })
}

async fn start(backend: &Backend, raw: &Value) -> IpcResult {
    let request = match validate_request(raw) {
        Ok(request) => request,
        Err(error) => return failure(&error),
    };
    let connected = match backend.connected().await {
        Ok(connected)
            if connected.profile_id == request.profile_id
                && connected.connection_id == request.connection_id =>
        {
            connected
        }
        _ => {
            return failure(&code("asr_cancelled", "The learning profile changed."));
        }
    };
    let cancel = Arc::new(Notify::new());
    {
        let Ok(mut jobs) = JOBS.lock() else {
            return failure(&code("asr_failed", "Learning transcription failed."));
        };
        // A single owner cannot saturate providers or race checkpoints with duplicate work.
        if !jobs.is_empty() {
            return failure(&code("asr_failed", "A transcription is already running."));
        }
        jobs.insert(request.job_id.clone(), cancel.clone());
    }
    let outcome = tokio::select! {
        outcome = run(backend, &connected, &request) => outcome,
        () = cancel.notified() => Ok(Err(code("asr_cancelled", "Transcription cancelled."))),
    };
    if let Ok(mut jobs) = JOBS.lock() {
        jobs.remove(&request.job_id);
    }
    match outcome {
        Ok(Ok(result)) => json(result),
        Ok(Err(error)) => failure(&error),
        Err(error) => Err(error),
    }
}

/// The inner `Err` is a `LearningAsrError`; the outer one is a plain IPC error (`not_ported`).
async fn run(
    backend: &Backend,
    connected: &crate::backend::Connected,
    request: &Request,
) -> Result<Result<Value, AsrError>, String> {
    let progress = |stage: &str, completed: u32, total: u32, percent: u32| {
        (backend.events)(
            PROGRESS,
            vec![json!({
                "jobId": request.job_id, "stage": stage, "completed": completed,
                "total": total, "percent": percent, "resumed": 0,
            })],
        );
    };
    let provider = match provider_for(connected, request).await? {
        Ok(provider) => provider,
        Err(error) => return Ok(Err(error)),
    };
    let paths = MediaPaths::from_backend(backend)?;
    let wav = match trusted_audio(&paths, &request.audio_url) {
        Ok(wav) => wav,
        Err(error) => return Ok(Err(error)),
    };
    let Some(duration) = wav_duration(&wav) else {
        return Ok(Err(code(
            "asr_invalid_audio",
            "A valid PCM WAV is required.",
        )));
    };
    progress("preparing", 0, 1, 0);
    progress("recognizing", 0, 1, 3);
    let language = request.language.split('-').next().unwrap_or("en");
    let options = Options {
        format: Format::Wav,
        language,
        duration,
    };
    let transcript = match provider.transcribe(&wav, &options).await {
        Ok(transcript) => transcript,
        Err(error) => return Ok(Err(error)),
    };
    progress("aligning", 0, 1, 35);
    align_and_build_timeline(&provider, &transcript, language, duration).map(Ok)
}

/// W5.1 seam: word alignment (echogarden replacement), speech-coverage repair and
/// `buildStudyTimeline`. Until it lands, the transcript the server returned goes no further.
fn align_and_build_timeline(
    _provider: &Provider,
    _transcript: &Transcript,
    _language: &str,
    _duration: f64,
) -> Result<Value, String> {
    Err(not_ported("learning-asr-align"))
}

async fn provider_for(
    connected: &crate::backend::Connected,
    request: &Request,
) -> Result<Result<Provider, AsrError>, String> {
    let setting = |key: &'static str| async move { user_settings::get(connected, key).await };
    let field = |value: &Value, name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    Ok(match request.service.as_str() {
        // ADR-004: the Azure SDK providers are dropped; Electron's missing credentials answer asr_auth.
        "azure_mai" | "azure_speech" => {
            Err(code("asr_auth", "Azure Speech credentials are required."))
        }
        "cloudflare_workers_ai" => {
            let saved = setting("cloudflare_transcribe").await?;
            // shortcut: the token is an Electron safeStorage blob (Keychain-derived AES); not decrypted here.
            if !field(&saved, "encryptedToken").is_empty() {
                return Err(not_ported("learning-asr-start:cloudflare_token"));
            }
            Provider::cloudflare(&field(&saved, "baseUrl"), None)
        }
        "mai_transcribe" => {
            let saved = setting("openrouter").await?;
            Ok(Provider::mai(&field(&saved, "key")))
        }
        "openai" => {
            let saved = setting("openai").await?;
            let base_url = field(&saved, "baseUrl");
            Provider::openai(
                &field(&saved, "key"),
                Some(base_url.as_str()),
                &field(&saved, "transcriptionModel"),
            )
        }
        _ => {
            let saved = setting("local_asr_server").await?;
            let or = |value: String, default: &str| {
                if value.is_empty() {
                    default.to_string()
                } else {
                    value
                }
            };
            Provider::local_server(
                &or(field(&saved, "baseUrl"), LOCAL_ASR_DEFAULT_URL),
                &or(field(&saved, "model"), LOCAL_ASR_DEFAULT_MODEL),
            )
        }
    })
}

/// `trustedAudio`: only a transcoded `.wav` inside the cache folder, between 45 B and 480 MB.
pub fn trusted_audio(paths: &MediaPaths, audio_url: &str) -> Result<Vec<u8>, AsrError> {
    let invalid = |message: &str| code("asr_invalid_audio", message);
    if !audio_url.starts_with(CACHE_URL_PREFIX) {
        return Err(invalid("Only transcoded cache audio is accepted."));
    }
    let file = paths
        .enjoy_url_to_path(audio_url)
        .map_err(|_| invalid("Only transcoded cache audio is accepted."))?;
    let (Ok(root), Ok(file)) = (
        paths
            .cache()
            .and_then(|c| c.canonicalize().map_err(|e| e.to_string())),
        Path::new(&file).canonicalize(),
    ) else {
        return Err(invalid("Audio must remain in the trusted cache."));
    };
    let is_wav = file
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"));
    if file == root || !file.starts_with(&root) || !is_wav {
        return Err(invalid("Audio must remain in the trusted cache."));
    }
    let size = std::fs::metadata(&file)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .unwrap_or(0);
    if size <= 44 || size > 480_000_000 {
        return Err(invalid("Audio size is unsupported."));
    }
    std::fs::read(&file).map_err(|_| invalid("Audio size is unsupported."))
}

/// Seconds of PCM in a RIFF/WAVE file, from its `fmt ` and `data` chunks.
pub fn wav_duration(bytes: &[u8]) -> Option<f64> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let (mut offset, mut format) = (12usize, None);
    while offset + 8 <= bytes.len() {
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().ok()?) as usize;
        let body = offset + 8;
        match &bytes[offset..offset + 4] {
            b"fmt " if size >= 16 && body + 16 <= bytes.len() => {
                let tag = u16::from_le_bytes(bytes[body..body + 2].try_into().ok()?);
                let rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().ok()?);
                let align = u16::from_le_bytes(bytes[body + 12..body + 14].try_into().ok()?);
                if tag != 1 || rate == 0 || align == 0 {
                    return None;
                }
                format = Some((rate, align as usize));
            }
            b"data" => {
                let (rate, align) = format?;
                let data = size.min(bytes.len() - body);
                let frames = data / align;
                return (frames > 0).then(|| frames as f64 / rate as f64);
            }
            _ => {}
        }
        offset = body.checked_add(size)?.checked_add(size & 1)?;
    }
    None
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rust/app-cases/ipc/fixtures")
            .join(name);
        std::fs::read(path).unwrap()
    }

    #[test]
    fn reads_the_duration_of_the_fixture_wavs() {
        assert!((wav_duration(&fixture("one-second.wav")).unwrap() - 1.0).abs() < 0.01);
        assert!((wav_duration(&fixture("two-seconds.wav")).unwrap() - 2.0).abs() < 0.01);
        assert_eq!(wav_duration(b"RIFF....WAVE"), None);
        assert_eq!(wav_duration(b"not a wav"), None);
    }

    #[test]
    fn validates_the_start_request_like_ipc_ts() {
        let good = json!({ "jobId": "job-12345678", "profileId": "p", "connectionId": "c",
            "audioUrl": "enjoy://library/cache/a.wav", "service": "local_server", "language": "en-US" });
        assert_eq!(validate_request(&good).unwrap().language, "en-US");
        for (field, value) in [
            ("jobId", json!("short")),
            ("jobId", json!("has space in it")),
            ("service", json!("whisper_cpp")),
            ("language", json!("english")),
            ("language", json!("en_US")),
            ("audioUrl", json!(" ")),
            ("profileId", json!("")),
        ] {
            let mut bad = good.clone();
            bad[field] = value;
            assert_eq!(
                validate_request(&bad).unwrap_err().code,
                "asr_model_unsupported",
                "{field}"
            );
        }
        assert_eq!(
            validate_request(&Value::Null).unwrap_err().code,
            "asr_model_unsupported"
        );
    }

    #[test]
    fn only_wav_files_inside_the_cache_are_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("EnjoyLibrary");
        let cache = library.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../rust/app-cases/ipc/fixtures/one-second.wav"),
            cache.join("ok.wav"),
        )
        .unwrap();
        std::fs::write(cache.join("tiny.wav"), [0u8; 10]).unwrap();
        std::fs::write(cache.join("song.mp3"), [0u8; 100]).unwrap();
        std::fs::write(library.join("outside.wav"), [0u8; 100]).unwrap();
        let paths = MediaPaths {
            user_data: None,
            library,
        };
        assert!(trusted_audio(&paths, "enjoy://library/cache/ok.wav").is_ok());
        for url in [
            "enjoy://library/cache/tiny.wav",
            "enjoy://library/cache/song.mp3",
            "enjoy://library/cache/missing.wav",
            "enjoy://library/cache/../outside.wav",
            "enjoy://library/audios/ok.wav",
            "/etc/hosts",
        ] {
            assert_eq!(
                trusted_audio(&paths, url).unwrap_err().code,
                "asr_invalid_audio",
                "{url}"
            );
        }
    }

    #[tokio::test]
    async fn the_fixture_goes_through_the_local_server_provider() {
        use crate::http::test_http::{MockServer, Reply};
        let wav = fixture("two-seconds.wav");
        let reply = Reply::json(
            200,
            json!({ "text": "hello", "segments": [{ "start": 0, "end": 1.5, "text": "hello" }] }),
        );
        let server = MockServer::start(vec![reply]).await;
        let provider = Provider::local_server(&server.base_url("/v1"), "nemotron-asr").unwrap();
        let options = Options {
            format: Format::Wav,
            language: "en",
            duration: wav_duration(&wav).unwrap(),
        };
        let transcript = provider.transcribe(&wav, &options).await.unwrap();
        assert_eq!(transcript.transcript, "hello");
        let aligned = align_and_build_timeline(&provider, &transcript, "en", 2.0);
        assert_eq!(aligned.unwrap_err(), "not_ported:learning-asr-align");
    }

    /// Live check against the local rapid-mlx servers; run with
    /// `cargo test live_local_servers -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "needs the local servers on :15000, :15001 and :15002"]
    async fn live_local_servers() {
        use crate::commands::translation_engine::translate;
        let engine =
            crate::commands::translation_engine::resolve_engine(&json!({ "enabled": true }));
        println!(
            "translate: {:?}",
            translate("Good morning", "th-TH", &engine).await
        );

        let speech = crate::tts::synthesize_local(
            "http://127.0.0.1:15002/v1",
            "kokoro",
            "af_heart",
            "Hello from Enjoy. This sentence was spoken by Kokoro on a local server.",
            None,
        )
        .await
        .unwrap();
        println!("tts: {} bytes {}", speech.bytes.len(), speech.mime_type);

        let provider = Provider::local_server("http://127.0.0.1:15001/v1", "nemotron-asr").unwrap();
        let wav = fixture("two-seconds.wav");
        let duration = wav_duration(&wav).unwrap();
        let options = Options {
            format: Format::Wav,
            language: "en",
            duration,
        };
        println!(
            "asr fixture wav: {:?}",
            provider.transcribe(&wav, &options).await
        );

        // Round trip: Kokoro speech as a 16 kHz mono WAV back through the ASR server.
        let dir = tempfile::tempdir().unwrap();
        let (mp3, out) = (dir.path().join("s.mp3"), dir.path().join("s.wav"));
        std::fs::write(&mp3, &speech.bytes).unwrap();
        let status = std::process::Command::new("/opt/homebrew/bin/ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(&mp3)
            .args(["-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le"])
            .arg(&out)
            .status()
            .unwrap();
        assert!(status.success());
        let wav = std::fs::read(&out).unwrap();
        let options = Options {
            format: Format::Wav,
            language: "en",
            duration: wav_duration(&wav).unwrap(),
        };
        println!(
            "asr round trip: {:?}",
            provider.transcribe(&wav, &options).await
        );
    }
}
