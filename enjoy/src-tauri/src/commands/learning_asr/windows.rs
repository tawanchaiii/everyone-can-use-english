//! `src/main/learning-asr/audio-windows.ts`: `planAudioWindows` with its default options (the
//! only ones `service.ts` uses), `slicePcmWindow` and `encodePcmWindow`. Replayed against the
//! recording in `rust/app-cases/learning-asr-windows` (`cases_tests.rs`).

use super::PcmWav;
use serde::Serialize;

const TARGET_SECONDS: f64 = 45.0;
const MAX_SECONDS: f64 = 60.0;
const OVERLAP_SECONDS: f64 = 2.0;
const SEARCH_SECONDS: f64 = 6.0;
const MIN_SECONDS: f64 = 15.0;
const QUIET_ANALYSIS_SECONDS: f64 = 0.01;
const MIN_QUIET_SECONDS: f64 = 0.15;
const ABSOLUTE_QUIET_RMS: f64 = 0.02;
const MIN_QUIET_RMS: f64 = 0.003;
const HISTOGRAM_BINS: usize = 4_097;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CutKind {
    Silence,
    Bounded,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioWindow {
    pub index: usize,
    pub start_sample: usize,
    pub end_sample: usize,
    pub core_start_sample: usize,
    pub core_end_sample: usize,
    pub sample_rate: u32,
    pub cut_kind: CutKind,
}

/// Sample frames `start..end` of the source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub start: usize,
    pub end: usize,
}

impl AudioWindow {
    pub fn range(&self) -> Range {
        Range {
            start: self.start_sample,
            end: self.end_sample,
        }
    }
}

/// `Math.max(1, Math.round(seconds * sampleRate))`.
fn to_samples(seconds: f64, rate: u32) -> usize {
    ((seconds * f64::from(rate)).round() as usize).max(1)
}

struct QuietRun {
    start_sample: usize,
    end_sample: usize,
    midpoint: usize,
}

/// `analyzeQuietRuns`: 10 ms RMS bins, a noise floor at the 20th percentile, and runs of at
/// least 150 ms at or below the quiet threshold.
fn analyze_quiet_runs(audio: &PcmWav<'_>) -> Vec<QuietRun> {
    let analysis_frames = to_samples(QUIET_ANALYSIS_SECONDS, audio.sample_rate);
    let channels = usize::from(audio.channels);
    let bin_count = audio.frames.div_ceil(analysis_frames);
    let rms: Vec<f64> = (0..bin_count)
        .map(|bin| {
            let start = bin * analysis_frames;
            let end = audio.frames.min(start + analysis_frames);
            let bytes = &audio.data[start * channels * 2..end * channels * 2];
            let square_sum = bytes.chunks_exact(2).fold(0.0, |sum, b| {
                let sample = f64::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0;
                sum + sample * sample
            });
            (square_sum / ((end - start) * channels) as f64).sqrt()
        })
        .collect();
    let mut histogram = [0usize; HISTOGRAM_BINS];
    let top = (HISTOGRAM_BINS - 1) as f64;
    for value in &rms {
        histogram[(HISTOGRAM_BINS - 1).min((value * top).floor() as usize)] += 1;
    }
    let percentile_count = ((bin_count as f64 * 0.2).ceil() as usize).max(1);
    let (mut cumulative, mut noise_floor_bin) = (0, 0);
    while noise_floor_bin < HISTOGRAM_BINS {
        cumulative += histogram[noise_floor_bin];
        if cumulative >= percentile_count {
            break;
        }
        noise_floor_bin += 1;
    }
    let noise_floor = noise_floor_bin as f64 / top;
    let quiet_threshold = ABSOLUTE_QUIET_RMS.min(MIN_QUIET_RMS.max(noise_floor * 1.8 + 0.0005));
    let minimum_quiet_frames = to_samples(MIN_QUIET_SECONDS, audio.sample_rate);
    let mut runs = Vec::new();
    let mut run_start: Option<usize> = None;
    for bin in 0..=bin_count {
        let quiet = rms.get(bin).is_some_and(|&value| value <= quiet_threshold);
        match (quiet, run_start) {
            (true, None) => run_start = Some(bin),
            (false, Some(first)) => {
                let start_sample = first * analysis_frames;
                let end_sample = audio.frames.min(bin * analysis_frames);
                if end_sample - start_sample >= minimum_quiet_frames {
                    runs.push(QuietRun {
                        start_sample,
                        end_sample,
                        // Math.round of a half rounds up.
                        midpoint: (start_sample + end_sample).div_ceil(2),
                    });
                }
                run_start = None;
            }
            _ => {}
        }
    }
    runs
}

