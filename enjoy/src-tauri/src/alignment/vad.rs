//! echogarden's `crop` step: the `adaptive-gate` voice activity detector
//! (`voice-activity-detection/AdaptiveGateVAD.js` with `dsp/BiquadFilter.js`,
//! `dsp/LoudnessEstimator.js`, `dsp/DecayingPeakEstimator.js`), `cropToTimeline`, and
//! `convertCroppedToUncroppedTimeline`. Everything runs in doubles, like JavaScript.

use super::{Entry, SAMPLE_RATE};

const RATE: f64 = SAMPLE_RATE as f64;
const FRAME_SECONDS: f64 = 0.01;
const LOW_CUTOFF: f64 = 100.0;
const HIGH_CUTOFF: f64 = 1000.0;
const POSITIVE_ADAPTATION: f64 = 400.0;
const NEGATIVE_ADAPTATION: f64 = 10.0;
const PEAK_DECAY: f64 = 4.0;
const BACKWARD_EXTENSION: f64 = 0.2;
const RELATIVE_THRESHOLD: f64 = -15.0;
#[expect(
    clippy::approx_constant,
    reason = "echogarden's literal, not 1/sqrt(2)"
)]
const Q: f64 = 0.7071;

/// A `BiquadFilter` with the Chromium coefficients echogarden ports (lowpass and highpass only).
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    input: [f64; 2],
    output: [f64; 2],
}

impl Biquad {
    fn new(highpass: bool, cutoff: f64) -> Self {
        let ratio = (cutoff / (RATE / 2.0)).clamp(0.0, 1.0);
        let theta = std::f64::consts::PI * ratio;
        let alpha = theta.sin() / (2.0 * 10f64.powf(Q / 20.0));
        let cosine = theta.cos();
        let beta = if highpass {
            (1.0 + cosine) / 2.0
        } else {
            (1.0 - cosine) / 2.0
        };
        let (b0, b1, b2) = if highpass {
            (beta, -2.0 * beta, beta)
        } else {
            (beta, 2.0 * beta, beta)
        };
        let (a0, a1, a2) = (1.0 + alpha, -2.0 * cosine, 1.0 - alpha);
        let scale = 1.0 / a0;
        Self {
            b: [b0 * scale, b1 * scale, b2 * scale],
            a: [a1 * scale, a2 * scale],
            input: [0.0; 2],
            output: [0.0; 2],
        }
    }

    fn filter(&mut self, sample: f64) -> f64 {
        let out = self.b[0] * sample + self.b[1] * self.input[0] + self.b[2] * self.input[1]
            - self.a[0] * self.output[0]
            - self.a[1] * self.output[1];
        self.input = [sample, self.input[0]];
        self.output = [out, self.output[0]];
        out
    }
}

fn gain_to_decibels(gain: f64) -> f64 {
    if gain <= 0.00001 {
        -100.0
    } else {
        20.0 * gain.log10()
    }
}

