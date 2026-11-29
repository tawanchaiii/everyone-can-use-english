//! `learningAsr` namespace (`src/main/learning-asr/ipc.ts`): `learning-asr-start`,
//! `learning-asr-cancel` and the `learning-asr-progress` events.
//!
//! Ported: request validation, profile check, provider selection from user settings
//! (local server, MAI Transcribe, OpenAI; Cloudflare once its token can be decrypted),
//! trusted-cache audio, one provider request for the whole WAV, error codes, progress
//! and cancellation.
//!
//! After the provider answers, [`align_and_build_timeline`] aligns the transcript to words
//! with the echogarden port (`crate::alignment`, W5.1) and builds the study timeline.
//! Not ported: windowed recognition of long audio, the speech-coverage check (voice
//! activity detection) and the checkpoint store.

use crate::alignment::{self, study};
use crate::asr::{AsrError, Format, Options, Provider, Transcript};
use crate::backend::Backend;
use crate::commands::user_settings;
use crate::ipc::{IpcResult, json, not_ported};
use crate::media::paths::MediaPaths;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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
    let Some(pcm) = parse_pcm_wav(&wav) else {
        return Ok(Err(code(
            "asr_invalid_audio",
            "A valid PCM WAV is required.",
        )));
    };
    let duration = pcm.duration();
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
    align_and_build_timeline(&provider, &transcript, &wav, language, &progress).await
}

/// The whole-audio branch of `createLearningAsrService.transcribe` after recognition: align
/// the transcript in bounded blocks (`planTranscriptAlignment`, `alignStudyWindow`), check
/// the words cover it, and build the study timeline.
///
/// Not ported: the speech-coverage check and its repairs (`findUncoveredSpeech` needs the
/// webrtc and Silero voice activity detectors), so `speechGapCheck` reads `not-run`; and
/// the fallback to windowed recognition when the whole transcript cannot be planned.
async fn align_and_build_timeline(
    provider: &Provider,
    transcript: &Transcript,
    wav: &[u8],
    language: &str,
    progress: &impl Fn(&str, u32, u32, u32),
) -> Result<Result<Value, AsrError>, String> {
    let Some(pcm) = parse_pcm_wav(wav) else {
        return Ok(Err(code(
            "asr_invalid_audio",
            "A valid PCM WAV is required.",
        )));
    };
    let duration = pcm.duration();
    if study::lexical_units(&transcript.transcript).is_empty() {
        return Ok(Err(code(
            "asr_no_speech",
            "No usable speech was recognized.",
        )));
    }
    let Some(blocks) = plan_transcript_alignment(transcript, &pcm) else {
        return Err(not_ported("learning-asr-windows"));
    };
    let samples = Arc::new(decode_16k_mono(wav, &pcm)?);
    let rate = f64::from(pcm.sample_rate);
    let (mut words, mut omitted, mut repaired_windows) = (Vec::new(), 0, 0);
    for (index, block) in blocks.iter().enumerate() {
        let percent = 35 + 55 * index / blocks.len();
        progress(
            "aligning",
            index as u32,
            blocks.len() as u32,
            percent as u32,
        );
        let (start, end) = (
            block.start_sample as f64 / rate,
            block.end_sample as f64 / rate,
        );
        let to_16k = |seconds: f64| (seconds * alignment::SAMPLE_RATE as f64).round() as usize;
        let window = to_16k(start)..to_16k(end).min(samples.len());
        let (samples, text, language) = (samples.clone(), block.text.clone(), language.to_string());
        let aligned = tauri::async_runtime::spawn_blocking(move || {
            let window = samples.get(window).unwrap_or_default();
            study::align_study_window(window, &text, &language, start, end - start)
        })
        .await
        .map_err(|e| e.to_string())?;
        let mut aligned = match aligned {
            Ok(aligned) => aligned,
            Err(error) => return Ok(Err(error)),
        };
        // `isAligned`: the block's words cover its text and stay inside its range.
        let is_aligned = |words: &[alignment::Entry]| {
            words
                .iter()
                .all(|w| w.start_time >= start - 0.001 && w.end_time <= end + 0.001)
                && study::validate_study_words(words, &block.text, duration).is_ok()
        };
        // Electron retried such a block with echogarden's whisper engine; Rust repairs the
        // DTW ranges instead (ADR-021, an intended difference the user approved).
        let repaired = !is_aligned(&aligned.words)
            && study::repair_word_ranges(&mut aligned.words, start, end);
        repaired_windows += usize::from(repaired || aligned.repaired);
        if !is_aligned(&aligned.words) {
            return Ok(Err(code(
                "asr_review_required",
                "Alignment requires review.",
            )));
        }
        words.extend(aligned.words);
        omitted += aligned.omitted_phone_timings;
        let so_far = study::join_word_text(&words);
        if let Err(error) = study::validate_study_words(&words, &so_far, duration) {
            return Ok(Err(error));
        }
    }
    progress("validating", 0, 1, 95);
    let text = &transcript.transcript;
    let timeline = match study::validate_study_words(&words, text, duration)
        .and_then(|()| study::build_study_timeline(&words, text, duration))
    {
        Ok(timeline) => timeline,
        Err(error) => return Ok(Err(error)),
    };
    let (engine, model) = provider.engine_and_model();
    let digest: String = Sha256::digest(wav)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(Ok(json!({
        "engine": engine, "model": model, "transcript": text, "language": language,
        "duration": duration, "timeline": timeline,
        "validation": {
            "version": 1, "sourceSha256": digest, "sourceSamples": pcm.frames,
            "sampleRate": pcm.sample_rate, "transport": "whole", "requestWindows": 1,
            "resumedWindows": 0, "retries": 0, "repairedSeams": 0, "repairedSpeechGaps": 0,
            "repairedAlignmentWindows": repaired_windows, "omittedPhoneTimings": omitted,
            "sourceCoverage": "complete", "textCoverage": "matched", "timestampChecks": "passed",
            "speechGapCheck": "not-run", "recognitionAccuracy": "not-measured",
        },
    })))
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

    /// Runs a recorded speech clip through the local server provider (mocked to answer the
    /// clip's transcript as one segment) and the align step.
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
        let options = Options {
            format: Format::Wav,
            language: "en",
            duration,
        };
        let transcript = provider.transcribe(&wav, &options).await.unwrap();
        assert_eq!(transcript.transcript, text);
        let result = align_and_build_timeline(&provider, &transcript, &wav, "en", &|_, _, _, _| {});
        (duration, result.await.unwrap())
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

        let provider = Provider::local_server("http://127.0.0.1:15001/v1", "nemotron-asr").unwrap();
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
}
