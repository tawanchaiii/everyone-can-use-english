//! Signal steps of echogarden's `dtw` engine: level and silence helpers
//! (`audio/AudioUtilities.js`), the Speex resampler call (`dsp/SpeexResampler.js`),
//! MFCCs (`dsp/MFCC.js`, `dsp/MelSpectogram.js`, `dsp/FFT.js`) and the windowed DTW
//! (`alignment/DTWSequenceAlignmentWindowed.js`). Echogarden keeps samples, spectra
//! and costs in `Float32Array`s and computes in doubles; the `as f32` casts below are
//! those stores, kept so the numbers round the same way.

use realfft::RealFftPlanner;

pub const SAMPLE_RATE: usize = 16_000;
const SILENCE_DECIBELS: f64 = -40.0;

pub fn decibels_to_gain(decibels: f64) -> f64 {
    if decibels <= -100.0 {
        0.0
    } else {
        10f64.powf(0.05 * decibels)
    }
}

fn power_to_decibels(power: f64) -> f64 {
    if power <= 1e-10 {
        -100.0
    } else {
        10.0 * power.log10()
    }
}

/// `normalizeAudioLevelInPlace`: scale so the peak sits at `target_decibels`, gaining at most `max_gain_decibels`.
pub fn normalize(samples: &mut [f32], target_decibels: f64, max_gain_decibels: f64) {
    let peak = samples
        .iter()
        .fold(0.00001f64, |peak, &s| peak.max(f64::from(s.abs())));
    let gain = (decibels_to_gain(target_decibels) / peak).min(decibels_to_gain(max_gain_decibels));
    if gain != 1.0 {
        for sample in samples.iter_mut() {
            *sample = (f64::from(*sample) * gain) as f32;
        }
    }
}

fn silent(sample: f32) -> bool {
    f64::from(sample.abs()) <= decibels_to_gain(SILENCE_DECIBELS)
}

/// `getStartingSilentSampleCount` at -40 dB; it never counts the last sample.
pub fn starting_silence(samples: &[f32]) -> usize {
    let scan = samples.len().saturating_sub(1);
    samples[..scan].iter().take_while(|&&s| silent(s)).count()
}

/// `getEndingSilentSampleCount` at -40 dB.
pub fn ending_silence(samples: &[f32]) -> usize {
    samples.iter().rev().take_while(|&&s| silent(s)).count()
}

