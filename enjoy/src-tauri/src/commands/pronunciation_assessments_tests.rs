//! `pronunciation-assessments-assess` through the IPC dispatcher on a fresh profile: a recording
//! made from a recorded clip, a mock ASR server for the deterministic run, and (ignored unless
//! asked for) the real nemotron server on localhost:15001.
#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use super::*;
use crate::http::test_http::{MockServer, Reply};
use crate::ipc::dispatch_backend;
use crate::settings::SettingsStore;
use base64::Engine as _;
use serde_json::json;
use std::path::Path;

const REFERENCE: &str = "Good morning. Let us practice speaking English together. Reading aloud every day builds confidence.";

fn clip() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust/app-cases/alignment/kokoro-morning.wav")
}

async fn call(backend: &Backend, channel: &str, args: &[Value]) -> IpcResult {
    dispatch_backend(backend, channel, args).await.unwrap()
}

/// A connected backend on a temporary library holding one recording of the clip.
async fn with_recording(reference: Option<&str>) -> (Backend, tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    let library = tmp.path().join("library");
    std::fs::create_dir_all(library.join("local/backup")).unwrap();
    std::fs::create_dir_all(library.join("cache")).unwrap();
    let settings = SettingsStore::new(&tmp.path().join("settings"));
    settings
        .set("library", json!(library.display().to_string()))
        .unwrap();
    settings
        .set("user", json!({"id": "local", "name": "Local"}))
        .unwrap();
    let backend = Backend::new(settings, tmp.path().join("Documents"), Box::new(|_, _| {}));
    let connected = call(&backend, "db-connect", &[]).await.unwrap();
    assert_eq!(connected["state"], "connected");
    let audio = call(
        &backend,
        "audios-create",
        &[
            json!(clip().to_string_lossy()),
            json!({"name": "Morning", "compressing": false}),
        ],
    )
    .await
    .unwrap();
    let wav = base64::engine::general_purpose::STANDARD.encode(std::fs::read(clip()).unwrap());
    let mut data = json!({
        "targetId": audio["id"], "targetType": "Audio", "referenceId": 0,
        "blob": {"type": "audio/wav", "arrayBuffer": {"$base64": wav}},
    });
    if let Some(reference) = reference {
        data["referenceText"] = reference.into();
    }
    let recording = call(&backend, "recordings-create", &[data]).await.unwrap();
    let id = recording["id"].as_str().unwrap().to_string();
    (backend, tmp, id)
}

#[tokio::test]
async fn assesses_a_recording_with_the_local_server() {
    let (backend, _tmp, id) = with_recording(Some(REFERENCE)).await;
    let heard = REFERENCE.replace("Reading aloud", "Reading out loud");
    let server = MockServer::start(vec![Reply::json(
        200,
        json!({ "text": heard, "segments": [{ "start": 0, "end": 1.0, "text": heard }] }),
    )])
    .await;
    call(
        &backend,
        "user-settings-set",
        &[
            json!("local_asr_server"),
            json!({"baseUrl": format!("http://127.0.0.1:{}/v1", server.port), "model": "nemotron-asr"}),
        ],
    )
    .await
    .unwrap();

    let assessment = call(
        &backend,
        "pronunciation-assessments-assess",
        &[json!({"recordingId": id})],
    )
    .await
    .unwrap();
    assert_eq!(assessment["targetId"], id.as_str());
    assert_eq!(assessment["targetType"], "Recording");
    assert_eq!(assessment["language"], "en-US");
    assert_eq!(assessment["referenceText"], REFERENCE);
    // "Reading aloud" against "Reading out loud": one substitution and one insertion.
    assert_eq!(assessment["accuracyScore"], 93.0);
    assert_eq!(assessment["completenessScore"], 100.0);
    assert!(assessment["prosodyScore"].is_null());
    let result = &assessment["result"];
    assert_eq!(result["provider"], "local");
    assert_eq!(result["display"], heard.as_str());
    assert!(result["duration"].as_f64().unwrap() > 5000.0);
    let types: Vec<&str> = result["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["pronunciationAssessment"]["errorType"].as_str().unwrap())
        .collect();
    assert!(
        types.contains(&"Mispronunciation") && types.contains(&"Insertion"),
        "{types:?}"
    );
    assert!(
        result["words"][0]["duration"].as_i64().unwrap() > 0,
        "words are timed"
    );

    // A recording is assessed once: the second call returns the stored row without asking the server.
    let again = call(
        &backend,
        "pronunciation-assessments-assess",
        &[json!({"recordingId": id})],
    )
    .await
    .unwrap();
    assert_eq!(again["id"], assessment["id"]);
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn a_recording_without_a_reference_cannot_be_assessed() {
    let (backend, _tmp, id) = with_recording(None).await;
    let error = call(
        &backend,
        "pronunciation-assessments-assess",
        &[json!({"recordingId": id})],
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        t("pronunciationAssessments.localReferenceRequired", &[])
    );
}

/// `cargo test --lib live_assessment -- --ignored --nocapture` with the nemotron server running.
#[tokio::test]
#[ignore = "needs the local ASR server on localhost:15001"]
async fn live_assessment_against_nemotron() {
    let (backend, _tmp, id) = with_recording(Some(REFERENCE)).await;
    let assessment = call(
        &backend,
        "pronunciation-assessments-assess",
        &[json!({"recordingId": id})],
    )
    .await
    .unwrap();
    println!(
        "{}",
        serde_json::to_string_pretty(&assessment["result"]["display"]).unwrap()
    );
    println!(
        "scores: pronunciation {}, accuracy {}, completeness {}, fluency {}",
        assessment["pronunciationScore"],
        assessment["accuracyScore"],
        assessment["completenessScore"],
        assessment["fluencyScore"]
    );
    assert!(assessment["pronunciationScore"].as_f64().unwrap() >= 50.0);
    assert!(
        assessment["result"]["words"][0]["duration"]
            .as_i64()
            .unwrap()
            > 0
    );
}
