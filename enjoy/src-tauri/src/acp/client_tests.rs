//! Cases of `scripts/check-acp-client.mjs` against the same scripted agent
//! (`scripts/fixtures/acp/fixture-agent.mjs`, run with node: a test double, not app runtime).

use super::client::{
    Event, EventFn, McpEndpoint, SessionInput, SessionResult, parse_models, run_session,
};
use super::error::AcpError;
use super::process::Launch;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub fn fixture_launch() -> Launch {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/fixtures/acp/fixture-agent.mjs");
    Launch {
        program: "node".into(),
        args: vec![fixture.display().to_string()],
        env: vec![],
        mcp_via_config: false,
    }
}

pub struct Options {
    pub model: Option<&'static str>,
    pub mcp: bool,
    pub system: Option<&'static str>,
    pub cancel: CancellationToken,
    pub events: Option<EventFn>,
    pub launch: Launch,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            model: None,
            mcp: false,
            system: None,
            cancel: CancellationToken::new(),
            events: None,
            launch: fixture_launch(),
        }
    }
}

pub async fn run(
    workspace: &Path,
    prompt: &str,
    options: Options,
) -> Result<SessionResult, AcpError> {
    run_session(SessionInput {
        launch: options.launch,
        workspace: workspace.to_path_buf(),
        model: options.model.map(str::to_string),
        system_prompt: options.system.map(str::to_string),
        mcp: options.mcp.then(|| McpEndpoint {
            url: "http://127.0.0.1:9/mcp".into(),
            token: "fixture-token".into(),
        }),
        prompt: Some(prompt.to_string()),
        timeout: Duration::from_secs(5),
        cancel: options.cancel,
        on_event: options.events,
    })
    .await
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

async fn assert_dead_after_pid_file(file: PathBuf) {
    let pid: i32 = std::fs::read_to_string(file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    for _ in 0..100 {
        if !alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("agent process {pid} outlived the session");
}

fn collector() -> (EventFn, Arc<Mutex<Vec<Event>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    (
        Arc::new(move |event| sink.lock().unwrap().push(event)),
        seen,
    )
}

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[tokio::test]
async fn streams_text_and_applies_an_explicit_model() {
    let ws = dir();
    let (events, seen) = collector();
    let result = run(
        ws.path(),
        "hello",
        Options {
            model: Some("fixture-large"),
            events: Some(events),
            ..Options::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result.text, "fixture fixture-large:hello");
    assert_eq!(result.model.as_deref(), Some("fixture-large"));
    let ids: Vec<_> = result.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["fixture-small", "fixture-large"]);
    assert_eq!(
        *seen.lock().unwrap(),
        [
            Event::Started,
            Event::Text("fixture ".into()),
            Event::Text("fixture-large:hello".into()),
            Event::Completed
        ]
    );
}

#[tokio::test]
async fn uses_the_default_model_and_rejects_an_unsupported_one() {
    let ws = dir();
    let result = run(ws.path(), "hello", Options::default()).await.unwrap();
    assert_eq!(result.model.as_deref(), Some("fixture-small"));
    let error = run(
        ws.path(),
        "hello",
        Options {
            model: Some("missing"),
            ..Options::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "native_model_unavailable");
}

#[tokio::test]
async fn maps_the_system_prompt_and_passes_the_proxy_environment() {
    let ws = dir();
    let result = run(
        ws.path(),
        "role-check",
        Options {
            system: Some("FIXTURE_SYSTEM_ROLE"),
            ..Options::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result.text, "fixture fixture-small:role-check");
    let mut launch = fixture_launch();
    let bypass = "localhost,127.0.0.1,::1,[::1]";
    for (name, value) in [
        ("HTTP_PROXY", "http://127.0.0.1:8123/"),
        ("HTTPS_PROXY", "http://127.0.0.1:8123/"),
        ("NO_PROXY", bypass),
        ("no_proxy", bypass),
    ] {
        launch.env.push((name.into(), value.into()));
    }
    let result = run(
        ws.path(),
        "proxy-env",
        Options {
            launch,
            ..Options::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result.text, "fixture fixture-small:proxy-env");
}

#[tokio::test]
async fn allows_one_declared_enjoy_tool_call_and_its_sparse_updates() {
    let ws = dir();
    let (events, seen) = collector();
    let result = run(
        ws.path(),
        "allowed-tool",
        Options {
            mcp: true,
            events: Some(events),
            ..Options::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result.text, "fixture fixture-small:allowed-tool");
    let tools: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::Tool(name) => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(tools, [Some("enjoy.get_job_context".to_string()), None]);
}

#[tokio::test]
async fn rejects_out_of_scope_tool_traffic_and_spoofed_names() {
    let ws = dir();
    for prompt in ["foreign-tool", "unknown-tool-update", "spoofed-tool"] {
        let error = run(
            ws.path(),
            prompt,
            Options {
                mcp: true,
                ..Options::default()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "native_foreign_tools", "{prompt}");
    }
    // Without an MCP server any tool call is out of scope.
    let error = run(ws.path(), "foreign-tool", Options::default())
        .await
        .unwrap_err();
    assert_eq!(error.code, "native_foreign_tools");
}

#[tokio::test]
async fn force_kills_an_agent_that_ignores_cancellation_after_a_violation() {
    let ws = dir();
    let started = Instant::now();
    let error = run(
        ws.path(),
        "ignore-cancel-foreign",
        Options {
            mcp: true,
            ..Options::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "native_foreign_tools");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_dead_after_pid_file(ws.path().join("ignore-cancel.pid")).await;
}

#[tokio::test]
async fn force_kills_an_agent_that_ignores_cancellation_after_the_text_limit() {
    let ws = dir();
    let started = Instant::now();
    let error = run(ws.path(), "ignore-cancel-output", Options::default())
        .await
        .unwrap_err();
    assert_eq!(error.code, "native_output_limit");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_dead_after_pid_file(ws.path().join("ignore-output-cancel.pid")).await;
}

#[tokio::test]
async fn honors_cancellation_before_start_and_during_a_prompt() {
    let ws = dir();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = run(
        ws.path(),
        "hello",
        Options {
            cancel,
            ..Options::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "native_cancelled");

    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let events: EventFn = Arc::new(move |event| {
        if event == Event::Started {
            trigger.cancel();
        }
    });
    let started = Instant::now();
    let error = run(
        ws.path(),
        "wait",
        Options {
            cancel,
            events: Some(events),
            ..Options::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "native_cancelled");
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn bounds_an_agent_that_never_answers_session_close() {
    let ws = dir();
    let started = Instant::now();
    let result = run(ws.path(), "hang-close", Options::default())
        .await
        .unwrap();
    assert_eq!(result.text, "fixture fixture-small:hang-close");
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn a_slow_agent_hits_the_timeout() {
    let ws = dir();
    let mut input = SessionInput {
        launch: fixture_launch(),
        workspace: ws.path().to_path_buf(),
        model: None,
        system_prompt: None,
        mcp: None,
        prompt: Some("wait".into()),
        timeout: Duration::from_millis(600),
        cancel: CancellationToken::new(),
        on_event: None,
    };
    input.timeout = Duration::from_millis(600);
    assert_eq!(run_session(input).await.unwrap_err().code, "native_timeout");
}

#[test]
fn parses_the_model_select_and_the_models_block() {
    let select = json!({"configOptions": [{"id": "model", "type": "select", "currentValue": "b",
        "options": [{"value": "a", "name": "A"}, {"name": "G", "options": [{"value": "b", "name": "B"}]}]}]});
    let (models, current) = parse_models(&select);
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(current.as_deref(), Some("b"));
    let block = json!({"models": {"currentModelId": "x/y", "availableModels": [{"modelId": "x/y", "name": "XY"}]}});
    let (models, current) = parse_models(&block);
    assert_eq!(models[0].name, "XY");
    assert_eq!(current.as_deref(), Some("x/y"));
}
