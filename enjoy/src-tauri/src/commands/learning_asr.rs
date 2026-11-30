//! `learningAsr` namespace (`src/main/learning-asr/ipc.ts`): `learning-asr-start`,
//! `learning-asr-cancel` and the `learning-asr-progress` events.
//!
//! Ported: request validation, profile check, provider selection from user settings
//! (local server, MAI Transcribe, OpenAI; Cloudflare once its token can be decrypted),
//! trusted-cache audio, error codes, progress and cancellation. [`service::transcribe`]
//! runs `service.ts`: the whole-audio attempt, then source windows ([`windows`]) merged at
//! their seams ([`seams`]), with `hasSpeech` from [`speech`].

#[cfg(test)]
mod cases_tests;
mod seams;
mod service;
mod speech;
mod windows;

use crate::alignment::{self, study};
use crate::asr::{AsrError, Provider, Transcript};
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
pub(crate) const LOCAL_ASR_DEFAULT_URL: &str = "http://127.0.0.1:15001/v1";
pub(crate) const LOCAL_ASR_DEFAULT_MODEL: &str = "nemotron-asr";
/// Qwen3-ASR punctuates Chinese, but writes English numbers as digits that local alignment
/// cannot time ("2020", "14%"), so it serves Chinese only (ADR-031).
const LOCAL_ASR_CHINESE_MODEL: &str = "qwen3-asr-0.6b";

/// The local server's model for a request: Chinese media always gets Qwen3-ASR, any other
/// language the saved model or the default.
fn local_asr_model(saved: &str, language: &str) -> String {
    if language
        .get(..2)
        .is_some_and(|l| l.eq_ignore_ascii_case("zh"))
    {
        LOCAL_ASR_CHINESE_MODEL.into()
    } else if saved.is_empty() {
        LOCAL_ASR_DEFAULT_MODEL.into()
    } else {
        saved.into()
    }
}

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
    let mut body = json!({ "code": error.code });
    if let Some((start, end)) = error.range {
        body["startTime"] = json!(start);
        body["endTime"] = json!(end);
    }
    Ok(json!({ "ok": false, "error": body }))
}

