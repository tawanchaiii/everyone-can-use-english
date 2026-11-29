//! Generation against the scripted ACP agent (`scripts/fixtures/acp/fixture-agent.mjs`, run
//! with node: a test double, not app runtime), a mock local TTS server and a mock Azure
//! OpenAI server. The agent plays `rust/app-cases/ipc/fixtures/learning-generation.json`:
//! per lesson topic or map title, the payloads it submits through the Enjoy MCP tools.

use super::application::AttemptIds;
use super::generation::AGENT_PROVIDERS;
use super::runtime::tests::{open_profile, open_profile_with};
use super::storage::{self, Row, to_row};
use super::{azure, jobs};
use crate::acp::process::Launch;
use crate::backend::Connected;
use crate::http::test_http::{MockServer, Reply};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn manifest(path: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(path)
        .display()
        .to_string()
}

fn script() -> Value {
    let text = std::fs::read_to_string(manifest(
        "../rust/app-cases/ipc/fixtures/learning-generation.json",
    ))
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

/// Every learning agent is the fixture agent playing the shared script.
pub fn fixture_agents() -> crate::acp::text::Resolver {
    Arc::new(|id: &str| {
        if !AGENT_PROVIDERS.contains(&id) {
            return Err("native_unavailable".to_string());
        }
        Ok(Launch {
            program: "node".into(),
            args: vec![manifest("../scripts/fixtures/acp/fixture-agent.mjs")],
            env: vec![(
                "ENJOY_FIXTURE_LEARNING".into(),
                manifest("../rust/app-cases/ipc/fixtures/learning-generation.json"),
            )],
            mcp_via_config: false,
        })
    })
}

fn brief(topic: &str, audio: bool) -> Value {
    json!({
        "topic": topic, "keywords": ["cup"], "level": "A1", "length": "medium", "imageCount": 0,
        "audio": audio,
        "targets": [{"id": "cup", "term": "cup", "sense": "a drinking container",
            "definition": "A small container for a drink.", "translationVi": "cốc",
            "example": "I have a cup of tea."}],
    })
}

async fn lesson(c: &Connected, topic: &str, audio: bool) -> (Value, Value) {
    let created = storage::create_lesson(c, &to_row(json!({ "brief": brief(topic, audio) })))
        .await
        .unwrap();
    (
        created["lesson"]["id"].clone(),
        created["revision"]["id"].clone(),
    )
}

async fn request(c: &Arc<Connected>, action: &str, input: Value) -> Result<Value, String> {
    c.learning
        .generation
        .request(c, action, &to_row(input))
        .await
}

async fn idle(c: &Connected) {
    let start = Instant::now();
    while c.learning.generation.busy() {
        assert!(
            start.elapsed()
                < Duration::from_secs(if std::env::var_os("ENJOY_LIVE_WAIT").is_some() {
                    600
                } else {
                    60
                }),
            "generation never settled"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn job(c: &Connected, id: &Value) -> Value {
    jobs::get(c, id).await.unwrap()
}

fn states(job: &Value, list: &str) -> Vec<String> {
    job[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["state"].as_str().unwrap().to_string())
        .collect()
}

fn attempt_dirs(c: &Connected) -> usize {
    let root = c
        .learning
        .asset_root
        .parent()
        .unwrap()
        .join("native-jobs")
        .join(&c.connection_id);
    std::fs::read_dir(root).map_or(0, |dir| dir.count())
}

const MP3: &[u8] = include_bytes!("../../../../samples/speech.mp3");

#[tokio::test]
async fn opencode_generates_a_lesson_through_the_mcp_tools_and_its_narration_stage_runs() {
    let dir = tempfile::tempdir().unwrap();
    let c = open_profile_with(dir.path(), fixture_agents()).await;
    let tts = MockServer::start(vec![Reply::bytes(200, "audio/mpeg", MP3)]).await;
    let config = json!({"engine": "local_server", "model": "kokoro", "voice": "af_heart", "baseUrl": tts.base_url("/v1")});
    crate::commands::user_settings::set(&c, "tts_config", config)
        .await
        .unwrap();
    let (lesson_id, revision_id) = lesson(&c, "A cup of tea", true).await;
    let started = request(
        &c,
        "generate",
        json!({
            "provider": "opencode", "resourceType": "lesson", "resourceId": lesson_id,
            "revisionId": revision_id, "requestKey": "gen-1",
        }),
    )
    .await
    .unwrap();
    idle(&c).await;

    let state = job(&c, &started["jobId"]).await;
    assert_eq!(state["job"]["state"], "completed", "{state}");
    assert_eq!(states(&state, "stages"), ["completed", "completed"]);
    assert_eq!(state["stages"][1]["kind"], "audio");
    assert_eq!(state["attempts"][0]["provider"], "opencode");
    assert_eq!(state["attempts"][1]["provider"], "speech");

    let stored = storage::get_lesson(&c, &lesson_id).await.unwrap();
    let wanted = &script()["A cup of tea"]["payloads"][0];
    assert_eq!(stored["lesson"]["title"], "Tea time");
    let revision = &stored["revisions"][0];
    assert_eq!(
        (&revision["status"], &revision["content"]),
        (&json!("ready"), wanted)
    );
    assert_eq!(revision["provenance"]["provider"], "opencode");
    let asset = &stored["assets"][0];
    assert_eq!(
        (&asset["kind"], &asset["mimeType"]),
        (&json!("audio"), &json!("audio/mpeg"))
    );
    assert_eq!(stored["slots"][0]["selectedAssetId"], asset["id"]);
    assert_eq!(
        tts.requests()[0].json()["input"],
        wanted["sections"][0]["text"]
    );

    assert_eq!(attempt_dirs(&c), 0, "the attempt workspace is removed");
    assert!(
        !c.learning
            .generation
            .is_attempt_tracked(state["attempts"][0]["id"].as_str().unwrap())
    );

    // The same request key answers the same job and starts nothing.
    let again = request(
        &c,
        "generate",
        json!({
            "provider": "opencode", "resourceType": "lesson", "resourceId": lesson_id,
            "revisionId": revision_id, "requestKey": "gen-1",
        }),
    )
    .await
    .unwrap();
    idle(&c).await;
    assert_eq!(again, started);
    assert_eq!(
        job(&c, &started["jobId"]).await["attempts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn an_answer_the_validator_rejects_stays_on_the_draft_and_fails_the_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let c = open_profile_with(dir.path(), fixture_agents()).await;
    let (lesson_id, revision_id) = lesson(&c, "Broken tea", false).await;
    let started = request(
        &c,
        "generate",
        json!({
            "provider": "codex", "resourceType": "lesson", "resourceId": lesson_id,
            "revisionId": revision_id, "requestKey": "gen-1",
        }),
    )
    .await
    .unwrap();
    idle(&c).await;

    let state = job(&c, &started["jobId"]).await;
    assert_eq!(state["job"]["state"], "failed");
    let attempt = &state["attempts"][0];
    assert_eq!(attempt["errorCode"], "native_submission_missing");
    assert_eq!(attempt["metadata"]["invalidSubmissions"], 1);
    let stored = storage::get_lesson(&c, &lesson_id).await.unwrap();
    let revision = &stored["revisions"][0];
    assert_eq!(revision["status"], "draft");
    assert_eq!(revision["content"], script()["Broken tea"]["payloads"][0]);
    assert_eq!(revision["provenance"]["outcome"], "invalid");
    assert_eq!(
        revision["validation"][0]["code"], "duplicate_id",
        "{revision}"
    );

    // A retry is a new attempt of the same stage.
    let stage_id = state["stages"][0]["id"].clone();
    request(
        &c,
        "retryGeneration",
        json!({"jobId": started["jobId"], "stageId": stage_id, "provider": "claude"}),
    )
    .await
    .unwrap();
    idle(&c).await;
    let state = job(&c, &started["jobId"]).await;
    assert_eq!(states(&state, "attempts"), ["failed", "failed"]);
    assert_eq!(state["attempts"][1]["provider"], "claude");
}

#[tokio::test]
async fn cancelling_a_job_stops_the_agent_and_removes_its_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let c = open_profile_with(dir.path(), fixture_agents()).await;
    let (lesson_id, revision_id) = lesson(&c, "Slow tea", false).await;
    let started = request(
        &c,
        "generate",
        json!({
            "provider": "codex", "resourceType": "lesson", "resourceId": lesson_id,
            "revisionId": revision_id, "requestKey": "gen-1",
        }),
    )
    .await
    .unwrap();
    // Let the agent reach its wait inside the job.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(attempt_dirs(&c), 1);
    let clock = Instant::now();
    for attempt in jobs::cancel(&c, &started["jobId"]).await.unwrap() {
        let id = attempt["id"].as_str().unwrap();
        c.learning.generation.cancel_attempt(id).await.unwrap();
    }
    idle(&c).await;
    assert!(
        clock.elapsed() < Duration::from_secs(10),
        "the agent was stopped, not waited out"
    );
    let state = job(&c, &started["jobId"]).await;
    assert_eq!(state["job"]["state"], "cancelled");
    assert_eq!(states(&state, "attempts"), ["cancelled"]);
    assert_eq!(attempt_dirs(&c), 0);
}

#[tokio::test]
async fn a_map_is_generated_and_a_node_narration_without_speech_fails() {
    let dir = tempfile::tempdir().unwrap();
    let c = open_profile_with(dir.path(), fixture_agents()).await;
    let created = storage::create_map(&c, &to_row(json!({ "title": "Tea words" })))
        .await
        .unwrap();
    let (map_id, revision_id) = (
        created["map"]["id"].clone(),
        created["revision"]["id"].clone(),
    );
    let started = request(
        &c,
        "generate",
        json!({
            "provider": "claude", "resourceType": "map", "resourceId": map_id,
            "revisionId": revision_id, "requestKey": "map-1",
        }),
    )
    .await
    .unwrap();
    idle(&c).await;
    assert_eq!(
        job(&c, &started["jobId"]).await["job"]["state"],
        "completed"
    );
    let map = storage::get_map(&c, &map_id).await.unwrap();
    assert_eq!(map["revisions"][0]["status"], "ready", "{map}");

    let narration = request(
        &c,
        "narrateMapNode",
        json!({
            "mapId": map_id, "revisionId": revision_id, "nodeId": "tea", "requestKey": "n-1",
        }),
    )
    .await
    .unwrap();
    assert!(narration["assetId"].is_null());
    idle(&c).await;
    let state = job(&c, &narration["jobId"]).await;
    assert_eq!(state["job"]["state"], "failed");
    assert_eq!(state["attempts"][0]["errorCode"], "speech_not_configured");
}

#[tokio::test]
async fn an_agent_that_cannot_run_fails_before_a_job_starts() {
    let dir = tempfile::tempdir().unwrap();
    let c = open_profile_with(
        dir.path(),
        Arc::new(|_: &str| Err("acp_adapter_missing".to_string())),
    )
    .await;
    let (lesson_id, revision_id) = lesson(&c, "A cup of tea", false).await;
    let refused = request(
        &c,
        "generate",
        json!({
            "provider": "codex", "resourceType": "lesson", "resourceId": lesson_id,
            "revisionId": revision_id, "requestKey": "gen-1",
        }),
    )
    .await;
    assert_eq!(refused, Err("acp_adapter_missing".to_string()));
    let azure = request(
        &c,
        "generate",
        json!({
            "provider": "azure-openai", "resourceType": "lesson", "resourceId": lesson_id,
            "revisionId": revision_id, "requestKey": "gen-2",
        }),
    )
    .await;
    assert_eq!(azure, Err("azure_text_not_configured".to_string()));
    let capabilities = c.learning.generation.capabilities(&c).await;
    let reasons: Vec<&Value> = capabilities.iter().map(|item| &item["reason"]).collect();
    assert_eq!(
        reasons,
        [
            "acp_adapter_missing",
            "acp_adapter_missing",
            "acp_adapter_missing",
            "azure_text_not_configured"
        ]
    );
}

#[tokio::test]
async fn capabilities_handshake_with_each_agent() {
    let dir = tempfile::tempdir().unwrap();
    let c = open_profile_with(dir.path(), fixture_agents()).await;
    let capabilities = c.learning.generation.capabilities(&c).await;
    let providers: Vec<(&Value, &Value)> = capabilities
        .iter()
        .map(|item| (&item["provider"], &item["text"]))
        .collect();
    assert_eq!(
        providers,
        [
            (&json!("codex"), &json!(true)),
            (&json!("claude"), &json!(true)),
            (&json!("opencode"), &json!(true)),
            (&json!("azure-openai"), &json!(false)),
        ]
    );
}

/// An attempt of a fresh lesson's text stage, as `generate` would start it.
async fn text_attempt(c: &Connected, topic: &str) -> (Value, AttemptIds) {
    let (lesson_id, revision_id) = lesson(c, topic, false).await;
    let target: Row = to_row(
        json!({"resourceType": "lesson", "resourceId": lesson_id, "revisionId": revision_id}),
    );
    let stages = [jobs::NewStage {
        key: "text".into(),
        kind: "text",
        slot_id: Value::Null,
    }];
    let (job, stages) = jobs::create(c, &target, "k", &stages).await.unwrap();
    let attempt = jobs::begin_attempt(c, &stages[0]["id"], "azure-openai", false, 60_000)
        .await
        .unwrap();
    let id = |row: &Value| row.as_str().unwrap().to_string();
    let ids = AttemptIds {
        job_id: id(&job["id"]),
        stage_id: id(&stages[0]["id"]),
        attempt_id: id(&attempt["id"]),
        revision_id: id(&revision_id),
    };
    (lesson_id, ids)
}

fn chat(content: &str) -> Reply {
    Reply::json(
        200,
        json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": content}}]}),
    )
}

#[tokio::test]
async fn azure_retries_a_malformed_answer_then_submits_through_the_validator() {
    let dir = tempfile::tempdir().unwrap();
    let c = open_profile(dir.path()).await;
    let (lesson_id, ids) = text_attempt(&c, "A cup of tea").await;
    let lesson_json = script()["A cup of tea"]["payloads"][0].to_string();
    let server = MockServer::start(vec![
        chat("not json"),
        chat(&format!("```json\n{lesson_json}\n```")),
    ])
    .await;
    let config = azure::Config {
        key: "secret".into(),
        base_url: server.base_url("/openai/v1"),
        model: "gpt-x".into(),
    };
    azure::run(
        &c,
        &ids,
        "lesson",
        &config,
        "rule",
        &CancellationToken::new(),
        azure::TIMEOUT,
    )
    .await
    .unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/openai/v1/chat/completions");
    assert_eq!(requests[0].header("api-key"), Some("secret"));
    let body = requests[1].json();
    assert_eq!(
        (&body["model"], &body["response_format"]),
        (&json!("gpt-x"), &json!({"type": "json_object"}))
    );
    let prompt = body["messages"][0]["content"].as_str().unwrap();
    assert!(
        prompt.contains("[{\"code\":\"schema_invalid\"}]")
            && prompt.contains("Output JSON Schema:")
    );
    let stored = storage::get_lesson(&c, &lesson_id).await.unwrap();
    assert_eq!(stored["revisions"][0]["status"], "ready");
    assert_eq!(
        stored["revisions"][0]["provenance"]["provider"],
        "azure-openai"
    );
}

#[tokio::test]
async fn azure_maps_http_failures_and_cancellation_to_stable_codes() {
    let dir = tempfile::tempdir().unwrap();
    let c = open_profile(dir.path()).await;
    let (_, ids) = text_attempt(&c, "A cup of tea").await;
    for (status, code) in [
        (401, "azure_text_auth"),
        (429, "azure_text_quota"),
        (500, "azure_text_failed"),
    ] {
        let server = MockServer::start(vec![Reply::json(status, json!({}))]).await;
        let config = azure::Config {
            key: "k".into(),
            base_url: server.base_url("/v1"),
            model: "m".into(),
        };
        let result = azure::run(
            &c,
            &ids,
            "lesson",
            &config,
            "rule",
            &CancellationToken::new(),
            azure::TIMEOUT,
        )
        .await;
        assert_eq!(result, Err(code.to_string()));
    }
    let hanging = MockServer::start_hanging().await;
    let config = azure::Config {
        key: "k".into(),
        base_url: hanging.base_url("/v1"),
        model: "m".into(),
    };
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        stop.cancel();
    });
    let result = azure::run(&c, &ids, "lesson", &config, "rule", &cancel, azure::TIMEOUT).await;
    assert_eq!(result, Err("azure_text_cancelled".to_string()));
    let timed = azure::run(
        &c,
        &ids,
        "lesson",
        &config,
        "rule",
        &CancellationToken::new(),
        Duration::from_millis(200),
    )
    .await;
    assert_eq!(timed, Err("azure_text_timeout".to_string()));
}

/// One real generation with the OpenCode installed on this machine (its own login and
/// default model). `ENJOY_LIVE_WAIT=1 cargo test live_opencode -- --ignored --nocapture`
/// (the variable lifts the 60 s cap). OpenCode 2.4.2 gets our MCP server through its
/// config with Code Mode off (ADR-022); 2026-11-30 it completed in about 240 s.
#[tokio::test]
#[ignore = "needs an installed, signed-in opencode and network"]
async fn live_opencode_generates_a_short_lesson() {
    let dir = tempfile::tempdir().unwrap();
    let c = open_profile_with(dir.path(), crate::acp::TextService::new().resolver()).await;
    let brief = json!({
        "topic": "Ordering tea", "keywords": ["tea"], "level": "A1", "length": "short",
        "imageCount": 0, "audio": false,
        "targets": [{"id": "cup", "term": "cup", "sense": "a drinking container",
            "definition": "A small container for a drink.", "translationVi": "ถ้วย",
            "example": "I want a cup of tea."}],
    });
    let created = storage::create_lesson(&c, &to_row(json!({ "brief": brief })))
        .await
        .unwrap();
    let lesson_id = created["lesson"]["id"].clone();
    let clock = Instant::now();
    let started = request(
        &c,
        "generate",
        json!({
            "provider": "opencode", "resourceType": "lesson", "resourceId": lesson_id,
            "revisionId": created["revision"]["id"], "requestKey": "live-1",
        }),
    )
    .await
    .unwrap();
    idle(&c).await;
    let state = job(&c, &started["jobId"]).await;
    let stored = storage::get_lesson(&c, &lesson_id).await.unwrap();
    let revision = &stored["revisions"][0];
    println!(
        "live opencode: {:?} job={} attempt={} error={} revision={} title={} validation={}",
        clock.elapsed(),
        state["job"]["state"],
        state["attempts"][0]["state"],
        state["attempts"][0]["errorCode"],
        revision["status"],
        stored["lesson"]["title"],
        revision["validation"],
    );
    assert_eq!(state["job"]["state"], "completed", "{state}");
}
