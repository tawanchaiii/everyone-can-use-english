//! Replays `rust/app-cases/learning-asr-windows/cases.jsonl`, recorded from the Electron code by
//! `scripts/learning-asr-windows-record.mjs`: every case must give the recorded result exactly.
//! The recipe audio is rebuilt here with the recorder's integer generator.

use super::plan_transcript_alignment;
use super::seams::{SeamBounds, english_integer_token, plan_seam, seam_comparison_key};
use super::service::plan_seam_geometry;
use super::windows::{
    AudioWindow, CutKind, Range, encode_pcm_window, plan_audio_windows, slice_pcm_window,
};
use super::{PcmWav, Provider, parse_pcm_wav};
use crate::alignment::{Entry, Kind};
use crate::asr::{Segment, Transcript};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

fn cases_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases")
}

fn int(value: &Value) -> usize {
    value
        .as_u64()
        .unwrap_or_else(|| panic!("not an index: {value}")) as usize
}

/// The recorder's `synth`: `{rate, channels, seed, parts}` as interleaved 16-bit bytes.
fn synth(recipe: &Value, clips: &mut HashMap<String, Vec<i16>>) -> (u32, u16, Vec<u8>) {
    let mut x = recipe["seed"].as_u64().unwrap_or(0) as u32;
    if x == 0 {
        x = 1;
    }
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x
    };
    let mut mono: Vec<i64> = Vec::new();
    for part in recipe["parts"].as_array().into_iter().flatten() {
        let n = |i: usize| part[i].as_i64().unwrap_or_default();
        match part[0].as_str().unwrap_or_default() {
            "zero" => mono.extend(std::iter::repeat_n(0, n(1) as usize)),
            "noise" => {
                for _ in 0..n(1) {
                    mono.push(i64::from(next()) % (2 * n(2) + 1) - n(2));
                }
            }
            "square" => {
                let half = n(3) / 2;
                mono.extend((0..n(1)).map(|i| if (i / half) % 2 == 0 { n(2) } else { -n(2) }));
            }
            "clip" => {
                let name = part[1].as_str().unwrap_or_default().to_string();
                let samples = clips.entry(name.clone()).or_insert_with(|| {
                    let file = cases_dir().join("alignment").join(format!("{name}.wav"));
                    let bytes = std::fs::read(&file).unwrap_or_else(|e| panic!("{name}: {e}"));
                    let pcm = parse_pcm_wav(&bytes).unwrap_or_else(|| panic!("{name}: not a wav"));
                    pcm.data
                        .chunks_exact(usize::from(pcm.channels) * 2)
                        .map(|b| i16::from_le_bytes([b[0], b[1]]))
                        .collect()
                });
                mono.extend(samples.iter().map(|&s| i64::from(s) * n(2) / n(3)));
            }
            other => panic!("unknown part {other}"),
        }
    }
    let channels = recipe["channels"].as_u64().unwrap_or(1) as u16;
    let mut data = Vec::with_capacity(mono.len() * usize::from(channels) * 2);
    for s in mono {
        for channel in 0..i64::from(channels) {
            let value = if channel == 0 { s } else { s / (channel + 1) };
            data.extend_from_slice(&(value as i16).to_le_bytes());
        }
    }
    (recipe["rate"].as_u64().unwrap_or(0) as u32, channels, data)
}

fn pcm_of(rate: u32, channels: u16, data: &[u8]) -> PcmWav<'_> {
    PcmWav {
        sample_rate: rate,
        channels,
        frames: data.len() / (usize::from(channels) * 2),
        data,
    }
}

fn words(triples: &Value) -> Vec<Entry> {
    triples
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| Entry {
            kind: Kind::Word,
            text: t[0].as_str().unwrap_or_default().to_string(),
            start_time: t[1].as_f64().unwrap_or(f64::NAN),
            end_time: t[2].as_f64().unwrap_or(f64::NAN),
            timeline: Vec::new(),
            offsets: None,
        })
        .collect()
}

fn provider(service: &str, model: &str) -> Provider {
    let made = match service {
        "local_server" => Provider::local_server("http://127.0.0.1:15001/v1", model),
        "openai" => Provider::openai("k", None, model),
        "mai_transcribe" => Ok(Provider::mai("k")),
        "cloudflare_workers_ai" => Provider::cloudflare("https://example.workers.dev", Some("t")),
        other => panic!("unknown service {other}"),
    };
    made.unwrap_or_else(|e| panic!("{service} {model}: {e:?}"))
}

