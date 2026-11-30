//! `createLearningAsrService().transcribe` (`src/main/learning-asr/service.ts`): the whole-audio
//! attempt for providers that prefer it, then recognition in source windows with seam merges,
//! bridge repairs and the resume from the whole attempt's aligned prefix.
//!
//! Not ported: the checkpoint store (`resumedWindows` stays 0) and the speech-coverage check
//! with its repairs (`findSpeechGaps` needs the YAMNet music classifier too), so
//! `speechGapCheck` reads `not-run`. The whole attempt uploads the WAV where Electron uploads
//! `prepareCloudflareAudio`'s 64 kb/s mp3, as the earlier port did.

use super::seams::{Reason, SeamBounds, SeamMerge, merge_aligned_windows};
use super::windows::{AudioWindow, Range, encode_pcm_window, plan_audio_windows};
use super::{PcmWav, code, decode_16k_mono, parse_pcm_wav, plan_transcript_alignment, speech};
use crate::alignment::{self, Entry, Kind, study};
use crate::asr::{AsrError, Format, Options, Provider, Transcript};
use crate::commands::echogarden::encode_wave;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

const TRANSIENT: [&str; 3] = ["asr_network", "asr_timeout", "asr_rate_limit"];
const RECOVERABLE_WHOLE: [&str; 6] = [
    "asr_network",
    "asr_timeout",
    "asr_invalid_audio",
    "asr_invalid_response",
    "asr_review_required",
    "asr_no_speech",
];

/// `onProgress(stage, completed, total, percent)`; percent never decreases.
pub type Emit<'a> = &'a (dyn Fn(&str, usize, usize, f64) + Sync);
type Step<T> = Result<T, AsrError>;

#[derive(Default)]
struct Aligned {
    words: Vec<Entry>,
    omitted: usize,
}

#[derive(Default)]
struct Metrics {
    request_windows: usize,
    retries: usize,
    repaired_seams: usize,
    repaired_alignment_windows: usize,
    omitted_phone_timings: usize,
}

/// The whole attempt's aligned blocks so far: `aligned[..len]`, ending at `end` (sample frames).
#[derive(Clone, Copy)]
struct Prefix {
    len: usize,
    end: usize,
    omitted: usize,
}

fn failed(error: impl std::fmt::Display) -> AsrError {
    eprintln!("[learning-asr] {error}");
    code("asr_failed", "Learning transcription failed.")
}

fn at(mut error: AsrError, start: f64, end: f64) -> AsrError {
    error.range = Some((start, end));
    error
}

/// `validTranscript`.
fn valid_transcript(result: &Transcript) -> bool {
    !study::lexical_units(&result.transcript).is_empty()
        && result
            .segments
            .iter()
            .all(|s| s.start.is_finite() && s.end.is_finite() && s.start >= 0.0 && s.end > s.start)
}

pub struct Seam {
    pub overlap_start: usize,
    pub overlap_end: usize,
    pub boundary: usize,
}

/// `planSeamGeometry`: the nominal overlap, or after a resume from the whole attempt's prefix
/// the actual shared range, centred and at most as wide as the nominal one.
pub fn plan_seam_geometry(previous: Range, window: &AudioWindow, resumed: bool) -> Seam {
    let nominal = Seam {
        overlap_start: window.start_sample,
        overlap_end: previous.end,
        boundary: window.core_start_sample,
    };
    let actual_start = previous.start.max(window.start_sample);
    let actual_end = previous.end.min(window.end_sample);
    if !resumed || actual_end <= actual_start {
        return nominal;
    }
    let boundary = (actual_start + actual_end) / 2;
    let nominal_half = window.core_start_sample.saturating_sub(window.start_sample);
    let half = nominal_half.min((actual_end - actual_start) / 2);
    if half < 1 {
        return Seam {
            overlap_start: actual_start,
            overlap_end: actual_end,
            boundary,
        };
    }
    Seam {
        overlap_start: boundary - half,
        overlap_end: boundary + half,
        boundary,
    }
}

