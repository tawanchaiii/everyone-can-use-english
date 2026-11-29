//! The MCP server over real HTTP: the six tools, grant scope, and the 401/413/429 paths
//! of `mcp-server.ts`.

use super::mcp::{
    Candidate, CapabilityRegistry, Grant, Identity, LearningMcpApplication, McpServer,
    canonical_payload_hash,
};
use super::policy::LEARNING_MCP_TOOLS;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Default)]
struct App {
    submitted: Mutex<Vec<Candidate>>,
    /// `get_job_status` waits here, so concurrent calls pile up.
    gate: Notify,
    entered: std::sync::atomic::AtomicUsize,
}

impl LearningMcpApplication for App {
    fn get_job_context(&self, grant: &Grant) -> BoxFuture<'_, Result<Value, String>> {
        let job = grant.identity.job_id.clone();
        Box::pin(async move { Ok(json!({"jobId": job})) })
    }
    fn get_lesson_revision(&self, _: &Grant) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async { Err("Revision Missing!".to_string()) })
    }
    fn get_job_status(&self, _: &Grant) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async {
            self.entered
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.gate.notified().await;
            Ok(json!({"status": "running"}))
        })
    }
    fn submit_candidate(
        &self,
        _: &Grant,
        candidate: Candidate,
    ) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            self.submitted.lock().unwrap().push(candidate);
            Ok(json!({"accepted": true}))
        })
    }
}