/// `detectVoiceActivity` with the `adaptive-gate` defaults: the `active` spans, in seconds.
fn detect(samples: &[f32]) -> Vec<(f64, f64)> {
    let mut highpass = Biquad::new(true, LOW_CUTOFF);
    let mut lowpass = Biquad::new(false, HIGH_CUTOFF);
    let min_power = 1e-6; // decibelsToGainFactor(-60) ** 2
    let mut mean_square = min_power;
    let mut peak = -60.0f64;
    let decay = PEAK_DECAY / RATE;
    // (time, loudness, maximum loudness) per frame.
    let mut frames: Vec<(f64, f64, f64)> = Vec::new();
    let mut last_time = f64::NEG_INFINITY;
    for (index, &sample) in samples.iter().enumerate() {
        let time = index as f64 / RATE;
        let filtered = lowpass.filter(highpass.filter(f64::from(sample)));
        let residual = filtered * filtered - mean_square;
        let rate = if residual >= 0.0 {
            POSITIVE_ADAPTATION / RATE
        } else {
            NEGATIVE_ADAPTATION / RATE
        };
        mean_square = (mean_square + residual * rate).max(min_power);
        let loudness = gain_to_decibels(mean_square.sqrt());
        peak -= decay;
        if loudness >= -60.0 {
            peak = loudness.max(peak);
        }
        if frames.is_empty() || time > last_time + FRAME_SECONDS {
            frames.push((time, loudness, peak));
            last_time = time;
        }
    }
    let mut active = vec![false; frames.len()];
    let extension = (BACKWARD_EXTENSION / FRAME_SECONDS).floor() as usize;
    let mut extended_start = frames.len();
    for i in (0..frames.len()).rev() {
        let (_, loudness, maximum) = frames[i];
        let mut is_active = i >= extended_start;
        if loudness >= maximum.max(-30.0) + RELATIVE_THRESHOLD {
            is_active = true;
            extended_start = i.saturating_sub(extension);
        }
        active[i] = is_active;
    }
    let duration = samples.len() as f64 / RATE;
    let mut spans: Vec<(bool, f64, f64)> = Vec::new();
    for (i, &is_active) in active.iter().enumerate() {
        let start = frames[i].0;
        let end = (start + FRAME_SECONDS).min(duration);
        match spans.last_mut() {
            Some(last) if last.0 == is_active => last.2 = end,
            _ => spans.push((is_active, start, end)),
        }
    }
    spans
        .into_iter()
        .filter(|s| s.0)
        .map(|s| (s.1, s.2))
        .collect()
}

/// `align` with `crop: true`: the audio reduced to its active spans (`cropToTimeline`), and
/// the spans to map the timeline back with.
pub fn crop(samples: &[f32]) -> (Vec<f32>, Vec<(f64, f64)>) {
    let spans = detect(samples);
    let cropped = spans
        .iter()
        .flat_map(|&(start, end)| {
            let from = ((start * RATE).floor().max(0.0) as usize).min(samples.len());
            let to = ((end * RATE).floor() as usize).min(samples.len());
            samples[from..to.max(from)].iter().copied()
        })
        .collect();
    (cropped, spans)
}

/// `mapUsingUncropTimeline`.
fn map_span(start: f64, end: f64, spans: &[(f64, f64)]) -> Result<(f64, f64), String> {
    let end = end.max(start);
    let mut offset = 0.0;
    let mut best: Option<(f64, f64, f64)> = None;
    for &(span_start, span_end) in spans {
        let length = span_end - span_start;
        let overlap_start = start.max(offset);
        let overlap_end = end.min(offset + length);
        let overlap = overlap_end - overlap_start;
        if overlap >= 0.0 && best.is_none_or(|b| overlap > b.0) {
            best = Some((
                overlap,
                span_start + (overlap_start - offset),
                span_start + (overlap_end - offset),
            ));
        }
        offset += length;
    }
    match best {
        Some((_, mapped_start, mapped_end)) => Ok((mapped_start, mapped_end)),
        None if start >= offset => {
            let last = spans.last().map_or(0.0, |s| s.1);
            Ok((last, last))
        }
        None => Err(format!(
            "Given start time {start} was smaller than audio duration but no match was found in uncrop timeline (should not occur)"
        )),
    }
}

/// `convertCroppedToUncroppedTimeline`: top-level entries are mapped through the spans, their
/// children keep their offsets inside the entry (clamped to its end).
pub fn uncrop(timeline: &mut [Entry], spans: &[(f64, f64)]) -> Result<(), String> {
    fn children(entries: &mut [Entry], from: f64, mapped_start: f64, mapped_end: f64) {
        for entry in entries {
            entry.start_time = (mapped_start + (entry.start_time - from)).min(mapped_end);
            entry.end_time = (mapped_start + (entry.end_time - from)).min(mapped_end);
            children(&mut entry.timeline, from, mapped_start, mapped_end);
        }
    }
    for entry in timeline {
        let (start, end) = map_span(entry.start_time, entry.end_time, spans)?;
        children(&mut entry.timeline, entry.start_time, start, end);
        entry.start_time = start;
        entry.end_time = end;
    }
    Ok(())
}