/// `resampleAudioSpeex` at quality 0, with its 2^20-sample chunks and latency handling.
pub fn resample(samples: &[f32], in_rate: usize, out_rate: usize) -> Result<Vec<f32>, String> {
    if in_rate == out_rate || samples.is_empty() {
        return Ok(samples.to_vec());
    }
    let mut state = speexdsp_resampler::State::new(1, in_rate, out_rate, 0)
        .map_err(|e| format!("speex resampler: {e:?}"))?;
    let (input_latency, output_latency) = (state.get_input_latency(), state.get_output_latency());
    const MAX_CHUNK: usize = 1 << 20;
    let mut output = vec![0f32; (MAX_CHUNK as f64 * out_rate as f64 / in_rate as f64) as usize * 2];
    let mut chunks: Vec<Vec<f32>> = Vec::new();
    let mut read = 0;
    while read < samples.len() {
        let last = read + MAX_CHUNK >= samples.len();
        let wanted = MAX_CHUNK.min(samples.len() - read) + if last { input_latency } else { 0 };
        // Past the end the input is the zero padding that flushes the filter.
        let mut input = samples[read..samples.len().min(read + wanted)].to_vec();
        input.resize(wanted, 0.0);
        let (consumed, written) = state
            .process_float(0, &input, &mut output)
            .map_err(|e| format!("speex resampler: {e:?}"))?;
        chunks.push(output[..written].to_vec());
        read += consumed;
        if consumed == 0 {
            break;
        }
    }
    if let Some(first) = chunks.first_mut() {
        first.drain(..output_latency.min(first.len()));
    }
    Ok(chunks.concat())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Granularity {
    XxLow,
    Low,
    Medium,
    High,
}

impl Granularity {
    /// `getMfccOptionsForGranularity`: (window seconds, hop seconds, FFT size).
    fn options(self) -> (f64, f64, usize) {
        match self {
            Granularity::XxLow => (0.400, 0.160, 8192),
            Granularity::Low => (0.100, 0.040, 2048),
            Granularity::Medium => (0.050, 0.020, 1024),
            Granularity::High => (0.025, 0.010, 512),
        }
    }

    pub fn frames_per_second(self) -> f64 {
        1.0 / self.options().1
    }
}

fn hertz_to_mel(frequency: f64) -> f64 {
    2595.0 * (1.0 + frequency / 700.0).log10()
}

struct Filterbank {
    start: Option<usize>,
    weights: Vec<f64>,
}

/// `getMelFilterbanks` over `getBinFrequencies(fftOrder / 2 + 2, nyquist)`: one bin
/// more than the power spectrum has, as echogarden does.
fn mel_filterbanks(fft_order: usize) -> Vec<Filterbank> {
    const COUNT: usize = 40;
    let (lower, upper) = (hertz_to_mel(133.3333), hertz_to_mel(6855.4976));
    let bin_count = fft_order / 2 + 2;
    let step = (SAMPLE_RATE as f64 / 2.0) / (bin_count - 1) as f64;
    let mut frequency = 0f64;
    let mut bins_mel = Vec::with_capacity(bin_count);
    for _ in 0..bin_count {
        bins_mel.push(f64::from(hertz_to_mel(f64::from(frequency as f32)) as f32));
        frequency += step;
    }
    let mel_step = (upper - lower) / (COUNT + 1) as f64;
    let centers: Vec<f64> = (0..COUNT)
        .map(|i| f64::from((lower + (i + 1) as f64 * mel_step) as f32))
        .collect();
    (0..COUNT)
        .map(|index| {
            let center = centers[index];
            let left = if index > 0 { centers[index - 1] } else { lower };
            let right = centers.get(index + 1).copied().unwrap_or(upper);
            let half_width = (right - left) / 2.0;
            let (mut start, mut weights) = (None, Vec::new());
            for (bin, &mel) in bins_mel.iter().enumerate() {
                let weight = if mel >= left && mel <= center {
                    (mel - left) / half_width
                } else if mel > center && mel <= right {
                    (right - mel) / half_width
                } else {
                    0.0
                };
                if weight > 0.0 {
                    start.get_or_insert(bin);
                    weights.push(weight);
                } else if start.is_some() {
                    break;
                }
            }
            let sum: f64 = weights.iter().sum();
            weights.iter_mut().for_each(|w| *w /= sum);
            Filterbank { start, weights }
        })
        .collect()
}

/// `computeMFCCs` with 13 features, 40 mel bands, pre-emphasis 0.97, a Hann window,
/// the orthonormal DCT doubled "to match librosa", and coefficient 0 zeroed.
pub fn mfccs(samples: &[f32], granularity: Granularity) -> Vec<[f32; 13]> {
    const FEATURES: usize = 13;
    let (window_seconds, hop_seconds, fft_order) = granularity.options();
    let window = (window_seconds * SAMPLE_RATE as f64).round() as usize;
    let hop = (hop_seconds * SAMPLE_RATE as f64).round() as usize;
    let mut emphasized = vec![0f32; samples.len()];
    for i in 0..samples.len() {
        let previous = if i == 0 {
            0.0
        } else {
            f64::from(samples[i - 1])
        };
        emphasized[i] = (f64::from(samples[i]) - 0.97 * previous) as f32;
    }
    let half = window / 2;
    let mut padded = vec![0f32; half];
    padded.extend_from_slice(&emphasized);
    padded.resize(padded.len() + half, 0.0);
    let inner = 2.0 * std::f64::consts::PI / (window - 1) as f64;
    let hann: Vec<f32> = (0..window)
        .map(|i| (0.5 * (1.0 - (inner * i as f64).cos())) as f32)
        .collect();
    let filterbanks = mel_filterbanks(fft_order);
    let dct: Vec<Vec<f32>> = (0..FEATURES)
        .map(|k| {
            let multiplier = std::f64::consts::PI * k as f64 / filterbanks.len() as f64;
            (0..filterbanks.len())
                .map(|j| (multiplier * (j as f64 + 0.5)).cos() as f32)
                .collect()
        })
        .collect();
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(fft_order);
    let mut frame = fft.make_input_vec();
    let mut bins = fft.make_output_vec();
    let mut power = vec![0f32; fft_order / 2 + 1];
    let mut result = Vec::new();
    for offset in (0..padded.len()).step_by(hop) {
        frame.iter_mut().for_each(|v| *v = 0.0);
        let end = padded.len().min(offset + window);
        for (i, &sample) in padded[offset..end].iter().enumerate() {
            frame[i] = sample * hann[i];
        }
        if fft.process(&mut frame, &mut bins).is_err() {
            break;
        }
        // PFFFT's ordered real output packs the Nyquist bin into the DC slot and leaves the last slot zero.
        let nyquist = f64::from(bins[fft_order / 2].re);
        power[0] = (f64::from(bins[0].re).powi(2) + nyquist.powi(2)) as f32;
        for k in 1..fft_order / 2 {
            power[k] = (f64::from(bins[k].re).powi(2) + f64::from(bins[k].im).powi(2)) as f32;
        }
        power[fft_order / 2] = 0.0;
        let decibels: Vec<f64> = filterbanks
            .iter()
            .map(|bank| {
                let value = bank.start.map_or(0.0, |start| {
                    bank.weights
                        .iter()
                        .zip(power.iter().skip(start))
                        .fold(0f64, |sum, (w, &p)| sum + w * f64::from(p))
                });
                power_to_decibels(f64::from(value as f32))
            })
            .collect();
        let mut mfcc = [0f32; FEATURES];
        for (k, row) in dct.iter().enumerate().skip(1) {
            let sum = row
                .iter()
                .zip(&decibels)
                .fold(0f64, |sum, (&c, &db)| sum + f64::from(c) * db);
            mfcc[k] = ((1.0 / (2.0 * FEATURES as f64)).sqrt() * 2.0 * sum) as f32;
        }
        result.push(mfcc);
    }
    result
}

fn distance(a: &[f32; 13], b: &[f32; 13]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
        .sum::<f64>()
        .sqrt()
}

/// `alignDTWWindowed` with the Euclidean cost: sequence 1 is the reference (columns),
/// sequence 2 the source, searched in a band of `window` rows around `centers` (or the
/// diagonal). Returns `(reference frame, source frame)` pairs from (0, 0) to the end.
pub fn dtw(
    reference: &[[f32; 13]],
    source: &[[f32; 13]],
    window: usize,
    centers: Option<&[usize]>,
) -> Vec<(usize, usize)> {
    let window = window.max(2);
    if reference.is_empty() || source.is_empty() {
        return Vec::new();
    }
    let (columns, rows) = (reference.len(), window.min(source.len()));
    let half = window / 2;
    let mut costs = vec![0f32; columns * rows];
    let mut starts = vec![0usize; columns];
    for column in 0..columns {
        let center = centers.map_or(column * source.len() / columns, |c| c[column]);
        let mut start = center.saturating_sub(half);
        if start + rows > source.len() {
            start = source.len() - rows;
        }
        starts[column] = start;
        let value = &reference[column];
        let (before, current) = costs.split_at_mut(column * rows);
        let current = &mut current[..rows];
        if column == 0 {
            // The first cell keeps cost 0, as in echogarden.
            for row in 1..rows {
                current[row] =
                    (distance(value, &source[start + row]) + f64::from(current[row - 1])) as f32;
            }
            continue;
        }
        let left = &before[(column - 1) * rows..];
        let delta = start - starts[column - 1];
        for row in 0..rows {
            let cost = distance(value, &source[start + row]);
            let up = if row > 0 {
                f64::from(current[row - 1])
            } else {
                f64::INFINITY
            };
            let left_cost = left
                .get(row + delta)
                .filter(|_| row + delta < rows)
                .map_or(f64::INFINITY, |&v| f64::from(v));
            let diagonal = (row + delta)
                .checked_sub(1)
                .filter(|&r| r < rows)
                .map_or(f64::INFINITY, |r| f64::from(left[r]));
            let mut minimum = minimum_of_3(up, left_cost, diagonal).1;
            // No overlap with the previous column's band: restart the accumulation.
            if minimum == f64::INFINITY {
                minimum = 0.0;
            }
            current[row] = (cost + minimum) as f32;
        }
    }
    let at = |column: usize, row: usize| f64::from(costs[column * rows + row]);
    let (mut column, mut row) = (columns - 1, rows - 1);
    let mut path = Vec::new();
    while column > 0 || row > 0 {
        let delta = if column > 0 {
            starts[column] - starts[column - 1]
        } else {
            0
        };
        path.push((column, starts[column] + row));
        let up = if row > 0 {
            at(column, row - 1)
        } else {
            f64::INFINITY
        };
        let left = if column > 0 && row + delta < rows {
            at(column - 1, row + delta)
        } else {
            f64::INFINITY
        };
        let diagonal = if column > 0 && row + delta >= 1 && row + delta - 1 < rows {
            at(column - 1, row + delta - 1)
        } else {
            f64::INFINITY
        };
        if up == f64::INFINITY && left == f64::INFINITY && diagonal == f64::INFINITY {
            if row > 0 {
                row -= 1;
            } else {
                column -= 1;
            }
            continue;
        }
        match minimum_of_3(up, left, diagonal).0 {
            1 => row -= 1,
            2 => {
                row += delta;
                column -= 1;
            }
            _ => {
                row = row + delta - 1;
                column -= 1;
            }
        }
    }
    path.push((0, 0));
    path.reverse();
    path
}

/// `minimumOf3` / `argIndexOfMinimumOf3`: ties prefer up, then left, then diagonal.
fn minimum_of_3(up: f64, left: f64, diagonal: f64) -> (u8, f64) {
    if up <= left && up <= diagonal {
        (1, up)
    } else if left <= diagonal {
        (2, left)
    } else {
        (3, diagonal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dtw_matches_identical_sequences_on_the_diagonal() {
        let frames: Vec<[f32; 13]> = (0..6).map(|i| [i as f32; 13]).collect();
        let path = dtw(&frames, &frames, 100, None);
        assert_eq!(path, (0..6).map(|i| (i, i)).collect::<Vec<_>>());
    }

    #[test]
    fn dtw_stretches_a_repeated_frame() {
        let reference: Vec<[f32; 13]> = [0, 1, 2].iter().map(|&i| [i as f32; 13]).collect();
        let source: Vec<[f32; 13]> = [0, 1, 1, 1, 2].iter().map(|&i| [i as f32; 13]).collect();
        assert_eq!(
            dtw(&reference, &source, 100, None),
            vec![(0, 0), (1, 1), (1, 2), (1, 3), (2, 4)]
        );
    }

    #[test]
    fn silence_counts_follow_the_minus_40_db_threshold() {
        let samples = [0.0, 0.005, 0.2, 0.0, 0.009];
        assert_eq!(starting_silence(&samples), 2);
        assert_eq!(ending_silence(&samples), 2);
        assert_eq!(starting_silence(&[0.0, 0.0]), 1);
    }
}