fn uuid(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

fn identity() -> Identity {
    Identity {
        profile_id: "p".into(),
        connection_id: "c".into(),
        job_id: uuid(1),
        stage_id: uuid(2),
        attempt_id: uuid(3),
        revision_id: uuid(4),
    }
}

struct Fixture {
    server: McpServer,
    registry: Arc<CapabilityRegistry>,
    app: Arc<App>,
    client: reqwest::Client,
}

async fn start() -> Fixture {
    let registry = Arc::new(CapabilityRegistry::new(64));
    let app = Arc::new(App::default());
    let server = McpServer::start(registry.clone(), app.clone())
        .await
        .unwrap();
    Fixture {
        server,
        registry,
        app,
        client: reqwest::Client::new(),
    }
}

impl Fixture {
    fn token(&self, tools: &[&str]) -> String {
        self.registry
            .issue(identity(), tools, Duration::from_secs(60))
            .unwrap()
    }

    fn post(&self, token: Option<&str>, body: String) -> reqwest::RequestBuilder {
        let request = self
            .client
            .post(&self.server.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body);
        match token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    async fn rpc(&self, token: &str, method: &str, params: Value) -> Value {
        let body =
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        let response = self.post(Some(token), body).send().await.unwrap();
        assert_eq!(response.status(), 200, "{method}");
        response.json().await.unwrap()
    }

    async fn call(&self, token: &str, tool: &str, arguments: Value) -> Value {
        let reply = self
            .rpc(
                token,
                "tools/call",
                json!({"name": tool, "arguments": arguments}),
            )
            .await;
        let text = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        json!({"isError": reply["result"]["isError"], "body": serde_json::from_str::<Value>(&text).unwrap()})
    }
}

#[tokio::test]
async fn lists_exactly_the_granted_tools_with_schemas() {
    let f = start().await;
    let all = f.token(&LEARNING_MCP_TOOLS);
    let reply = f.rpc(&all, "tools/list", json!({})).await;
    let names: Vec<&str> = reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, LEARNING_MCP_TOOLS);
    let submit = &reply["result"]["tools"][3]["inputSchema"];
    assert_eq!(submit["additionalProperties"], false);
    assert!(
        submit["required"]
            .as_array()
            .unwrap()
            .contains(&json!("expectedRevisionId"))
    );

    let narrow = f.token(&["enjoy.get_job_context"]);
    let reply = f.rpc(&narrow, "tools/list", json!({})).await;
    assert_eq!(reply["result"]["tools"].as_array().unwrap().len(), 1);
    f.server.close().await;
}

#[tokio::test]
async fn read_tools_are_grant_scoped_and_errors_are_stable_codes() {
    let f = start().await;
    let token = f.token(&["enjoy.get_job_context", "enjoy.get_lesson_revision"]);
    let context = f.call(&token, "enjoy.get_job_context", json!({})).await;
    assert_eq!(context["body"], json!({"jobId": uuid(1)}));
    // An application error that is not a stable code is replaced.
    let failed = f.call(&token, "enjoy.get_lesson_revision", json!({})).await;
    assert_eq!(
        (failed["isError"].clone(), failed["body"].clone()),
        (
            json!(true),
            json!({"error": {"code": "application_failed"}})
        )
    );
    // A tool outside the grant is denied, and read tools take no arguments.
    let denied = f.call(&token, "enjoy.get_job_status", json!({})).await;
    assert_eq!(
        denied["body"],
        json!({"error": {"code": "capability_denied"}})
    );
    let extra = f
        .call(&token, "enjoy.get_job_context", json!({"jobId": "x"}))
        .await;
    assert_eq!(extra["body"], json!({"error": {"code": "schema_invalid"}}));
    f.server.close().await;
}

#[tokio::test]
async fn submissions_recompute_the_hash_and_must_match_the_grant() {
    let f = start().await;
    let token = f.token(&["enjoy.submit_mindmap", "enjoy.submit_exercises"]);
    let args = |revision: u32, extra: Value| {
        let mut base = json!({"schemaVersion": 1, "jobId": uuid(1), "stageId": uuid(2), "attemptId": uuid(3),
            "expectedRevisionId": uuid(revision), "payloadHash": "not-trusted", "payload": {"b": 1, "a": [true, null]}});
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    };
    let ok = f
        .call(&token, "enjoy.submit_mindmap", args(4, json!({})))
        .await;
    assert_eq!(ok["body"], json!({"accepted": true}));
    let seen = f.app.submitted.lock().unwrap()[0].clone();
    assert_eq!(
        seen.payload_hash,
        canonical_payload_hash(&json!({"a": [true, null], "b": 1})).unwrap()
    );
    assert_ne!(seen.payload_hash, "not-trusted");
    assert_eq!(seen.payload_hash.len(), 64);

    // Another revision, extra keys, bad ids or a bad exercise list never reach the application.
    for bad in [
        args(5, json!({})),
        args(4, json!({"jobId": "nope"})),
        args(4, json!({"surprise": true})),
        args(4, json!({"schemaVersion": 2})),
    ] {
        let reply = f.call(&token, "enjoy.submit_mindmap", bad).await;
        assert_eq!(reply["isError"], true);
    }
    let too_many: Vec<Value> = (0..49).map(|n| json!(n)).collect();
    let reply = f
        .call(
            &token,
            "enjoy.submit_exercises",
            args(4, json!({"payload": {"exercises": too_many}})),
        )
        .await;
    assert_eq!(reply["body"], json!({"error": {"code": "schema_invalid"}}));
    assert_eq!(f.app.submitted.lock().unwrap().len(), 1);
    f.server.close().await;
}

#[tokio::test]
async fn rejects_bad_bearers_oversized_bodies_and_malformed_json() {
    let f = start().await;
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    for token in [None, Some("short"), Some(&"A".repeat(43)[..])] {
        let response = f.post(token, body.clone()).send().await.unwrap();
        assert_eq!(response.status(), 401);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"error": {"code": "capability_denied"}})
        );
    }
    let token = f.token(&["enjoy.get_job_context"]);
    let big = format!("{{\"pad\":\"{}\"}}", "x".repeat(600 * 1024));
    let response = f.post(Some(&token), big).send().await.unwrap();
    assert_eq!(response.status(), 413);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"error": {"code": "body_too_large"}})
    );
    let response = f
        .post(Some(&token), "{not json".into())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    // Wrong method and path, and a foreign Host.
    let url = f.server.url.clone();
    assert_eq!(
        f.client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    assert_eq!(
        f.client
            .post(url.replace("/mcp", "/other"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let response = f
        .post(Some(&token), body)
        .header("host", "evil.test")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    f.server.close().await;
}

#[tokio::test]
async fn the_ninth_concurrent_request_gets_429() {
    let f = Arc::new(start().await);
    let token = f.token(&["enjoy.get_job_status"]);
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "enjoy.get_job_status", "arguments": {}}})
    .to_string();
    let waiting: Vec<_> = (0..8)
        .map(|_| {
            let (f, token, call) = (f.clone(), token.clone(), call.clone());
            tokio::spawn(async move { f.post(Some(&token), call).send().await.unwrap().status() })
        })
        .collect();
    for _ in 0..200 {
        if f.app.entered.load(std::sync::atomic::Ordering::SeqCst) == 8 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(f.app.entered.load(std::sync::atomic::Ordering::SeqCst), 8);
    let ninth = f.post(Some(&token), call).send().await.unwrap();
    assert_eq!(ninth.status(), 429);
    f.app.gate.notify_waiters();
    for task in waiting {
        assert_eq!(task.await.unwrap(), 200);
    }
}

#[test]
fn the_registry_expires_revokes_and_validates_grants() {
    let registry = CapabilityRegistry::new(2);
    let token = registry
        .issue(
            identity(),
            &["enjoy.get_job_status"],
            Duration::from_millis(50),
        )
        .unwrap();
    assert!(registry.resolve(&token).is_ok());
    assert!(
        registry
            .authorize(&token, &identity(), "enjoy.get_job_context")
            .is_err()
    );
    std::thread::sleep(Duration::from_millis(80));
    assert!(registry.resolve(&token).is_err());

    assert_eq!(
        registry.issue(identity(), &["shell.run"], Duration::from_secs(1)),
        Err("invalid_grant")
    );
    assert_eq!(
        registry.issue(identity(), &["enjoy.x"], Duration::from_secs(3600)),
        Err("invalid_grant")
    );
    let one = registry
        .issue(identity(), &["enjoy.x"], Duration::from_secs(5))
        .unwrap();
    registry
        .issue(identity(), &["enjoy.x"], Duration::from_secs(5))
        .unwrap();
    assert_eq!(
        registry.issue(identity(), &["enjoy.x"], Duration::from_secs(5)),
        Err("capability_limit")
    );
    registry.revoke_job(&uuid(1));
    assert!(registry.resolve(&one).is_err());
}

#[test]
fn the_payload_hash_ignores_key_order() {
    let a = canonical_payload_hash(&json!({"x": {"b": 1, "a": 2}, "y": [1, "s"]})).unwrap();
    let b = canonical_payload_hash(&json!({"y": [1, "s"], "x": {"a": 2, "b": 1}})).unwrap();
    assert_eq!(a, b);
    let mut deep = json!(1);
    for _ in 0..40 {
        deep = json!([deep]);
    }
    assert_eq!(canonical_payload_hash(&deep), Err("invalid_payload"));
}
