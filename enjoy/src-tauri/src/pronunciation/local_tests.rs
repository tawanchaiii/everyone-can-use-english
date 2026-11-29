//! `assessLocally` against what the real Node code returned for the same recordings
//! (`node scripts/pronunciation-record.mjs`): a mock ASR server answers the recorded text, the
//! words are aligned by the Rust alignment, and scores, error types and timings must match.
#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use super::*;
use crate::commands::echogarden;
use crate::http::test_http::{MockServer, Reply};
use std::path::{Path, PathBuf};

fn cases() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/pronunciation")
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// One tick is 100 ns; echogarden times round to the microsecond, so ten ticks of slack.
const TICKS: f64 = 10.0;

#[tokio::test]
async fn every_recorded_assessment_matches_the_node_result() {
    for name in read(&cases().join("cases.json")).as_array().unwrap() {
        let name = name.as_str().unwrap();
        let recorded = read(&cases().join(format!("{name}.recorded.json")));
        let wav_path = cases().join(recorded["wav"].as_str().unwrap());
        let recognized = recorded["recognized"].as_str().unwrap();
        let duration = recorded["durationSeconds"].as_f64().unwrap();
        let server = MockServer::start(vec![Reply::json(
            200,
            json!({ "text": recognized, "segments": [{ "start": 0, "end": duration, "text": recognized }] }),
        )])
        .await;
        let provider = Provider::local_server(
            &format!("http://127.0.0.1:{}/v1", server.port),
            recorded["model"].as_str().unwrap(),
        )
        .unwrap();
        let language = recorded["language"].as_str().unwrap().to_string();
        let aligned_language = language.clone();
        let path = wav_path.to_string_lossy().into_owned();
        let local = assess_locally(
            &provider,
            std::fs::read(&wav_path).unwrap(),
            recorded["reference"].as_str().unwrap(),
            &language,
            duration,
            move |text| echogarden::timed_words(&path, &text, &aligned_language),
        )
        .await
        .unwrap();

        let expected = &recorded["result"];
        assert_eq!(local.scores, expected["scores"], "{name} scores");
        let (ours, theirs) = (&local.detail, &expected["detail"]);
        for key in ["provider", "model", "display", "pronunciationAssessment"] {
            assert_eq!(ours[key], theirs[key], "{name} {key}");
        }
        let (ours, theirs) = (
            ours["words"].as_array().unwrap(),
            theirs["words"].as_array().unwrap(),
        );
        assert_eq!(ours.len(), theirs.len(), "{name} word count");
        let mut worst = 0.0f64;
        for (word, expected) in ours.iter().zip(theirs) {
            for key in ["word", "pronunciationAssessment", "phonemes"] {
                assert_eq!(word[key], expected[key], "{name} {key}");
            }
            for key in ["offset", "duration"] {
                worst = worst
                    .max((word[key].as_f64().unwrap() - expected[key].as_f64().unwrap()).abs());
            }
        }
        println!(
            "{name}: {} words, worst offset or duration difference {worst} ticks",
            ours.len()
        );
        assert!(worst <= TICKS, "{name}: {worst} ticks");

        // One request, the way the Node provider sends it.
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, recorded["requests"][0].as_str().unwrap());
    }
}

#[tokio::test]
async fn a_server_that_is_not_running_gets_the_translated_message() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let provider =
        Provider::local_server(&format!("http://127.0.0.1:{port}/v1"), "nemotron-asr").unwrap();
    let wav = std::fs::read(cases().join("../alignment/kokoro-morning.wav")).unwrap();
    let error = assess_locally(&provider, wav, "Good morning", "en-US", 6.0, |_| {
        Ok(Vec::new())
    })
    .await
    .err()
    .unwrap();
    assert_eq!(error, t("learningAsrLocalServerUnavailable", &[]));
}

#[tokio::test]
async fn a_failed_alignment_only_costs_the_timings() {
    let server = MockServer::start(vec![Reply::json(
        200,
        json!({ "text": "Good morning", "segments": [{ "start": 0, "end": 1, "text": "Good morning" }] }),
    )])
    .await;
    let provider = Provider::local_server(
        &format!("http://127.0.0.1:{}/v1", server.port),
        "nemotron-asr",
    )
    .unwrap();
    let wav = std::fs::read(cases().join("../alignment/kokoro-morning.wav")).unwrap();
    let local = assess_locally(&provider, wav, "Good morning", "en-US", 1.0, |_| {
        Err("no".into())
    })
    .await
    .unwrap();
    assert_eq!(local.scores["pronunciationScore"], 100);
    assert_eq!(local.detail["words"][0]["offset"], 0);
    let no_words = assess_locally(&provider, Vec::new(), "...", "en-US", 1.0, |_| {
        Ok(Vec::new())
    })
    .await;
    assert!(no_words.is_err());
}