/// `findQuietCut`: the midpoint, clamped to the search span, of the run nearest the target.
fn find_quiet_cut(runs: &[QuietRun], target: usize, lower: usize, upper: usize) -> Option<usize> {
    let first = runs.partition_point(|run| run.end_sample < lower);
    let clamp = |run: &QuietRun| run.midpoint.clamp(lower, upper);
    let mut best: Option<&QuietRun> = None;
    for run in runs[first..]
        .iter()
        .take_while(|run| run.start_sample <= upper)
    {
        if best.is_none_or(|b| clamp(run).abs_diff(target) < clamp(b).abs_diff(target)) {
            best = Some(run);
        }
    }
    best.map(clamp)
}

/// `planAudioWindows(pcm)` with the default options: cores of about 45 s cut in a quiet run
/// within 6 s of the target when there is one, 2 s of overlap on each side, 60 s at most.
pub fn plan_audio_windows(pcm: &PcmWav<'_>) -> Vec<AudioWindow> {
    let rate = pcm.sample_rate;
    let target = to_samples(TARGET_SECONDS, rate);
    let max = to_samples(MAX_SECONDS, rate);
    let overlap = to_samples(OVERLAP_SECONDS, rate);
    let search = to_samples(SEARCH_SECONDS, rate);
    let min = to_samples(MIN_SECONDS, rate);
    let runs = analyze_quiet_runs(pcm);
    let frames = pcm.frames;
    let mut windows: Vec<AudioWindow> = Vec::new();
    let mut core_start = 0;
    while core_start < frames {
        let left_overlap = if core_start == 0 { 0 } else { overlap };
        let start_sample = core_start.saturating_sub(overlap);
        if left_overlap + frames - core_start <= max {
            windows.push(AudioWindow {
                index: windows.len(),
                start_sample,
                end_sample: frames,
                core_start_sample: core_start,
                core_end_sample: frames,
                sample_rate: rate,
                cut_kind: CutKind::End,
            });
            break;
        }
        // INFALLIBLE: with the default options the remaining audio exceeds 58 s here, so the
        // maximum cut is past the minimum one ("cannot satisfy maxSeconds and minSeconds").
        let minimum_cut = core_start + min;
        let maximum_cut = (frames - 1).min(core_start + max - left_overlap - overlap);
        let mut upper_cut = maximum_cut;
        if let Some(leave_tail) = frames.checked_sub(min).filter(|&t| t >= minimum_cut) {
            upper_cut = upper_cut.min(leave_tail);
        }
        let desired = minimum_cut.max(upper_cut.min(core_start + target));
        let lower = minimum_cut.max(desired.saturating_sub(search));
        let upper = upper_cut.min(desired + search);
        let quiet_cut = find_quiet_cut(&runs, desired, lower, upper);
        let core_end = quiet_cut.unwrap_or(desired);
        windows.push(AudioWindow {
            index: windows.len(),
            start_sample,
            end_sample: frames.min(core_end + overlap),
            core_start_sample: core_start,
            core_end_sample: core_end,
            sample_rate: rate,
            cut_kind: if quiet_cut.is_some() {
                CutKind::Silence
            } else {
                CutKind::Bounded
            },
        });
        core_start = core_end;
    }
    windows
}

/// `slicePcmWindow`: the interleaved bytes of `start..end` (sample frames).
pub fn slice_pcm_window<'a>(
    pcm: &PcmWav<'a>,
    start: usize,
    end: usize,
) -> Result<&'a [u8], String> {
    if end <= start || end > pcm.frames {
        return Err("Invalid PCM sample range".into());
    }
    let block = usize::from(pcm.channels) * 2;
    Ok(&pcm.data[start * block..end * block])
}

/// `encodePcmWindow`: `start..end` as a 44-byte-header PCM WAV with the source format.
pub fn encode_pcm_window(pcm: &PcmWav<'_>, start: usize, end: usize) -> Result<Vec<u8>, String> {
    let data = slice_pcm_window(pcm, start, end)?;
    if data.len() > 0xffff_ffff - 36 {
        return Err("PCM window is too large for a RIFF/WAVE file".into());
    }
    let size = data.len() as u32;
    let block = pcm.channels * 2;
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + size).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&pcm.channels.to_le_bytes());
    out.extend_from_slice(&pcm.sample_rate.to_le_bytes());
    out.extend_from_slice(&(pcm.sample_rate * u32::from(block)).to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(data);
    Ok(out)
}
