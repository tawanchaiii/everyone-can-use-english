//! Word alignment without echogarden (W5.1): a port of echogarden 2.3.5's `dtw` engine
//! (`api/Alignment.js` `align` with `crop: false`, `alignment/SpeechAlignment.js`
//! `alignUsingDtw`). eSpeak-ng speaks the transcript, both signals become MFCCs, a banded
//! DTW maps the reference frames onto the source, and each reference word, token and
//! phone is mapped back with its silent edges trimmed. See rust/research/alignment.md.

mod dsp;
mod espeak;
mod reference;
mod segments;
mod text;
mod vad;

pub mod study;

use dsp::Granularity;
use serde::{Deserialize, Serialize};

pub use dsp::SAMPLE_RATE;
pub use segments::{align_full, align_segments, word_timeline_to_segments};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Segment,
    Sentence,
    Word,
    Token,
    Phone,
}

/// echogarden's `TimelineEntry` (and the study timeline's entry): times in seconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    #[serde(rename = "type")]
    pub kind: Kind,
    pub text: String,
    pub start_time: f64,
    pub end_time: f64,
    #[serde(default)]
    pub timeline: Vec<Entry>,
    /// Word offsets in the transcript (`addWordTextOffsetsToTimeline`).
    #[serde(flatten, default, skip_serializing_if = "Option::is_none")]
    pub offsets: Option<TextOffsets>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextOffsets {
    pub start_offset_utf16: Option<usize>,
    pub end_offset_utf16: Option<usize>,
    pub start_offset_utf32: Option<usize>,
    pub end_offset_utf32: Option<usize>,
}

/// `getDefaultDialectForLanguageCodeIfPossible`.
fn default_dialect(language: &str) -> Option<String> {
    let dialect = match language {
        "en" => "en-US",
        "zh" => "zh-CN",
        "ar" => "ar-EG",
        "fr" => "fr-FR",
        "de" => "de-DE",
        "pt" => "pt-BR",
        "es" => "es-ES",
        "nl" => "nl-NL",
        _ => return None,
    };
    Some(dialect.to_string())
}

/// `echogarden.align(audio, transcript, { language, engine: "dtw", crop: false })`:
/// `samples` is 16 kHz mono audio as ffmpeg decodes it (`s16 / 32768`). Returns the
/// word timeline, each word holding its eSpeak tokens and phones.
pub fn align(samples: &[f32], transcript: &str, language: &str) -> Result<Vec<Entry>, String> {
    align_words(samples, transcript, language).map(|(words, _)| words)
}

/// [`align`] and the dialect it resolved the language to (`result.language`).
fn align_words(
    samples: &[f32],
    transcript: &str,
    language: &str,
) -> Result<(Vec<Entry>, String), String> {
    let mut source = samples.to_vec();
    dsp::normalize(&mut source, -3.0, 30.0);
    source.truncate(source.len() - dsp::ending_silence(&source));
    let language = language.trim();
    let language = default_dialect(language).unwrap_or_else(|| language.to_string());
    let duration = source.len() as f64 / SAMPLE_RATE as f64;
    let passes = passes(duration);
    let reference = reference::create(transcript, &language)?;
    let mut timeline = align_using_dtw(&source, &reference.audio, &reference.words, &passes);
    add_text_offsets(&mut timeline, transcript);
    Ok((timeline, language))
}

/// `ensureRawAudio(raw, 16000, 1)` for decoded channels: average them, then Speex-resample.
pub fn to_16k_mono(channels: &[Vec<f32>], rate: usize) -> Result<Vec<f32>, String> {
    let count = channels.first().map_or(0, Vec::len);
    let mono: Vec<f32> = if channels.len() == 1 {
        channels[0].clone()
    } else {
        (0..count)
            .map(|i| {
                (f64::from(channels.iter().map(|c| c[i]).sum::<f32>()) / channels.len() as f64)
                    as f32
            })
            .collect()
    };
    dsp::resample(&mono, rate, SAMPLE_RATE)
}

/// `getDtwWindowGranularitiesAndDurations` without explicit options: (granularity, window seconds) per pass.
fn passes(duration: f64) -> Vec<(Granularity, f64)> {
    let window = if duration < 300.0 {
        60.0
    } else if duration < 9000.0 {
        (duration * 0.2).ceil()
    } else {
        1800.0
    };
    if duration < 60.0 {
        vec![(Granularity::High, window)]
    } else if duration < 300.0 {
        vec![(Granularity::Medium, window)]
    } else if duration < 1800.0 {
        vec![(Granularity::Low, window)]
    } else {
        vec![(Granularity::XxLow, window), (Granularity::Low, 15.0)]
    }
}