fn bytes_digest(bytes: Result<&[u8], String>) -> Result<Value, String> {
    bytes.map(|b| {
        let sha: String = Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect();
        json!({ "length": b.len(), "sha256": sha })
    })
}

/// What the port answers for one recorded call: `Ok(result)` or `Err(error message)`.
fn run(case: &Value, clips: &mut HashMap<String, Vec<i16>>) -> Result<Value, String> {
    let args = &case["args"];
    Ok(match case["fn"].as_str().unwrap_or_default() {
        "plan_audio_windows" => {
            let (rate, channels, data) = synth(&args[0], clips);
            serde_json::to_value(plan_audio_windows(&pcm_of(rate, channels, &data)))
                .map_err(|e| e.to_string())?
        }
        "slice_pcm_window" | "encode_pcm_window" => {
            let (rate, channels, data) = synth(&args[0], clips);
            let pcm = pcm_of(rate, channels, &data);
            let (start, end) = (int(&args[1]["startSample"]), int(&args[1]["endSample"]));
            if case["fn"] == "slice_pcm_window" {
                bytes_digest(slice_pcm_window(&pcm, start, end))?
            } else {
                bytes_digest(
                    encode_pcm_window(&pcm, start, end)
                        .as_deref()
                        .map_err(Clone::clone),
                )?
            }
        }
        "plan_seam_geometry" => {
            let previous = Range {
                start: int(&args[0]["startSample"]),
                end: int(&args[0]["endSample"]),
            };
            let window = AudioWindow {
                index: 0,
                start_sample: int(&args[1]["startSample"]),
                end_sample: int(&args[1]["endSample"]),
                core_start_sample: int(&args[1]["coreStartSample"]),
                core_end_sample: int(&args[1]["coreEndSample"]),
                sample_rate: 16_000,
                cut_kind: CutKind::Silence,
            };
            let seam = plan_seam_geometry(previous, &window, args[2] == true);
            json!({ "overlapStartSample": seam.overlap_start, "overlapEndSample": seam.overlap_end, "boundarySample": seam.boundary })
        }
        "english_integer_token" => {
            json!(english_integer_token(args[0].as_str().unwrap_or_default()))
        }
        "seam_comparison_key" => json!(seam_comparison_key(
            args[0].as_str().unwrap_or_default(),
            args[1].as_str()
        )),
        "merge_aligned_windows" => {
            let (left, right, bounds) = (words(&args[0]), words(&args[1]), &args[2]);
            let time = |name: &str| bounds[name].as_f64().unwrap_or(f64::NAN);
            let plan = plan_seam(
                &left,
                &right,
                &SeamBounds {
                    overlap_start_time: time("overlapStartTime"),
                    overlap_end_time: time("overlapEndTime"),
                    boundary_time: time("boundaryTime"),
                    silence_verified: bounds["silenceVerified"] == true,
                    language: bounds["language"].as_str(),
                },
            );
            let mut sources: Vec<String> = Vec::new();
            if plan.consistent {
                sources.extend((0..plan.take_left).map(|i| format!("L{i}")));
                sources.extend((plan.skip_right..right.len()).map(|j| format!("R{j}")));
            }
            json!({ "consistent": plan.consistent, "words": sources, "anchors": plan.anchors, "reason": plan.reason })
        }
        "plan_transcript_alignment" => {
            let segments = args[0]["segments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| Segment {
                    text: s["text"].as_str().unwrap_or_default().to_string(),
                    start: s["start"].as_f64().unwrap_or(f64::NAN),
                    end: s["end"].as_f64().unwrap_or(f64::NAN),
                });
            let transcript = Transcript {
                transcript: args[0]["transcript"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                segments: segments.collect(),
            };
            let pcm = PcmWav {
                sample_rate: args[1]["sampleRate"].as_u64().unwrap_or(0) as u32,
                channels: 1,
                frames: int(&args[1]["frameCount"]),
                data: &[],
            };
            match plan_transcript_alignment(&transcript, &pcm) {
                None => Value::Null,
                Some(blocks) => blocks
                    .iter()
                    .map(|b| json!({ "text": b.text, "startSample": b.start_sample, "endSample": b.end_sample }))
                    .collect(),
            }
        }
        "prefer_whole" => {
            let duration = args[2].as_f64().unwrap_or(f64::NAN);
            let provider = provider(
                args[0].as_str().unwrap_or_default(),
                args[1].as_str().unwrap_or_default(),
            );
            json!(provider.prefers_whole() && duration <= 3601.0)
        }
        other => return Err(format!("no port for {other}")),
    })
}

