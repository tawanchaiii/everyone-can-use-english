//! Cases of `scripts/check-acp-text-service.mjs` that belong to the text service (the
//! IPC sender guard and profile scope are Electron-window concerns, covered by the
//! channel tests in `commands/acp.rs`). A scripted runner stands in for the agent.

use super::client::{Event, ModelOption, SessionInput, SessionResult};
use super::error::AcpError;
use super::process::Launch;
use super::text::{Resolver, Runner, TextRequest, TextService, UpdateFn};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

enum Plan {
    Success {
        chunks: Vec<&'static str>,
        model: &'static str,
    },
    /// Waits for cancellation, then reports a late chunk the service must not forward.
    Pending,
    Fail(&'static str),
}

/// A call as the agent saw it: workspace, model, system prompt, prompt.
type Seen = (PathBuf, Option<String>, Option<String>, Option<String>);

#[derive(Default)]
struct Calls {
    plans: Mutex<VecDeque<Plan>>,
    seen: Mutex<Vec<Seen>>,
}

fn service(calls: Arc<Calls>) -> TextService {
    let runner: Runner = {
        let calls = calls.clone();
        Arc::new(move |input: SessionInput| {
            let calls = calls.clone();
            Box::pin(async move {
                let plan = calls.plans.lock().unwrap().pop_front();
                if input.prompt.is_none() {
                    // A status handshake: one model, except for the agent named "claude".
                    return if input.launch.program.ends_with("claude") {
                        Err(AcpError::new("SECRET_TOKEN=/private/home"))
                    } else {
                        Ok(SessionResult {
                            text: String::new(),
                            model: Some("fixture-small".into()),
                            models: vec![ModelOption {
                                id: "fixture-small".into(),
                                name: "Fixture Small".into(),
                            }],
                        })
                    };
                }
                calls.seen.lock().unwrap().push((
                    input.workspace.clone(),
                    input.model.clone(),
                    input.system_prompt.clone(),
                    input.prompt.clone(),
                ));
                let emit = |event| input.on_event.as_ref().unwrap()(event);
                emit(Event::Started);
                match plan.unwrap_or(Plan::Success {
                    chunks: vec!["default"],
                    model: "m",
                }) {
                    Plan::Success { chunks, model } => {
                        for chunk in &chunks {
                            emit(Event::Text((*chunk).into()));
                        }
                        Ok(SessionResult {
                            text: chunks.concat(),
                            model: Some(model.into()),
                            models: vec![],
                        })
                    }
                    Plan::Pending => {
                        input.cancel.cancelled().await;
                        emit(Event::Text("late text after cancellation".into()));
                        Err(AcpError::cancelled())
                    }
                    Plan::Fail(code) => Err(AcpError::new(code)),
                }
            })
        })
    };
    let resolver: Resolver = Arc::new(|id| {
        Ok(Launch {
            program: id.into(),
            args: vec![],
            env: vec![],
            mcp_via_config: false,
        })
    });
    TextService::with(runner, resolver)
}

fn uuid(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

fn request(id: String, extra: Value) -> TextRequest {
    let mut base = json!({
        "requestId": id, "provider": "opencode",
        "messages": [{"role": "user", "content": "hello"}],
    });
    for (key, value) in extra.as_object().unwrap() {
        base[key] = value.clone();
    }
    serde_json::from_value(base).unwrap()
}

fn updates() -> (UpdateFn, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    (
        Arc::new(move |update| sink.lock().unwrap().push(update)),
        seen,
    )
}

async fn until(mut condition: impl FnMut() -> bool) {
    for _ in 0..250 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out");
}

#[tokio::test]
async fn status_lists_every_agent_and_sanitizes_failures() {
    let statuses = service(Arc::default()).status().await;
    let by_id = |id: &str| statuses.iter().find(|s| s.provider == id).unwrap();
    assert_eq!(statuses.len(), 5);
    assert!(by_id("opencode").available);
    assert!(by_id("antigravity").available);
    assert_eq!(
        by_id("opencode").models,
        [json!({"id": "fixture-small", "name": "Fixture Small"})]
    );
    assert_eq!(
        by_id("opencode").current_model.as_deref(),
        Some("fixture-small")
    );
    assert!(!by_id("claude").available);
    assert_eq!(
        by_id("claude").reason.as_deref(),
        Some("acp_request_failed")
    );
}

#[test]
fn rejects_malformed_requests_before_the_agent_is_reached() {
    let base = |messages: Value| json!({"requestId": uuid(1), "provider": "opencode", "messages": messages});
    // Shapes serde refuses (unknown fields, bad roles) never become a TextRequest.
    assert!(
        serde_json::from_value::<TextRequest>(
            json!({"requestId": uuid(1), "provider": "x", "messages": [], "extra": 1})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<TextRequest>(base(json!([{"role": "tool", "content": "bad"}])))
            .is_err()
    );
    assert!(
        serde_json::from_value::<TextRequest>(base(
            json!([{"role": "user", "content": "x", "extra": 1}])
        ))
        .is_err()
    );
}

#[tokio::test]
async fn rejects_requests_that_break_the_limits() {
    let calls = Arc::new(Calls::default());
    let service = service(calls.clone());
    let (publish, _) = updates();
    let big = "a".repeat(120_000);
    let many: Vec<Value> = (0..101)
        .map(|_| json!({"role": "user", "content": "x"}))
        .collect();
    let cases = [
        request("bad-id".into(), json!({})),
        request(uuid(2), json!({"model": "   "})),
        request(uuid(3), json!({"model": "m".repeat(201)})),
        request(uuid(4), json!({"messages": []})),
        request(
            uuid(5),
            json!({"messages": [{"role": "user", "content": ""}]}),
        ),
        request(uuid(6), json!({"messages": many})),
        request(
            uuid(7),
            json!({"messages": [{"role": "user", "content": big}, {"role": "user", "content": "b"}]}),
        ),
        request(uuid(8), json!({"provider": "unknown"})),
    ];
    for case in cases {
        let error = service.invoke(case, publish.clone()).await.unwrap_err();
        assert_eq!(error.code, "acp_request_invalid");
    }
    assert!(calls.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn streams_ordered_updates_and_removes_the_private_directory() {
    let calls = Arc::new(Calls::default());
    calls.plans.lock().unwrap().push_back(Plan::Success {
        chunks: vec!["fixture ", "answer"],
        model: "fixture-large",
    });
    let service = service(calls.clone());
    let (publish, seen) = updates();
    let id = uuid(10);
    let result = service
        .invoke(
            request(
                id.clone(),
                json!({"model": " fixture-large ", "messages": [
                    {"role": "system", "content": "SYSTEM_SECRET"},
                    {"role": "user", "content": "hello user"},
                    {"role": "assistant", "content": "prior assistant answer"},
                ]}),
            ),
            publish,
        )
        .await
        .unwrap();
    assert_eq!(
        (result.text.as_str(), result.model.as_deref()),
        ("fixture answer", Some("fixture-large"))
    );
    assert_eq!(
        *seen.lock().unwrap(),
        [
            json!({"requestId": id, "type": "started"}),
            json!({"requestId": id, "type": "text", "text": "fixture "}),
            json!({"requestId": id, "type": "text", "text": "answer"}),
        ]
    );
    let (workspace, model, system, prompt) = calls.seen.lock().unwrap()[0].clone();
    assert_eq!(model.as_deref(), Some("fixture-large"));
    assert_eq!(system.as_deref(), Some("SYSTEM_SECRET"));
    let prompt = prompt.unwrap();
    assert!(prompt.contains("Do not use files, terminals, external tools, or MCP servers"));
    let conversation: Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
    assert_eq!(
        conversation,
        json!([{"role": "user", "content": "hello user"}, {"role": "assistant", "content": "prior assistant answer"}])
    );
    assert!(!workspace.exists());
}

#[tokio::test]
async fn an_empty_answer_and_an_agent_failure_surface_as_codes() {
    let calls = Arc::new(Calls::default());
    calls.plans.lock().unwrap().push_back(Plan::Success {
        chunks: vec!["  "],
        model: "m",
    });
    calls
        .plans
        .lock()
        .unwrap()
        .push_back(Plan::Fail("native_process_failed"));
    let service = service(calls);
    let (publish, _) = updates();
    let empty = service
        .invoke(request(uuid(1), json!({})), publish.clone())
        .await
        .unwrap_err();
    assert_eq!(empty.code, "acp_empty_response");
    let failed = service
        .invoke(request(uuid(2), json!({})), publish)
        .await
        .unwrap_err();
    assert_eq!(failed.code, "native_process_failed");
}

#[tokio::test]
async fn rejects_duplicates_and_cancels_with_cleanup_and_no_late_text() {
    let calls = Arc::new(Calls::default());
    calls.plans.lock().unwrap().push_back(Plan::Pending);
    let service = Arc::new(service(calls.clone()));
    let (publish, seen) = updates();
    let id = uuid(11);
    let running = tokio::spawn({
        let (service, id, publish) = (service.clone(), id.clone(), publish.clone());
        async move { service.invoke(request(id, json!({})), publish).await }
    });
    until(|| !calls.seen.lock().unwrap().is_empty()).await;
    let busy = service
        .invoke(request(id.clone(), json!({})), publish)
        .await
        .unwrap_err();
    assert_eq!(busy.code, "acp_request_busy");
    service.cancel(&id).await;
    assert_eq!(running.await.unwrap().unwrap_err().code, "native_cancelled");
    assert_eq!(
        *seen.lock().unwrap(),
        [json!({"requestId": id, "type": "started"})]
    );
    assert!(!calls.seen.lock().unwrap()[0].0.exists());
    service.cancel("missing-request").await;
}

#[tokio::test]
async fn allows_four_at_once_and_close_cancels_them_all() {
    let calls = Arc::new(Calls::default());
    for _ in 0..4 {
        calls.plans.lock().unwrap().push_back(Plan::Pending);
    }
    let service = Arc::new(service(calls.clone()));
    let (publish, _) = updates();
    let runs: Vec<_> = (20..24)
        .map(|n| {
            let (service, publish) = (service.clone(), publish.clone());
            tokio::spawn(async move { service.invoke(request(uuid(n), json!({})), publish).await })
        })
        .collect();
    until(|| calls.seen.lock().unwrap().len() == 4).await;
    let fifth = service
        .invoke(request(uuid(24), json!({})), publish)
        .await
        .unwrap_err();
    assert_eq!(fifth.code, "acp_concurrency_limit");
    service.close().await;
    for run in runs {
        assert_eq!(run.await.unwrap().unwrap_err().code, "native_cancelled");
    }
    assert!(
        calls
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|(dir, ..)| !dir.exists())
    );
}

#[test]
fn only_stable_codes_reach_the_renderer() {
    for good in [
        "native_cancelled",
        "acp_request_busy",
        "profile_changed",
        "learning_not_ready",
    ] {
        assert_eq!(AcpError::new(good).safe_code(), good);
    }
    for bad in [
        "provider_secret",
        "SECRET_TOKEN=/private/home",
        "acp_",
        "native_Upper",
        "acp_a1",
    ] {
        assert_eq!(AcpError::new(bad).safe_code(), "acp_request_failed");
    }
}

/// Needs an installed and logged-in OpenCode: `cargo test live_opencode -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "calls the installed opencode"]
async fn live_opencode() {
    let service = TextService::new();
    let statuses = service.status().await;
    let opencode = statuses.iter().find(|s| s.provider == "opencode").unwrap();
    println!("status: {opencode:?}");
    assert!(opencode.available, "{:?}", opencode.reason);
    let (publish, seen) = updates();
    let result = service
        .invoke(
            request(uuid(99), json!({"messages": [{"role": "user", "content": "Reply with exactly one word: pong"}]})),
            publish,
        )
        .await
        .unwrap();
    println!(
        "answer: {result:?}; updates: {}",
        seen.lock().unwrap().len()
    );
    assert!(result.text.to_lowercase().contains("pong"));
    // An explicit model goes through the agent's own model switch.
    let chosen = opencode
        .models
        .iter()
        .find(|m| m["id"] == "opencode/big-pickle")
        .unwrap()["id"]
        .clone();
    let result = service
        .invoke(
            request(uuid(98), json!({"model": chosen, "messages": [{"role": "user", "content": "Reply with exactly one word: pong"}]})),
            updates().0,
        )
        .await
        .unwrap();
    println!("chosen model answer: {result:?}");
    assert_eq!(result.model.as_deref(), Some("opencode/big-pickle"));
}

/// Needs an installed and logged-in Antigravity CLI (`agy`): `cargo test live_antigravity -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "calls the installed antigravity CLI"]
async fn live_antigravity() {
    let service = TextService::new();
    let statuses = service.status().await;
    let agy = statuses
        .iter()
        .find(|s| s.provider == "antigravity")
        .unwrap();
    println!("status: {agy:?}");
    assert!(agy.available, "{:?}", agy.reason);
    assert!(!agy.models.is_empty(), "expected at least one model");
    let (publish, seen) = updates();
    let result = service
        .invoke(
            request(
                uuid(97),
                json!({
                    "provider": "antigravity",
                    "messages": [{"role": "user", "content": "Reply with exactly one word: pong"}],
                }),
            ),
            publish,
        )
        .await
        .unwrap();
    println!(
        "answer: {result:?}; updates: {}",
        seen.lock().unwrap().len()
    );
    assert!(result.text.to_lowercase().contains("pong"));
    let chosen = agy.models[0]["id"].as_str().unwrap().to_string();
    let result = service
        .invoke(
            request(
                uuid(96),
                json!({
                    "provider": "antigravity",
                    "model": chosen,
                    "messages": [{"role": "user", "content": "Reply with exactly one word: pong"}],
                }),
            ),
            updates().0,
        )
        .await
        .unwrap();
    println!("chosen model answer: {result:?}");
    assert_eq!(result.model.as_deref(), Some(chosen.as_str()));
}
