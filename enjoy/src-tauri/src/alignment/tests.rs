//! Equivalence with echogarden: every clip under `rust/app-cases/alignment` was aligned by
//! the real echogarden (`scripts/alignment-record.mjs`); the port must place every word
//! within 50 ms of it, with the 95th percentile within 20 ms (rust/research/alignment.md, section 5).
#![expect(clippy::expect_used, reason = "tests fail loudly")]

use super::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn cases_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/alignment")
}

/// 16-bit mono PCM WAV to samples, as ffmpeg's `pcm_f32le` decode gives them.
fn wav_samples(bytes: &[u8]) -> Vec<f32> {
    let data = bytes
        .windows(4)
        .position(|w| w == b"data")
        .expect("data chunk")
        + 8;
    bytes[data..]
        .chunks_exact(2)
        .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0)
        .collect()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("read")).expect("json")
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1]
}

/// Absolute start and end differences, in seconds, between our entries and the recorded
/// ones: (top-level entries, every nested token and phone).
fn errors(ours: &[Entry], recorded: &[Value]) -> (Vec<f64>, Vec<f64>) {
    fn walk(
        ours: &[Entry],
        recorded: &[Value],
        top: &mut Vec<f64>,
        nested: &mut Vec<f64>,
        depth: usize,
    ) {
        assert_eq!(ours.len(), recorded.len(), "entry count");
        for (entry, expected) in ours.iter().zip(recorded) {
            assert_eq!(entry.text, expected["text"].as_str().expect("text"));
            let target = if depth == 0 { &mut *top } else { &mut *nested };
            target.push((entry.start_time - expected["startTime"].as_f64().expect("start")).abs());
            target.push((entry.end_time - expected["endTime"].as_f64().expect("end")).abs());
            let children = expected["timeline"].as_array().cloned().unwrap_or_default();
            walk(&entry.timeline, &children, top, nested, depth + 1);
        }
    }
    let (mut top, mut nested) = (Vec::new(), Vec::new());
    walk(ours, recorded, &mut top, &mut nested, 0);
    top.sort_by(f64::total_cmp);
    nested.sort_by(f64::total_cmp);
    (top, nested)
}

#[test]
fn aligns_every_recorded_clip_like_echogarden() {
    let cases = read_json(&cases_dir().join("cases.json"));
    let mut failures = Vec::new();
    for case in cases.as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let recorded = read_json(&cases_dir().join(format!("{name}.recorded.json")));
        let wav = std::fs::read(cases_dir().join(case["wav"].as_str().expect("wav"))).expect("wav");
        let transcript = case["transcript"].as_str().expect("transcript");
        let language = case["language"].as_str().expect("language");

        // The eSpeak reference first: a difference there explains a word difference below.
        let reference = reference::create(transcript, "en-US").expect("reference");
        let (reference_errors, _) = errors(
            &reference.words,
            recorded["reference"]["wordTimeline"]
                .as_array()
                .expect("reference"),
        );

        let words = align(&wav_samples(&wav), transcript, language).expect("align");
        let (word_errors, phone_errors) =
            errors(&words, recorded["wordTimeline"].as_array().expect("words"));
        let max = word_errors[word_errors.len() - 1];
        let p95 = percentile(&word_errors, 0.95);
        println!(
            "{name}: {} words, error ms max {:.3} p95 {:.3} median {:.3}; tokens and phones max {:.3}; eSpeak reference max {:.3} ms, {} vs {} samples",
            words.len(),
            max * 1e3,
            p95 * 1e3,
            percentile(&word_errors, 0.5) * 1e3,
            phone_errors.last().copied().unwrap_or_default() * 1e3,
            reference_errors[reference_errors.len() - 1] * 1e3,
            reference.audio.len(),
            recorded["reference"]["samples"],
        );
        if max > 0.050 + 1e-9 || p95 > 0.020 + 1e-9 {
            failures.push(name.to_string());
        }
    }
    assert!(failures.is_empty(), "outside the bar: {failures:?}");
}