pub(super) fn code(code: &'static str, message: &str) -> AsrError {
    AsrError {
        code,
        message: message.into(),
        retry_after_ms: None,
        range: None,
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
        Ok(Ok(result)) => Ok(json!({ "ok": true, "result": result })),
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
    let provider = match provider_for(connected, request).await? {
        Ok(provider) => provider,
        Err(error) => return Ok(Err(error)),
    };
    let paths = MediaPaths::from_backend(backend)?;
    let wav = match trusted_audio(&paths, &request.audio_url) {
        Ok(wav) => wav,
        Err(error) => return Ok(Err(error)),
    };
    let progress = |stage: &str, completed: usize, total: usize, percent: f64| {
        (backend.events)(
            PROGRESS,
            vec![json!({
                "jobId": request.job_id, "stage": stage, "completed": completed,
                "total": total, "percent": percent, "resumed": 0,
            })],
        );
    };
    Ok(service::transcribe(&provider, &wav, &request.language, &progress).await)
}

struct Block {
    start_sample: usize,
    end_sample: usize,
    text: String,
}

/// `planTranscriptAlignment`: merge overlapping provider segments, group them into blocks of
/// at most 45 s, and pad each block by up to 0.4 s (at most half the gap to a neighbor).
fn plan_transcript_alignment(result: &Transcript, pcm: &PcmWav<'_>) -> Option<Vec<Block>> {
    let duration = pcm.duration();
    let joined: Vec<&str> = result.segments.iter().map(|s| s.text.as_str()).collect();
    if result.segments.is_empty() || !study::equal_text(&result.transcript, &joined.join(" ")) {
        return None;
    }
    let (mut previous_start, mut previous_end) = (0.0, 0.0);
    let mut components: Vec<(f64, f64, String)> = Vec::new();
    for segment in &result.segments {
        if segment.start < previous_start - 0.03
            || segment.end < previous_end - 0.03
            || segment.end > duration + 0.05
            || segment.end - segment.start > 60.0
        {
            return None;
        }
        // Overlapping edges stay in one block so their words are still validated strictly.
        match components.last_mut() {
            Some(last) if segment.start < last.1 - 0.03 => {
                last.1 = last.1.max(segment.end);
                last.2 = format!("{} {}", last.2, segment.text);
                if last.1 - last.0 > 60.0 {
                    return None;
                }
            }
            _ => components.push((segment.start, segment.end, segment.text.clone())),
        }
        previous_start = segment.start;
        previous_end = segment.end;
    }
    let mut groups: Vec<(f64, f64, String)> = Vec::new();
    for (start, end, text) in components {
        match groups.last_mut() {
            Some(last) if end - last.0 <= 45.0 => {
                last.1 = end;
                last.2 = format!("{} {text}", last.2);
            }
            _ => groups.push((start, end, text)),
        }
    }
    let rate = f64::from(pcm.sample_rate);
    let blocks = groups
        .iter()
        .enumerate()
        .map(|(i, (start, end, text))| {
            let from = match i.checked_sub(1) {
                Some(previous) => (start - 0.4).max((groups[previous].1 + start) / 2.0),
                None => (start - 0.4).max(0.0),
            };
            let to = match groups.get(i + 1) {
                Some(next) => (end + 0.4).min((end + next.0) / 2.0),
                None => duration.min(end + 0.4),
            };
            Block {
                start_sample: (from * rate).round().max(0.0) as usize,
                end_sample: pcm.frames.min((to * rate).round().max(0.0) as usize),
                text: text.clone(),
            }
        })
        .collect();
    Some(blocks)
}

/// The WAV as 16 kHz mono samples, as echogarden's ffmpeg decode gives them: read directly
/// when it already is 16 kHz mono, otherwise decoded by ffmpeg.
fn decode_16k_mono(wav: &[u8], pcm: &PcmWav<'_>) -> Result<Vec<f32>, String> {
    if pcm.sample_rate == alignment::SAMPLE_RATE as u32 && pcm.channels == 1 {
        return Ok(pcm
            .data
            .chunks_exact(2)
            .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0)
            .collect());
    }
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(crate::media::binaries::ffmpeg()?)
        .args([
            "-v", "error", "-i", "pipe:0", "-f", "f32le", "-ac", "1", "-ar", "16000", "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("ffmpeg has no stdin")?;
    let input = wav.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child
        .wait_with_output()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    let _ = writer.join();
    if !output.status.success() {
        return Err("ffmpeg could not decode the learning audio".into());
    }
    Ok(output
        .stdout
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect())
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
                &local_asr_model(&field(&saved, "model"), &request.language),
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

pub struct PcmWav<'a> {
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: usize,
    /// Interleaved little-endian 16-bit samples.
    pub data: &'a [u8],
}

impl PcmWav<'_> {
    pub fn duration(&self) -> f64 {
        self.frames as f64 / f64::from(self.sample_rate)
    }
}

/// `parsePcmWav`: a RIFF/WAVE file with one `fmt ` (interleaved 16-bit PCM) and one
/// non-empty, frame-aligned `data` chunk, all inside the RIFF size.
pub fn parse_pcm_wav(bytes: &[u8]) -> Option<PcmWav<'_>> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let riff_end = (u32_at(4)? as usize).checked_add(8)?;
    if riff_end < 12 || riff_end > bytes.len() {
        return None;
    }
    let (mut format, mut data, mut cursor) = (None, None, 12);
    while cursor < riff_end {
        let body = cursor.checked_add(8).filter(|&b| b <= riff_end)?;
        let size = u32_at(cursor + 4)? as usize;
        let padded_end = body.checked_add(size)?.checked_add(size % 2)?;
        if padded_end > riff_end {
            return None;
        }
        match &bytes[cursor..cursor + 4] {
            b"fmt " if format.is_none() => format = Some((body, size)),
            b"data" if data.is_none() => data = Some((body, size)),
            b"fmt " | b"data" => return None,
            _ => {}
        }
        cursor = padded_end;
    }
    let ((format, format_size), (data, data_size)) = (format?, data?);
    let (tag, channels, sample_rate) = (u16_at(format)?, u16_at(format + 2)?, u32_at(format + 4)?);
    let (byte_rate, block_align, bits) = (
        u32_at(format + 8)?,
        u16_at(format + 12)?,
        u16_at(format + 14)?,
    );
    if format_size < 16
        || tag != 1
        || channels < 1
        || sample_rate < 1
        || bits != 16
        || block_align != channels * 2
        || byte_rate != sample_rate * u32::from(block_align)
        || data_size == 0
        || data_size % usize::from(block_align) != 0
    {
        return None;
    }
    Some(PcmWav {
        sample_rate,
        channels,
        frames: data_size / usize::from(block_align),
        data: &bytes[data..data + data_size],
    })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use crate::asr::{Format, Options};

    fn fixture(name: &str) -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rust/app-cases/ipc/fixtures")
            .join(name);
        std::fs::read(path).unwrap()
    }

    #[test]
    fn reads_the_duration_of_the_fixture_wavs() {
        let duration = |bytes: &[u8]| parse_pcm_wav(bytes).map(|pcm| pcm.duration());
        assert!((duration(&fixture("one-second.wav")).unwrap() - 1.0).abs() < 0.01);
        assert!((duration(&fixture("two-seconds.wav")).unwrap() - 2.0).abs() < 0.01);
        assert_eq!(duration(b"RIFF....WAVE"), None);
        assert_eq!(duration(b"not a wav"), None);
    }

    #[test]
    fn chinese_media_uses_qwen_and_other_languages_keep_the_saved_model() {
        assert_eq!(local_asr_model("", "zh-CN"), "qwen3-asr-0.6b");
        assert_eq!(local_asr_model("my-model", "ZH-tw"), "qwen3-asr-0.6b");
        assert_eq!(local_asr_model("", "en-US"), "nemotron-asr");
        assert_eq!(local_asr_model("my-model", "en-US"), "my-model");
        assert_eq!(local_asr_model("", ""), "nemotron-asr");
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

    /// Runs a recorded speech clip through `service::transcribe` with the local server provider,
    /// mocked to answer the clip's transcript as one segment to every request.
    async fn study_timeline_for(name: &str) -> (f64, Result<Value, AsrError>) {
        use crate::http::test_http::{MockServer, Reply};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/alignment");
        let wav = std::fs::read(dir.join(format!("{name}.wav"))).unwrap();
        let cases: Value =
            serde_json::from_slice(&std::fs::read(dir.join("cases.json")).unwrap()).unwrap();
        let case = cases
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap();
        let text = case["transcript"].as_str().unwrap();
        let duration = parse_pcm_wav(&wav).unwrap().duration();
        let segments = json!([{ "start": 0.0, "end": duration, "text": text }]);
        let reply = Reply::json(200, json!({ "text": text, "segments": segments }));
        let server = MockServer::start(vec![reply]).await;
        let provider = Provider::local_server(&server.base_url("/v1"), "nemotron-asr").unwrap();
        let result = service::transcribe(&provider, &wav, "en", &|_, _, _, _| {}).await;
        (duration, result)
    }

    #[tokio::test]
    async fn the_fixture_goes_through_the_local_server_provider_into_a_study_timeline() {
        let (duration, result) = study_timeline_for("kokoro-morning").await;
        let result = result.unwrap();
        assert_eq!(result["engine"], "local_server");
        assert_eq!(result["validation"]["transport"], "whole");
        let sentences = result["timeline"].as_array().unwrap();
        let texts: Vec<&str> = sentences
            .iter()
            .map(|s| s["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            texts,
            [
                "Good morning. ",
                "Let us practice speaking English together. ",
                "Reading aloud every day builds confidence."
            ]
        );
        let words: Vec<&Value> = sentences
            .iter()
            .flat_map(|s| s["timeline"].as_array().unwrap())
            .collect();
        assert_eq!(words.len(), 14);
        assert_eq!(words[1]["text"], "morning.");
        // The word times are the ones echogarden recorded for this clip.
        assert_eq!(
            (words[1]["startTime"].as_f64().unwrap() * 1e6).round(),
            450_063.0
        );
        let mut previous_end = 0.0;
        for word in words {
            let (start, end) = (
                word["startTime"].as_f64().unwrap(),
                word["endTime"].as_f64().unwrap(),
            );
            assert!(
                start + 1e-6 >= previous_end && end > start && end <= duration,
                "{word}"
            );
            assert_eq!(word["timeline"][0]["type"], "token", "{word}");
            previous_end = end;
        }
    }

    /// `learning-asr-start` through the IPC dispatcher answers `{ok, result}` like ipc.ts.
    #[tokio::test]
    async fn the_start_channel_wraps_the_result_like_ipc_ts() {
        use crate::http::test_http::{MockServer, Reply};
        use crate::ipc::dispatch_backend;
        use crate::settings::SettingsStore;
        let tmp = tempfile::tempdir().unwrap();
        let library = tmp.path().join("EnjoyLibrary");
        std::fs::create_dir_all(library.join("cache")).unwrap();
        let clip = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rust/app-cases/alignment/kokoro-morning.wav");
        std::fs::copy(&clip, library.join("cache/morning.wav")).unwrap();
        let settings = SettingsStore::new(&tmp.path().join("settings"));
        settings
            .set("library", json!(library.display().to_string()))
            .unwrap();
        settings
            .set("user", json!({"id": "local", "name": "Local"}))
            .unwrap();
        let backend = Backend::new(settings, tmp.path().join("Documents"), Box::new(|_, _| {}));
        let call = |channel: &'static str, args: Vec<Value>| {
            let backend = &backend;
            async move { dispatch_backend(backend, channel, &args).await.unwrap() }
        };
        let connected = call("db-connect", vec![]).await.unwrap();
        let text = "Good morning. Let us practice speaking English together. Reading aloud every day builds confidence.";
        let duration = parse_pcm_wav(&std::fs::read(&clip).unwrap())
            .unwrap()
            .duration();
        let segments = json!([{ "start": 0.0, "end": duration, "text": text }]);
        let server = MockServer::start(vec![Reply::json(
            200,
            json!({ "text": text, "segments": segments }),
        )])
        .await;
        let saved = json!({ "baseUrl": server.base_url("/v1"), "model": "nemotron-asr" });
        call("user-settings-set", vec![json!("local_asr_server"), saved])
            .await
            .unwrap();
        let request = json!({
            "jobId": "job-12345678", "profileId": connected["profileId"],
            "connectionId": connected["connectionId"],
            "audioUrl": "enjoy://library/cache/morning.wav", "service": "local_server", "language": "en-US",
        });
        let response = call("learning-asr-start", vec![request]).await.unwrap();
        assert_eq!(response["ok"], true, "{response}");
        assert_eq!(response["result"]["validation"]["transport"], "whole");
        assert_eq!(response["result"]["transcript"], text);
    }

    #[tokio::test]
    async fn every_recorded_clip_yields_a_study_timeline() {
        let mut repaired = Vec::new();
        // kokoro-numbers is checked below: echogarden rewrites "$5 million" into other words, so
        // the text check fails before timing matters (Electron sent it to whisper; ADR-021).
        for name in [
            "video-intro",
            "video-date",
            "video-horse",
            "video-scores",
            "kokoro-questions",
            "kokoro-morning",
        ] {
            let (_, result) = study_timeline_for(name).await;
            let result = result.unwrap_or_else(|error| panic!("{name}: {error:?}"));
            if result["validation"]["repairedAlignmentWindows"]
                .as_u64()
                .unwrap_or(0)
                > 0
            {
                repaired.push(name);
            }
        }
        println!("repaired: {repaired:?}");
        let (_, numbers) = study_timeline_for("kokoro-numbers").await;
        assert_eq!(numbers.unwrap_err().code, "asr_review_required");
    }

    #[tokio::test]
    async fn a_word_espeak_speaks_inside_its_neighbor_is_repaired() {
        // eSpeak gives "a" in "at a time" no audio of its own, so DTW maps it to zero length.
        // Electron fell back to the whisper engine (ADR-004); Rust repairs the ranges (ADR-021).
        let (duration, result) = study_timeline_for("kokoro-questions").await;
        let result = result.unwrap();
        assert!(
            result["validation"]["repairedAlignmentWindows"]
                .as_u64()
                .unwrap_or(0)
                >= 1
        );
        assert!(result["duration"].as_f64().unwrap() <= duration + 1e-9);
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

        let provider =
            Provider::local_server(LOCAL_ASR_DEFAULT_URL, LOCAL_ASR_DEFAULT_MODEL).unwrap();
        let wav = fixture("two-seconds.wav");
        let duration = parse_pcm_wav(&wav).unwrap().duration();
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
            duration: parse_pcm_wav(&wav).unwrap().duration(),
        };
        println!(
            "asr round trip: {:?}",
            provider.transcribe(&wav, &options).await
        );
    }

    /// Live windowed run of a long 16 kHz WAV through `service::transcribe` and the local server:
    /// `ENJOY_LIVE_WAV=<wav> [ENJOY_LIVE_LANGUAGE=<code>] [ENJOY_LIVE_URL=<base>] [ENJOY_LIVE_MODEL=<id>] cargo test live_windowed -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "needs the local ASR server on :15001 and ENJOY_LIVE_WAV"]
    async fn live_windowed_recognition() {
        let wav = std::fs::read(std::env::var("ENJOY_LIVE_WAV").unwrap()).unwrap();
        let url = std::env::var("ENJOY_LIVE_URL").unwrap_or_else(|_| LOCAL_ASR_DEFAULT_URL.into());
        let language = std::env::var("ENJOY_LIVE_LANGUAGE").unwrap_or_else(|_| "en-US".into());
        let model =
            std::env::var("ENJOY_LIVE_MODEL").unwrap_or_else(|_| local_asr_model("", &language));
        let provider = Provider::local_server(&url, &model).unwrap();
        let pcm = parse_pcm_wav(&wav).unwrap();
        let duration = pcm.duration();
        let plan = windows::plan_audio_windows(&pcm);
        for w in &plan {
            let s = |sample: usize| sample as f64 / f64::from(pcm.sample_rate);
            println!(
                "window {} {:.2}-{:.2} s (core {:.2}-{:.2}, {:?})",
                w.index,
                s(w.start_sample),
                s(w.end_sample),
                s(w.core_start_sample),
                s(w.core_end_sample),
                w.cut_kind
            );
        }
        let stages = Mutex::new(Vec::new());
        let started = std::time::Instant::now();
        let result = service::transcribe(
            &provider,
            &wav,
            &language,
            &|stage, done, total, percent| {
                println!(
                    "{:>6.1} s {stage} {done}/{total} {percent:.1}%",
                    started.elapsed().as_secs_f64()
                );
                stages.lock().unwrap().push(stage.to_string());
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{error:?}"));
        let words: Vec<alignment::Entry> = result["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|sentence| sentence["timeline"].as_array().unwrap().clone())
            .map(|word| serde_json::from_value(word).unwrap())
            .collect();
        let transcript = result["transcript"].as_str().unwrap();
        study::validate_study_words(&words, transcript, duration).unwrap();
        let repairing = stages
            .lock()
            .unwrap()
            .iter()
            .filter(|s| *s == "repairing")
            .count();
        println!(
            "duration {duration:.3} s, {} windows, {} seams, {repairing} needed a bridge, words {}, validate_study_words passed, {:.1} s",
            plan.len(),
            plan.len().saturating_sub(1),
            words.len(),
            started.elapsed().as_secs_f64()
        );
        for word in words.iter().take(8) {
            println!(
                "word {:?} {:.2}-{:.2}",
                word.text, word.start_time, word.end_time
            );
        }
        println!("validation {}", result["validation"]);
        println!("transcript {transcript}");
        // Chinese is short enough for the whole path, which the local server prefers.
        let transport = result["validation"]["transport"].as_str().unwrap();
        assert!(transport == "windows" || (language.starts_with("zh") && transport == "whole"));
    }
}
