//! `hasDetectedSpeech` (`src/main/learning-asr/speech-coverage.ts`): echogarden 2.3.5's
//! `detectVoiceActivity` twice, webrtc (libfvad mode 0, 30 ms frames) and Silero (the
//! `silero-vad-20230718` v4 model, 90 ms frames), each frame active at 0.5 or more. Speech is
//! a webrtc run that overlaps a Silero run (ADR-026). Replayed against echogarden's own frames
//! in `rust/app-cases/learning-asr-windows/vad.json`.

use super::code;
use crate::asr::AsrError;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use std::sync::LazyLock;

/// MIT, Silero Team (`data/silero-vad.LICENSE`); the file echogarden's `loadPackage` fetches.
const SILERO_MODEL: &[u8] = include_bytes!("data/silero-vad.onnx");
const WEBRTC_FRAME: usize = 480;
const SILERO_FRAME: usize = 1_440;
const ACTIVITY_THRESHOLD: f32 = 0.5;
const TIME_EPSILON: f64 = 1e-6;

/// ONNX Runtime allows one environment per process.
static ENVIRONMENT: LazyLock<Result<Environment, String>> =
    LazyLock::new(|| ort::init().build().map_err(|e| e.to_string()));

/// `WebRtcVAD.detectVoiceActivity(raw, 30)`: echogarden passes no mode, so libfvad runs in
/// mode 0; samples become int16 as `x * 32768` truncated, the last frame is zero padded.
pub(super) fn webrtc_frames(samples: &[f32]) -> Result<Vec<bool>, String> {
    use webrtc_vad::{SampleRate, Vad, VadMode};
    let mut vad = Vad::new_with_rate_and_mode(SampleRate::Rate16kHz, VadMode::Quality);
    samples
        .chunks(WEBRTC_FRAME)
        .map(|chunk| {
            let mut frame = [0i16; WEBRTC_FRAME];
            for (out, &x) in frame.iter_mut().zip(chunk) {
                *out = (x * 32768.0).clamp(-32768.0, 32767.0) as i16;
            }
            vad.is_voice_segment(&frame)
                .map_err(|()| "fvad_process failed".to_string())
        })
        .collect()
}

/// `SileroVAD.detectVoiceActivity(raw, model, 90)`: a fresh state per call, carried from frame
/// to frame, the last frame zero padded.
pub(super) fn silero_frames(samples: &[f32]) -> Result<Vec<f32>, String> {
    let environment = ENVIRONMENT.as_ref().map_err(Clone::clone)?;
    let run = || -> ort::Result<Vec<f32>> {
        let mut session = Session::builder(environment)?.commit_from_memory(SILERO_MODEL)?;
        let (mut h, mut c) = (vec![0f32; 128], vec![0f32; 128]);
        let mut probabilities = Vec::with_capacity(samples.len().div_ceil(SILERO_FRAME));
        for chunk in samples.chunks(SILERO_FRAME) {
            let mut frame = vec![0f32; SILERO_FRAME];
            frame[..chunk.len()].copy_from_slice(chunk);
            let out = session.run(ort::inputs! {
                "input" => Tensor::from_array(([1usize, SILERO_FRAME], frame))?,
                "sr" => Tensor::from_array(([0usize; 0], vec![16_000i64]))?,
                "h" => Tensor::from_array(([2usize, 1, 64], h))?,
                "c" => Tensor::from_array(([2usize, 1, 64], c))?,
            })?;
            probabilities.push(out["output"].try_extract_tensor::<f32>()?.1[0]);
            h = out["hn"].try_extract_tensor::<f32>()?.1.to_vec();
            c = out["cn"].try_extract_tensor::<f32>()?.1.to_vec();
        }
        Ok(probabilities)
    };
    run().map_err(|e| e.to_string())
}

/// `frameProbabilitiesToTimeline` then `validatedActivity`: runs of active frames, frame `i`
/// spanning `[i, i + 1] * frame_seconds`, clipped to `[0, duration]`.
fn active_runs(
    active: impl Iterator<Item = bool>,
    frame_seconds: f64,
    duration: f64,
) -> Vec<(f64, f64)> {
    let mut runs: Vec<(f64, f64)> = Vec::new();
    let mut previous = false;
    for (i, on) in active.enumerate() {
        if on {
            let end = (i + 1) as f64 * frame_seconds;
            match runs.last_mut() {
                Some(run) if previous => run.1 = end,
                _ => runs.push((i as f64 * frame_seconds, end)),
            }
        }
        previous = on;
    }
    runs.into_iter()
        .map(|(start, end)| (start.max(0.0), end.min(duration)))
        .filter(|(start, end)| end > start)
        .collect()
}

/// The answer from the two frame lists of one clip of `duration` seconds.
pub(super) fn corroborated(webrtc: &[bool], silero: &[f32], duration: f64) -> bool {
    let coarse = active_runs(webrtc.iter().copied(), 0.03, duration);
    let fine = active_runs(
        silero.iter().map(|&p| p >= ACTIVITY_THRESHOLD),
        0.09,
        duration,
    );
    coarse.iter().any(|a| {
        fine.iter()
            .any(|b| a.0 < b.1 - TIME_EPSILON && a.1 > b.0 + TIME_EPSILON)
    })
}

/// `hasDetectedSpeech` for 16 kHz mono samples (`s16 / 32768`) lasting `duration` seconds.
pub fn has_detected_speech(samples: &[f32], duration: f64) -> Result<bool, AsrError> {
    if !duration.is_finite() || duration <= 0.0 {
        return Err(code(
            "asr_invalid_audio",
            "Speech coverage input is invalid.",
        ));
    }
    let frames = webrtc_frames(samples).and_then(|w| Ok((w, silero_frames(samples)?)));
    match frames {
        Ok((webrtc, silero)) => Ok(corroborated(&webrtc, &silero, duration)),
        Err(error) => {
            eprintln!("[learning-asr] voice activity detection: {error}");
            Err(code(
                "asr_review_required",
                "Local speech coverage detection failed.",
            ))
        }
    }
}