/// The recorded answer in the form `run` gives it; `englishIntegerToken` numbers become text.
fn expected(case: &Value) -> Result<Value, String> {
    if let Some(error) = case.get("error") {
        return Err(error.as_str().unwrap_or_default().to_string());
    }
    let result = &case["result"];
    Ok(match (case["fn"].as_str(), result.as_u64()) {
        (Some("english_integer_token"), Some(number)) => json!(number.to_string()),
        _ => result.clone(),
    })
}

/// webrtc frames must be equal; Silero probabilities may differ by the ONNX Runtime version
/// (ort ships 1.31, Electron runs 1.21: 3e-7 measured, ADR-026) but no frame may cross 0.5.
#[test]
fn matches_echogardens_voice_activity_frames() {
    use super::speech::{corroborated, has_detected_speech, silero_frames, webrtc_frames};
    let file = cases_dir().join("learning-asr-windows/vad.json");
    let cases: Value = serde_json::from_slice(&std::fs::read(&file).unwrap_or_default())
        .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let mut clips = HashMap::new();
    let (mut max_difference, mut checked, mut speech) = (0f64, 0, 0);
    for case in cases.as_array().into_iter().flatten() {
        let (_, _, data) = synth(&case["recipe"], &mut clips);
        let mut samples: Vec<f32> = data
            .chunks_exact(2)
            .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0)
            .collect();
        if let Some(range) = case["range"].as_object() {
            samples = samples[int(&range["startSample"])..int(&range["endSample"])].to_vec();
        }
        let duration = samples.len() as f64 / 16_000.0;
        let label = format!("{} {}", case["recipe"]["parts"], case["range"]);
        let webrtc = webrtc_frames(&samples).unwrap_or_else(|e| panic!("{label}: {e}"));
        let flags: String = webrtc
            .iter()
            .map(|&on| if on { '1' } else { '0' })
            .collect();
        assert_eq!(
            flags,
            case["webrtc"].as_str().unwrap_or_default(),
            "{label}"
        );
        let silero = silero_frames(&samples).unwrap_or_else(|e| panic!("{label}: {e}"));
        let recorded: Vec<f64> = case["silero"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_f64)
            .collect();
        assert_eq!(silero.len(), recorded.len(), "{label}");
        for (&ours, &theirs) in silero.iter().zip(&recorded) {
            max_difference = max_difference.max((f64::from(ours) - theirs).abs());
            assert_eq!(
                ours >= 0.5,
                theirs >= 0.5,
                "{label}: {ours} against {theirs}"
            );
        }
        assert!(max_difference <= 1e-6, "{label}: {max_difference}");
        let answer =
            has_detected_speech(&samples, duration).unwrap_or_else(|e| panic!("{label}: {e:?}"));
        assert_eq!(answer, case["hasDetectedSpeech"] == true, "{label}");
        assert_eq!(answer, corroborated(&webrtc, &silero, duration), "{label}");
        checked += 1;
        speech += usize::from(answer);
    }
    println!(
        "vad: {checked} clips, {speech} with speech, silero max difference {max_difference:e}"
    );
    assert!(
        checked >= 40 && speech > 10 && checked - speech > 10,
        "{checked} {speech}"
    );
}

#[test]
fn matches_the_recorded_electron_window_code() {
    let file = cases_dir().join("learning-asr-windows/cases.jsonl");
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    let mut clips = HashMap::new();
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut failures = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let case: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
        let name = case["fn"].as_str().unwrap_or_default().to_string();
        let (actual, wanted) = (run(&case, &mut clips), expected(&case));
        let count = counts.entry(name.clone()).or_default();
        count.0 += 1;
        if actual == wanted {
            count.1 += 1;
        } else if failures.len() < 12 {
            let args = case["args"].to_string();
            failures.push(format!(
                "{name} {}\n  want {wanted:?}\n  got  {actual:?}",
                &args[..args.len().min(300)]
            ));
        }
    }
    for (name, (total, matched)) in &counts {
        println!("{name}: {matched}/{total}");
    }
    assert!(
        counts.len() >= 9,
        "every recorded function has cases: {counts:?}"
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