/// `alignUsingDtw`: one DTW per pass, later passes centered on the previous path.
fn align_using_dtw(
    source: &[f32],
    reference: &[f32],
    words: &[Entry],
    passes: &[(Granularity, f64)],
) -> Vec<Entry> {
    let mut compacted: Vec<(usize, usize)> = Vec::new();
    let mut relative_centers: Option<Vec<f64>> = None;
    let mut frames_per_second = 0.0;
    for &(granularity, window_seconds) in passes {
        frames_per_second = granularity.frames_per_second();
        let reference_mfccs = dsp::mfccs(reference, granularity);
        let source_mfccs = dsp::mfccs(source, granularity);
        let window = (window_seconds * frames_per_second).floor() as usize;
        let centers: Option<Vec<usize>> = relative_centers.as_ref().map(|relative| {
            (0..reference_mfccs.len())
                .map(|i| {
                    let position = i as f64 / reference_mfccs.len() as f64;
                    let center = relative[(position * relative.len() as f64).floor() as usize];
                    (center * source_mfccs.len() as f64).floor() as usize
                })
                .collect()
        });
        let path = dsp::dtw(&reference_mfccs, &source_mfccs, window, centers.as_deref());
        compacted = compact_path(&path);
        relative_centers = Some(
            compacted
                .iter()
                .map(|&(first, last)| (first + last) as f64 / 2.0 / source_mfccs.len() as f64)
                .collect(),
        );
    }
    words
        .iter()
        .map(|w| map_entry(w, source, frames_per_second, &compacted))
        .collect()
}

/// `compactPath`: the first and last source frame matched to each reference frame.
fn compact_path(path: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut compacted: Vec<(usize, usize)> = Vec::new();
    for &(reference, source) in path {
        if compacted.len() <= reference {
            compacted.push((source, source));
        } else if let Some(last) = compacted.last_mut() {
            last.1 = source;
        }
    }
    compacted
}

/// `getMappedTimelineEntry`: map the entry's start and end frames through the path,
/// then trim -40 dB silence from both ends of the mapped sample range.
fn map_entry(
    entry: &Entry,
    source: &[f32],
    frames_per_second: f64,
    path: &[(usize, usize)],
) -> Entry {
    let mapped = |time: f64| {
        let frame = (time * frames_per_second).floor().max(0.0) as usize;
        path.get(frame.min(path.len().saturating_sub(1)))
            .map_or(0, |entry| entry.0)
    };
    let samples_per_frame = (SAMPLE_RATE as f64 / frames_per_second).floor() as usize;
    let mut start = mapped(entry.start_time) * samples_per_frame;
    let mut end = mapped(entry.end_time) * samples_per_frame;
    let range = source
        .get(start.min(source.len())..end.min(source.len()))
        .unwrap_or_default();
    let (leading, trailing) = (dsp::starting_silence(range), dsp::ending_silence(range));
    start += leading;
    end = end.saturating_sub(trailing).max(start);
    Entry {
        kind: entry.kind,
        text: entry.text.clone(),
        start_time: start as f64 / SAMPLE_RATE as f64,
        end_time: end as f64 / SAMPLE_RATE as f64,
        timeline: entry
            .timeline
            .iter()
            .map(|e| map_entry(e, source, frames_per_second, path))
            .collect(),
        offsets: None,
    }
}

/// `addWordTextOffsetsToTimeline`: each word's UTF-16 and code point offsets in the transcript.
fn add_text_offsets(timeline: &mut [Entry], transcript: &str) {
    let units: Vec<u16> = transcript.encode_utf16().collect();
    // UTF-16 offset to code point offset, defined at every code point start and at the end.
    let mut code_points = vec![None; units.len() + 1];
    let mut at = 0;
    for (index, c) in transcript.chars().enumerate() {
        code_points[at] = Some(index);
        at += c.len_utf16();
    }
    code_points[units.len()] = Some(transcript.chars().count());
    let find = |part: &[u16], from: usize| {
        (from..=units.len().saturating_sub(part.len())).find(|&i| units[i..].starts_with(part))
    };
    let mut current = 0;
    for entry in timeline.iter_mut().filter(|e| e.kind == Kind::Word) {
        let (mut start, mut end) = (None, None);
        for (i, part) in entry.text.split_whitespace().enumerate() {
            let part: Vec<u16> = part.encode_utf16().collect();
            let Some(offset) = find(&part, current) else {
                continue;
            };
            current = offset + part.len();
            if i == 0 {
                start = Some(offset);
            }
            end = Some(current);
        }
        entry.offsets = Some(TextOffsets {
            start_offset_utf16: start,
            end_offset_utf16: end,
            start_offset_utf32: start.and_then(|s| code_points[s]),
            end_offset_utf32: end.and_then(|e| code_points[e]),
        });
    }
}

#[cfg(test)]
mod tests;
