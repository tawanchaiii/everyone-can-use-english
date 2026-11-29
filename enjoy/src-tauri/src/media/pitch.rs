//! `extractFrequencies` of `src/utils.ts` for 8 kHz audio: pitchfinder's AMDF detector run on
//! consecutive chunks, then `removeNoise`. `scripts/frequencies-record.mjs` records the JS;
//! the test below requires the same numbers bit for bit (ADR-024).
//!
//! The JS passes no `sampleRate` to `Pitchfinder.frequencies`, so its chunk size uses 44100:
//! `round(44100 * 60 / bpm^2)` with `bpm = rate / 60`, which is 149 samples at 8 kHz.
//! The detector's `amd` array lives across chunks in JS. Here every chunk is longer than
//! `MAX_PERIOD`, so each call sets every entry it reads and a fresh array is the same.

/// The one rate the renderer used: `AudioContext({ sampleRate: 8000 })`.
pub const SAMPLE_RATE: u32 = 8000;

const MIN_PERIOD: usize = 8; // floor(8000 / 1000)
const MAX_PERIOD: usize = 98; // ceil(8000 / 82)
const SENSITIVITY: f64 = 0.05;
const RATIO: f64 = 5.0;
const NOISE_THRESHOLD: f64 = 0.2;

/// JavaScript `Math.round`: halves go up.
fn js_round(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor >= 0.5 { floor + 1.0 } else { floor }
}

fn chunk_len() -> usize {
    let bpm = f64::from(SAMPLE_RATE) / 60.0;
    js_round(44100.0 * 60.0 / (bpm * bpm)) as usize
}

/// `AMDF(...)(chunk)`: the pitch in Hz, or `None` when no period is clear enough.
fn amdf(chunk: &[f64]) -> Option<f64> {
    let n = chunk.len();
    let mut amd = [0.0_f64; MAX_PERIOD + 1];
    for (shift, slot) in amd.iter_mut().enumerate().skip(MIN_PERIOD) {
        *slot = (0..n - shift)
            .map(|at| (chunk[at] - chunk[at + shift]).abs())
            .sum();
    }
    let span = &amd[MIN_PERIOD..MAX_PERIOD];
    let min = span.iter().copied().fold(f64::INFINITY, f64::min);
    let max = span.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let cutoff = js_round(SENSITIVITY * (max - min) + min);
    // First period at or under the cutoff; past `MAX_PERIOD` JS reads `undefined` and answers null.
    let first = (MIN_PERIOD..=MAX_PERIOD).find(|&j| amd[j] <= cutoff)?;
    let (mut best, mut at) = (amd[first], first);
    // Starts one before `first`, which may sit under `MIN_PERIOD` where JS reads `undefined`.
    let (from, to) = (
        (first - 1).max(MIN_PERIOD),
        (first + MIN_PERIOD / 2).min(MAX_PERIOD + 1),
    );
    for (i, &value) in amd.iter().enumerate().take(to).skip(from) {
        if value < best {
            best = value;
            at = i;
        }
    }
    (js_round(amd[at] * RATIO) < max).then(|| f64::from(SAMPLE_RATE) / at as f64)
}

/// `removeNoise(numbers, 0.2)`, in place: a value far from its neighbours' mean becomes `None`.
/// JS `numbers[i - 1] || num` also replaces a zero, hence the `filter`.
fn remove_noise(numbers: &mut [Option<f64>]) {
    for i in 1..numbers.len() {
        let Some(num) = numbers[i] else { continue };
        let neighbour = |at: Option<f64>| at.filter(|&value| value != 0.0).unwrap_or(num);
        let prev = neighbour(numbers[i - 1]);
        let next = neighbour(numbers.get(i + 1).copied().flatten());
        let average = (prev + next) / 2.0;
        if (num - average).abs() > NOISE_THRESHOLD * average {
            numbers[i] = None;
        }
    }
}

/// The pitch contour of 8 kHz mono PCM, one value per chunk, `None` where unvoiced or noisy.
pub fn extract_frequencies(samples: &[i16]) -> Vec<Option<f64>> {
    let chunk = chunk_len();
    let signal: Vec<f64> = samples.iter().map(|&s| f64::from(s) / 32768.0).collect();
    let mut pitches: Vec<Option<f64>> = (0..)
        .map(|index| index * chunk)
        .take_while(|start| start + chunk <= signal.len())
        .map(|start| amdf(&signal[start..start + chunk]))
        .collect();
    remove_noise(&mut pitches);
    pitches
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;
    use crate::media::wav;
    use serde_json::Value;
    use std::fs;
    use std::path::Path;

    #[test]
    fn chunks_are_149_samples_at_8_khz() {
        assert_eq!(chunk_len(), 149);
    }

    /// The numbers the real `extractFrequencies` returned for each fixture, equal to the last bit.
    #[test]
    fn matches_the_real_extract_frequencies_exactly() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/waveform");
        let recorded: Value =
            serde_json::from_slice(&fs::read(dir.join("frequencies.json")).unwrap()).unwrap();
        for case in recorded.as_array().unwrap() {
            let wav_name = case["wav"].as_str().unwrap();
            let pcm = wav::decode(&fs::read(dir.join(wav_name)).unwrap()).unwrap();
            assert_eq!(pcm.rate, SAMPLE_RATE);
            let expected: Vec<Option<f64>> = case["frequencies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().map(|text| text.parse::<f64>().unwrap()))
                .collect();
            let actual = extract_frequencies(&pcm.samples);
            assert!(actual.iter().any(Option::is_some), "{wav_name} has pitch");
            assert_eq!(actual, expected, "{wav_name}");
        }
    }
}