struct Job<'a> {
    provider: &'a Provider,
    pcm: PcmWav<'a>,
    /// The source at 16 kHz mono, for alignment and voice activity detection.
    samples: Arc<Vec<f32>>,
    language: String,
    rate: f64,
    duration: f64,
    metrics: Metrics,
    last_request_at: Option<Instant>,
    max_progress: f64,
    emit: Emit<'a>,
}

impl Job<'_> {
    fn progress(&mut self, stage: &str, completed: usize, total: usize, percent: f64) {
        self.max_progress = self.max_progress.max(percent.min(99.0));
        (self.emit)(stage, completed, total, self.max_progress);
    }

    fn seconds(&self, sample: usize) -> f64 {
        sample as f64 / self.rate
    }

    /// The 16 kHz samples of a source range.
    fn samples_of(&self, range: Range) -> std::ops::Range<usize> {
        let to_16k =
            |sample: usize| (self.seconds(sample) * alignment::SAMPLE_RATE as f64).round() as usize;
        let end = to_16k(range.end).min(self.samples.len());
        to_16k(range.start).min(end)..end
    }

    /// Silence is accepted only at the PCM noise floor, never from a VAD decision.
    fn digitally_silent(&self, range: Range) -> bool {
        let block = usize::from(self.pcm.channels) * 2;
        let bytes = self
            .pcm
            .data
            .get(range.start * block..range.end * block)
            .unwrap_or_default();
        bytes
            .chunks_exact(2)
            .all(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs() <= 2)
    }

    /// `recognize`: one provider request with up to two retries of transient failures.
    async fn recognize(&mut self, audio: &[u8], format: Format, seconds: f64) -> Step<Transcript> {
        let mut attempt = 0u32;
        loop {
            if let Some(last) = self.last_request_at {
                let interval = self.provider.min_request_interval();
                tokio::time::sleep(interval.saturating_sub(last.elapsed())).await;
            }
            self.last_request_at = Some(Instant::now());
            self.metrics.request_windows += 1;
            let options = Options {
                format,
                language: &self.language,
                duration: seconds,
            };
            let result = self.provider.transcribe(audio, &options).await;
            let error = match result {
                Ok(result) if valid_transcript(&result) => return Ok(result),
                Ok(_) => code("asr_invalid_response", "Transcript response is invalid."),
                Err(error) => error,
            };
            if !TRANSIENT.contains(&error.code) || attempt >= 2 {
                return Err(error);
            }
            self.metrics.retries += 1;
            let jitter = RandomState::new().hash_one(attempt) % 250;
            let backoff = (1000u64 << attempt) + jitter;
            let wait = error.retry_after_ms.unwrap_or(0).max(backoff);
            tokio::time::sleep(Duration::from_millis(wait)).await;
            attempt += 1;
        }
    }

    /// `align`: local forced alignment of `text` inside `range`, which its words must cover.
    async fn align(&mut self, range: Range, text: &str) -> Step<Aligned> {
        let (start, end) = (self.seconds(range.start), self.seconds(range.end));
        let window = self.samples_of(range);
        let (samples, owned, language) = (
            self.samples.clone(),
            text.to_string(),
            self.language.clone(),
        );
        let aligned = if language == "zh" && self.provider.can_force_align() {
            // eSpeak and DTW cannot time Chinese: the server's aligner times each character
            // and jieba groups them into words (ADR-032).
            let wav =
                encode_wave(&[samples[window].to_vec()], alignment::SAMPLE_RATE).map_err(failed)?;
            let segments = self
                .provider
                .force_align(&wav, &owned, &language)
                .await
                .map_err(|mut error| {
                    error.range.get_or_insert((start, end));
                    error
                })?;
            let tokens: Vec<Entry> = segments
                .into_iter()
                .map(|s| Entry {
                    kind: Kind::Word,
                    text: s.text,
                    start_time: s.start,
                    end_time: s.end,
                    timeline: Vec::new(),
                    offsets: None,
                })
                .collect();
            tauri::async_runtime::spawn_blocking(move || {
                study::align_study_tokens(&tokens, &owned, start, end - start)
            })
            .await
        } else {
            tauri::async_runtime::spawn_blocking(move || {
                study::align_study_window(&samples[window], &owned, &language, start, end - start)
            })
            .await
        }
        .map_err(failed)?;
        let mut aligned = aligned.map_err(|mut error| {
            error.range.get_or_insert((start, end));
            error
        })?;
        let duration = self.duration;
        let is_aligned = |words: &[Entry]| {
            study::validate_study_words(words, text, duration).is_ok()
                && words
                    .iter()
                    .all(|w| w.start_time >= start - 0.001 && w.end_time <= end + 0.001)
        };
        // Electron retried such a block with echogarden's whisper engine; Rust repairs the
        // DTW ranges instead (ADR-021, an intended difference the user approved).
        let repaired = !is_aligned(&aligned.words)
            && study::repair_word_ranges(&mut aligned.words, start, end);
        self.metrics.repaired_alignment_windows += usize::from(repaired || aligned.repaired);
        if !is_aligned(&aligned.words) {
            let error = code("asr_review_required", "Alignment requires review.");
            return Err(at(error, start, end));
        }
        Ok(Aligned {
            words: aligned.words,
            omitted: aligned.omitted_phone_timings,
        })
    }

    /// `hasSpeech` over a source range: webrtc and Silero voice activity that overlap.
    async fn has_speech(&self, range: Range) -> Step<bool> {
        let (samples, window) = (self.samples.clone(), self.samples_of(range));
        let seconds = self.seconds(range.end - range.start);
        tauri::async_runtime::spawn_blocking(move || {
            speech::has_detected_speech(&samples[window], seconds)
        })
        .await
        .map_err(failed)?
    }

    /// `merge`: a seam merge, with silence verified from the PCM and, when no word anchors
    /// it, from the absence of detected speech.
    async fn merge(
        &mut self,
        left: &[Entry],
        right: &[Entry],
        start: f64,
        end: f64,
        boundary: f64,
    ) -> Step<SeamMerge> {
        let language = self.language.clone();
        let bounds = |silence_verified| SeamBounds {
            overlap_start_time: start,
            overlap_end_time: end,
            boundary_time: boundary,
            silence_verified,
            language: Some(&language),
        };
        let first = (start * self.rate).floor().max(0.0);
        let last = (end * self.rate).ceil().min(self.pcm.frames as f64);
        if last <= first {
            return Ok(merge_aligned_windows(left, right, &bounds(false)));
        }
        let range = Range {
            start: first as usize,
            end: last as usize,
        };
        let initial = merge_aligned_windows(left, right, &bounds(self.digitally_silent(range)));
        if initial.consistent || initial.reason != Reason::MissingAnchor {
            return Ok(initial);
        }
        Ok(if self.has_speech(range).await? {
            initial
        } else {
            merge_aligned_windows(left, right, &bounds(true))
        })
    }

    /// `attempt` inside `recognizeRange`: recognize then align one source range.
    async fn attempt(
        &mut self,
        range: Range,
        on_recognized: Option<(usize, usize)>,
    ) -> Step<Aligned> {
        let audio = encode_pcm_window(&self.pcm, range.start, range.end).map_err(failed)?;
        let seconds = self.seconds(range.end - range.start);
        let response = match self.recognize(&audio, Format::Wav, seconds).await {
            Ok(response) => response,
            Err(error) if error.code == "asr_no_speech" => {
                if !self.has_speech(range).await? {
                    return Ok(Aligned::default());
                }
                let message = "Speech was detected but the provider returned no transcript.";
                let error = code("asr_review_required", message);
                return Err(at(
                    error,
                    self.seconds(range.start),
                    self.seconds(range.end),
                ));
            }
            Err(error) => return Err(error),
        };
        if let Some((index, total)) = on_recognized {
            let percent = 5.0 + 85.0 * (index as f64 + 0.5) / total as f64;
            self.progress("aligning", index, total, percent);
        }
        self.align(range, &response.transcript).await
    }

    /// `recognizeRange`: on a review failure, retry once with up to 6 s more context on each
    /// side (at most 60 s), then split ranges over 20 s in two overlapping halves, twice at most.
    fn recognize_range(
        &mut self,
        range: Range,
        on_recognized: Option<(usize, usize)>,
        depth: u8,
    ) -> Pin<Box<dyn Future<Output = Step<Aligned>> + Send + '_>> {
        Box::pin(async move {
            if self.digitally_silent(range) {
                return Ok(Aligned::default());
            }
            let review = |result: Step<Aligned>| match result {
                Err(error) if error.code == "asr_review_required" => Err(error),
                other => Ok(other),
            };
            let mut failure = match review(self.attempt(range, on_recognized).await) {
                Ok(done) => return done,
                Err(failure) => failure,
            };
            let rate = self.pcm.sample_rate as usize;
            if depth == 0 {
                // A clipped utterance or a hallucinated edge needs more acoustic context, not fabricated word times.
                let tail = self.pcm.frames - range.end;
                let remaining = (60 * rate).saturating_sub(range.end - range.start);
                let mut left = (6 * rate).min(range.start).min(remaining / 2);
                let mut right = (6 * rate).min(tail).min(remaining - left);
                left = (6 * rate).min(range.start).min(remaining - right);
                right = (6 * rate).min(tail).min(remaining - left);
                if left + right >= rate {
                    let wider = Range {
                        start: range.start - left,
                        end: range.end + right,
                    };
                    match review(self.attempt(wider, on_recognized).await) {
                        Ok(done) => {
                            let repaired = done?;
                            self.metrics.repaired_alignment_windows += 1;
                            return Ok(repaired);
                        }
                        Err(error) => failure = error,
                    }
                }
            }
            // Fresh recognition on smaller overlapping source ranges can recover
            // text which remains unalignable after adding context. Child calls
            // stay inside this source range and cannot recursively expand it.
            let length = range.end - range.start;
            if depth >= 2 || length <= 20 * rate {
                return Err(failure);
            }
            let middle = range.start + length / 2;
            let overlap = (3 * rate).min(length / 8);
            let first_half = Range {
                start: range.start,
                end: middle + overlap,
            };
            let second_half = Range {
                start: middle - overlap,
                end: range.end,
            };
            let first = self
                .recognize_range(first_half, on_recognized, depth + 1)
                .await?;
            let second = self
                .recognize_range(second_half, on_recognized, depth + 1)
                .await?;
            let (start, end) = (
                self.seconds(middle - overlap),
                self.seconds(middle + overlap),
            );
            let joined = self
                .merge(
                    &first.words,
                    &second.words,
                    start,
                    end,
                    self.seconds(middle),
                )
                .await?;
            if !joined.consistent {
                let message =
                    "Shorter source transcripts disagree after bounded alignment recovery.";
                let error = code("asr_review_required", message);
                return Err(at(
                    error,
                    self.seconds(range.start),
                    self.seconds(range.end),
                ));
            }
            let text = study::join_word_text(&joined.words);
            study::validate_study_words(&joined.words, &text, self.duration)?;
            self.metrics.repaired_alignment_windows += 1;
            Ok(Aligned {
                words: joined.words,
                omitted: first.omitted + second.omitted,
            })
        })
    }

    /// The whole attempt: one request, aligned in bounded blocks. `aligned` and `prefix` keep
    /// what was aligned when it fails, for the windows to resume from.
    async fn whole(
        &mut self,
        wav: &[u8],
        aligned: &mut Vec<Entry>,
        prefix: &mut Option<Prefix>,
    ) -> Step<String> {
        self.progress("recognizing", 0, 1, 3.0);
        if self
            .provider
            .max_whole_request_bytes()
            .is_some_and(|limit| wav.len() > limit)
        {
            let message = "Prepared whole audio exceeds the provider upload size limit.";
            return Err(code("asr_invalid_response", message));
        }
        let response = self.recognize(wav, Format::Wav, self.duration).await?;
        let Some(blocks) = plan_transcript_alignment(&response, &self.pcm) else {
            let message = "Whole transcript cannot be safely aligned in bounded blocks.";
            return Err(code("asr_invalid_response", message));
        };
        let mut omitted = 0;
        for (i, block) in blocks.iter().enumerate() {
            let percent = 35.0 + 55.0 * i as f64 / blocks.len() as f64;
            self.progress("aligning", i, blocks.len(), percent);
            let range = Range {
                start: block.start_sample,
                end: block.end_sample,
            };
            let block_words = self.align(range, &block.text).await?;
            aligned.extend(block_words.words);
            omitted += block_words.omitted;
            study::validate_study_words(aligned, &study::join_word_text(aligned), self.duration)?;
            *prefix = Some(Prefix {
                len: aligned.len(),
                end: block.end_sample,
                omitted,
            });
        }
        study::validate_study_words(aligned, &response.transcript, self.duration)?;
        self.metrics.omitted_phone_timings = omitted;
        Ok(response.transcript)
    }

    /// The windows path, resuming after the whole attempt's prefix when it covers whole windows.
    async fn windows(&mut self, aligned: Vec<Entry>, fallback: Option<Prefix>) -> Step<Vec<Entry>> {
        let windows = plan_audio_windows(&self.pcm);
        let resume_index =
            fallback.and_then(|p| windows.iter().position(|w| w.core_end_sample > p.end));
        let start_index = resume_index.unwrap_or(0);
        let prefix = fallback.filter(|_| resume_index.is_some_and(|i| i > 0));
        let mut merged = match prefix {
            Some(prefix) => aligned[..prefix.len].to_vec(),
            None => Vec::new(),
        };
        self.metrics.omitted_phone_timings = prefix.map_or(0, |p| p.omitted);
        let total = windows.len();
        for (index, window) in windows.iter().enumerate().skip(start_index) {
            let percent = 5.0 + 85.0 * index as f64 / total as f64;
            self.progress("recognizing", index, total, percent);
            let current = self
                .recognize_range(window.range(), Some((index, total)), 0)
                .await?;
            self.metrics.omitted_phone_timings += current.omitted;
            if index == 0 && prefix.is_none() {
                merged = current.words;
                continue;
            }
            let resumed = index == start_index && prefix.is_some();
            let previous = match prefix {
                Some(prefix) if resumed => Range {
                    start: 0,
                    end: prefix.end,
                },
                _ => windows[index - 1].range(),
            };
            let seam = plan_seam_geometry(previous, window, resumed);
            let boundary = self.seconds(seam.boundary);
            let (start, end) = (
                self.seconds(seam.overlap_start),
                self.seconds(seam.overlap_end),
            );
            let mut joined = self
                .merge(&merged, &current.words, start, end, boundary)
                .await?;
            if !joined.consistent {
                self.progress("repairing", index, total, percent);
                for radius in [8, 15] {
                    let reach = radius * self.pcm.sample_rate as usize;
                    let bridge = Range {
                        start: previous.start.max(seam.boundary.saturating_sub(reach)),
                        end: window.end_sample.min(seam.boundary + reach),
                    };
                    let replacement = match self.recognize_range(bridge, None, 0).await {
                        Ok(replacement) => replacement,
                        Err(error)
                            if error.code == "asr_review_required"
                                || error.code == "asr_no_speech" =>
                        {
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    self.metrics.omitted_phone_timings += replacement.omitted;
                    let (left_end, right_start) = (boundary - 0.75, boundary + 0.75);
                    let (left_start, right_end) =
                        (self.seconds(bridge.start), self.seconds(bridge.end));
                    if left_end <= left_start || right_end <= right_start {
                        continue;
                    }
                    let middle = (left_start + left_end) / 2.0;
                    let first = self
                        .merge(&merged, &replacement.words, left_start, left_end, middle)
                        .await?;
                    if !first.consistent {
                        continue;
                    }
                    let middle = (right_start + right_end) / 2.0;
                    let second = self
                        .merge(&first.words, &current.words, right_start, right_end, middle)
                        .await?;
                    if second.consistent {
                        joined = second;
                        self.metrics.repaired_seams += 1;
                        break;
                    }
                }
            }
            if !joined.consistent {
                let message = "The overlapping transcripts disagree after bounded repair.";
                let error = code("asr_review_required", message);
                return Err(at(
                    error,
                    (boundary - 15.0).max(0.0),
                    self.duration.min(boundary + 15.0),
                ));
            }
            merged = joined.words;
        }
        Ok(merged)
    }
}

/// `transcribe` for one trusted cache WAV, as `{engine, model, transcript, language,
/// duration, timeline, validation}`.
pub async fn transcribe(
    provider: &Provider,
    wav: &[u8],
    request_language: &str,
    emit: Emit<'_>,
) -> Step<Value> {
    let Some(pcm) = parse_pcm_wav(wav) else {
        return Err(code("asr_invalid_audio", "A valid PCM WAV is required."));
    };
    let language = match request_language.split('-').next() {
        Some(base) if !base.is_empty() => base,
        _ => "en",
    };
    let duration = pcm.duration();
    let samples = Arc::new(decode_16k_mono(wav, &pcm).map_err(failed)?);
    let (rate, sample_rate, frames) = (f64::from(pcm.sample_rate), pcm.sample_rate, pcm.frames);
    let mut job = Job {
        provider,
        pcm,
        samples,
        language: language.to_string(),
        rate,
        duration,
        metrics: Metrics::default(),
        last_request_at: None,
        max_progress: 0.0,
        emit,
    };
    job.progress("preparing", 0, 1, 0.0);
    let mut aligned = Vec::new();
    let mut prefix = None;
    let mut whole = None;
    if provider.prefers_whole() && duration <= 3601.0 {
        match job.whole(wav, &mut aligned, &mut prefix).await {
            Ok(transcript) => whole = Some(transcript),
            Err(error) if RECOVERABLE_WHOLE.contains(&error.code) => {}
            Err(error) => return Err(error),
        }
    }
    let (words, transcript, transport) = match whole {
        Some(transcript) => (aligned, transcript, "whole"),
        None => {
            let words = job.windows(aligned, prefix).await?;
            let transcript = study::join_word_text(&words);
            (words, transcript, "windows")
        }
    };
    if words.is_empty() || study::lexical_units(&transcript).is_empty() {
        return Err(code("asr_no_speech", "No usable speech was recognized."));
    }
    job.progress("validating", 0, 1, 95.0);
    let timeline = study::validate_study_words(&words, &transcript, duration)
        .and_then(|()| study::build_study_timeline(&words, &transcript, duration))?;
    let (engine, model) = provider.engine_and_model();
    let digest: String = Sha256::digest(wav)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let metrics = &job.metrics;
    Ok(json!({
        "engine": engine, "model": model, "transcript": transcript, "language": language,
        "duration": duration, "timeline": timeline,
        "validation": {
            "version": 1, "sourceSha256": digest, "sourceSamples": frames,
            "sampleRate": sample_rate, "transport": transport,
            "requestWindows": metrics.request_windows, "resumedWindows": 0,
            "retries": metrics.retries, "repairedSeams": metrics.repaired_seams,
            "repairedSpeechGaps": 0, "repairedAlignmentWindows": metrics.repaired_alignment_windows,
            "omittedPhoneTimings": metrics.omitted_phone_timings,
            "sourceCoverage": "complete", "textCoverage": "matched", "timestampChecks": "passed",
            "speechGapCheck": "not-run", "recognitionAccuracy": "not-measured",
        },
    }))
}
