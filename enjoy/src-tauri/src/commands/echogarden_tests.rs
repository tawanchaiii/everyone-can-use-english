//! Every renderer channel against what echogarden itself returned for the clips of
//! `rust/app-cases/alignment` (`node scripts/alignment-record.mjs --channels`).
#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use super::*;
use base64::Engine as _;
use sha2::{Digest, Sha256};

fn cases() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/alignment")
}

fn read(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(cases().join(name)).unwrap()).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The largest time difference in seconds, with the structure (keys, text, offsets) equal.
fn compare(ours: &Value, expected: &Value, at: &str) -> f64 {
    match (ours, expected) {
        (Value::Object(a), Value::Object(b)) => {
            let keys = |m: &serde_json::Map<String, Value>| {
                m.keys().cloned().collect::<std::collections::BTreeSet<_>>()
            };
            assert_eq!(keys(a), keys(b), "keys at {at}");
            a.iter()
                .map(|(key, value)| compare(value, &b[key], &format!("{at}.{key}")))
                .fold(0.0, f64::max)
        }
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "length at {at}");
            a.iter()
                .zip(b)
                .enumerate()
                .map(|(i, (x, y))| compare(x, y, &format!("{at}[{i}]")))
                .fold(0.0, f64::max)
        }
        (Value::Number(a), Value::Number(b)) if at.ends_with("Time") => {
            (a.as_f64().unwrap() - b.as_f64().unwrap()).abs()
        }
        _ => {
            assert_eq!(ours, expected, "at {at}");
            0.0
        }
    }
}

fn paths() -> MediaPaths {
    MediaPaths {
        user_data: None,
        library: std::env::temp_dir().join("enjoy-echogarden-tests"),
    }
}

/// The recorded times are rounded to the microsecond.
fn assert_within(name: &str, what: &str, worst: f64) {
    println!("{name} {what}: worst time difference {:.6} ms", worst * 1e3);
    assert!(worst <= 1e-6 + 1e-9, "{name} {what}: {} ms", worst * 1e3);
}

#[test]
fn align_and_the_segment_channels_match_echogarden() {
    let cases_file = read("cases.json");
    for case in cases_file.as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let recorded = read(&format!("{name}.channels.json"));
        let file = cases().join(case["wav"].as_str().unwrap());
        let transcript = case["transcript"].as_str().unwrap();
        let options = &recorded["options"];

        // `align` receives the clip as bytes, crop at its default.
        let wav = std::fs::read(&file).unwrap();
        let bytes = json!({ "$base64": base64::engine::general_purpose::STANDARD.encode(wav) });
        let result = align(&bytes, &json!(transcript), options).unwrap();
        assert_eq!(result["language"], recorded["align"]["language"]);
        assert_eq!(result["transcript"], transcript);
        let expected = &recorded["align"];
        assert_within(
            name,
            "align timeline",
            compare(&result["timeline"], &expected["timeline"], "timeline"),
        );
        assert_within(
            name,
            "align wordTimeline",
            compare(
                &result["wordTimeline"],
                &expected["wordTimeline"],
                "wordTimeline",
            ),
        );

        // `alignSegments` receives a path and the ASR-like segments.
        let segments = &recorded["alignSegments"];
        let words = align_segments(
            &paths(),
            &json!(file.to_string_lossy()),
            &segments["segments"],
            options,
        )
        .unwrap();
        assert_within(
            name,
            "alignSegments",
            compare(&words, &segments["wordTimeline"], "words"),
        );

        // `wordToSentenceTimeline` takes that word timeline back.
        let expected = &recorded["wordToSentenceTimeline"];
        let sentences = word_to_sentence_timeline(
            &segments["wordTimeline"],
            &json!(transcript),
            &expected["language"],
        )
        .unwrap();
        assert_within(
            name,
            "wordToSentenceTimeline",
            compare(&sentences, &expected["sentences"], "sentences"),
        );
    }
}

#[test]
fn transcode_writes_the_same_wave_bytes() {
    let misc = read("misc.channels.json");
    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../samples");
    for (name, expected) in misc["transcode"].as_object().unwrap() {
        let url =
            transcode_to_cache(&paths(), &samples.join(name).to_string_lossy(), None).unwrap();
        let wave = std::fs::read(paths().enjoy_url_to_path(&url).unwrap()).unwrap();
        assert_eq!(
            wave.len() as u64,
            expected["bytes"].as_u64().unwrap(),
            "{name} size"
        );
        assert_eq!(
            hex(&wave[..44]),
            expected["header"].as_str().unwrap(),
            "{name} header"
        );
        // ffmpeg 9.1's mp3 decoder rounds a few samples one step away from 6.0's (at most
        // 6e-7 in float, measured on the per-format fixtures, ADR-025); size and header still match.
        if !name.ends_with(".mp3") {
            assert_eq!(
                hex(&Sha256::digest(&wave)),
                expected["sha256"].as_str().unwrap(),
                "{name} bytes"
            );
        }
    }
}

#[test]
fn the_whisper_channels_fail_like_a_missing_engine() {
    let misc = read("misc.channels.json");
    let options = &misc["recognize"]["options"];
    let error = run(
        "echogarden-recognize",
        &[json!("x.wav"), options.clone()],
        Ok(paths()),
    )
    .unwrap_err();
    assert_eq!(error, misc["recognize"]["error"].as_str().unwrap());
    let checked = run(
        "echogarden-check",
        std::slice::from_ref(options),
        Ok(paths()),
    )
    .unwrap();
    assert_eq!(checked, json!({ "success": false, "log": error }));
    assert_eq!(
        run("echogarden-recognize", &[json!("x.wav")], Ok(paths())).unwrap_err(),
        "No config options provided"
    );
}

#[test]
fn check_align_and_packages_dir() {
    let misc = read("misc.channels.json");
    assert_eq!(
        run("echogarden-check-align", &[], Ok(paths())).unwrap(),
        misc["checkAlign"]
    );
    let dir = run("echogarden-get-packages-dir", &[], Ok(paths())).unwrap();
    let dir = dir.as_str().unwrap();
    assert!(Path::new(dir).is_dir());
    assert!(dir.ends_with("echogarden/packages"));
    assert!(
        misc["packagesDir"]
            .as_str()
            .unwrap()
            .ends_with("echogarden/packages")
    );
}
