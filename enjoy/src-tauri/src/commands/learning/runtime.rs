//! `LearningRuntime` and `LearningProfileScope` of `src/main/learning/runtime.ts` and
//! `profile-scope.ts`. The immutable profile and connection binding is the [`Connected`]
//! that owns this runtime; the runtime adds the asset root, the serialized write
//! transaction, the closing state, the lease watchdog and the generation boundary.

use super::{assets, jobs};
use crate::backend::Connected;
use crate::db::{Db, rows};
use serde_json::{Map, Value, json};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use turso::Connection;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const WATCHDOG_INTERVAL: Duration = Duration::from_secs(1);
pub const PROVIDERS: [&str; 3] = ["codex", "claude", "azure-openai"];

/// The native generation path (`src/main/learning/native-generation.ts`): the capability
/// probe, `generate`, `retryGeneration`, `generateAsset`, `narrateMapNode`, and the provider
/// attempts they own. The ACP unit (W6.2) implements it; speech stages go through `crate::tts`.
pub trait Generation: Send + Sync {
    /// `capabilities({ fresh: true })`: one `{ provider, text, image, reason }` per provider.
    fn capabilities<'a>(&'a self, c: &'a Connected) -> BoxFuture<'a, Vec<Value>>;
    /// One generation action, its input already checked by the request schema.
    fn request<'a>(
        &'a self,
        c: &'a Connected,
        action: &'a str,
        input: &'a Map<String, Value>,
    ) -> BoxFuture<'a, Result<Value, String>>;
    /// `runtime.cancelAttempt`: stop the provider work an attempt owns and release it.
    fn cancel_attempt<'a>(&'a self, attempt_id: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// `isAttemptTracked`: provider cleanup for the attempt has not finished.
    fn is_attempt_tracked(&self, attempt_id: &str) -> bool;
}

/// Until W6.2 lands: generation actions answer `not_ported`, no provider work exists.
pub struct NotPorted;

impl Generation for NotPorted {
    fn capabilities<'a>(&'a self, _c: &'a Connected) -> BoxFuture<'a, Vec<Value>> {
        Box::pin(async {
            PROVIDERS
                .iter()
                .map(|provider| {
                    json!({"provider": provider, "text": false, "image": false, "reason": "native_unavailable"})
                })
                .collect()
        })
    }

    fn request<'a>(
        &'a self,
        _c: &'a Connected,
        action: &'a str,
        _input: &'a Map<String, Value>,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Err(format!("not_ported:learning-request:{action}")) })
    }

    fn cancel_attempt<'a>(&'a self, _attempt_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn is_attempt_tracked(&self, _attempt_id: &str) -> bool {
        false
    }
}

pub struct LearningRuntime {
    pub asset_root: PathBuf,
    pub generation: Box<dyn Generation>,
    /// `sharedWriteTails`: one learning write transaction at a time.
    writes: tokio::sync::Mutex<()>,
    closed: AtomicBool,
    health_error: Mutex<Option<String>>,
    /// The last refreshed capabilities; `None` until a refresh.
    capabilities: Mutex<Option<Vec<Value>>>,
    watchdog: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
}

impl LearningRuntime {
    /// `assetRoot` is `<canonical userData>/learning-assets`.
    pub fn new(user_data: PathBuf) -> Self {
        Self {
            asset_root: user_data.join("learning-assets"),
            generation: Box::new(NotPorted),
            writes: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
            health_error: Mutex::new(None),
            capabilities: Mutex::new(None),
            watchdog: Mutex::new(None),
        }
    }

    pub fn assert_open(&self) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            Err("profile_closed".into())
        } else {
            Ok(())
        }
    }

    pub fn health_error(&self) -> Option<String> {
        self.health_error
            .lock()
            .ok()
            .and_then(|error| error.clone())
    }

    pub fn set_health_error(&self, error: Option<&str>) {
        if let Ok(mut slot) = self.health_error.lock() {
            *slot = error.map(str::to_string);
        }
    }

    pub fn cached_capabilities(&self) -> Option<Vec<Value>> {
        self.capabilities
            .lock()
            .ok()
            .and_then(|cached| cached.clone())
    }

    pub fn cache_capabilities(&self, capabilities: Vec<Value>) {
        if let Ok(mut slot) = self.capabilities.lock() {
            *slot = Some(capabilities);
        }
    }

    /// `LearningStorage.transaction`: an immediate transaction on its own connection,
    /// committed when `operation` succeeds and rolled back when it fails.
    pub async fn write<T>(
        &self,
        db: &Db,
        operation: impl AsyncFnOnce(&Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        let _turn = self.writes.lock().await;
        self.assert_open()?;
        let conn = db.conn()?;
        rows::execute(&conn, "BEGIN IMMEDIATE", vec![]).await?;
        match operation(&conn).await {
            Ok(value) => {
                rows::execute(&conn, "COMMIT", vec![]).await?;
                Ok(value)
            }
            Err(error) => {
                let _ = rows::execute(&conn, "ROLLBACK", vec![]).await;
                Err(error)
            }
        }
    }

    /// `close`/`quiesce`: no new work starts, and the write in flight finishes first.
    pub async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(handle) = self.watchdog.lock().ok().and_then(|mut slot| slot.take()) {
            handle.abort();
        }
        drop(self.writes.lock().await);
    }
}

/// `LearningRuntime.open`: prepare the asset store, mark work a previous run left running
/// as interrupted, drop unreferenced asset files, then start the lease watchdog.
pub async fn open(connected: &Arc<Connected>) -> Result<(), String> {
    let result = async {
        assets::initialize(&connected.learning.asset_root)?;
        assets::cleanup_staging(&connected.learning.asset_root)?;
        jobs::recover_interrupted(connected).await?;
        let referenced = assets::referenced_paths(connected).await?;
        assets::cleanup_unreferenced(&connected.learning.asset_root, &referenced)?;
        Ok::<(), String>(())
    }
    .await;
    if let Err(error) = result {
        connected.learning.close().await;
        return Err(error);
    }
    let weak = Arc::downgrade(connected);
    let handle = tauri::async_runtime::spawn(watchdog(weak));
    if let Ok(mut slot) = connected.learning.watchdog.lock() {
        *slot = Some(handle);
    }
    Ok(())
}

async fn watchdog(connected: Weak<Connected>) {
    loop {
        tokio::time::sleep(WATCHDOG_INTERVAL).await;
        let Some(connected) = connected.upgrade() else {
            return;
        };
        if connected.learning.assert_open().is_err() {
            return;
        }
        let outcome = tick(&connected).await;
        connected.learning.set_health_error(match outcome {
            Ok(()) => None,
            Err(_) => Some("learning_watchdog_failed"),
        });
    }
}

/// `tick`: expire stale leases and stop the provider work behind them.
/// shortcut: a failed stop is not retried on the next tick (Electron's `pendingStops`); only
/// W6.2 provider work can fail to stop, so add the retry set with it.
async fn tick(connected: &Connected) -> Result<(), String> {
    for attempt_id in jobs::expire_leases(connected).await? {
        connected
            .learning
            .generation
            .cancel_attempt(&attempt_id)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
pub(super) mod tests {
    use super::*;
    use crate::commands::learning::storage::{self, STAGE_ATTEMPT};

    /// A fresh profile database with its learning runtime opened, as `db-connect` does.
    pub(crate) async fn open_profile(dir: &std::path::Path) -> Arc<Connected> {
        let user_data = std::fs::canonicalize(dir).unwrap();
        let db = Db::open(&user_data.join("db.sqlite"), &user_data.join("backup"))
            .await
            .unwrap();
        let connected = Arc::new(Connected {
            db,
            connection_id: uuid::Uuid::new_v4().to_string(),
            profile_id: "local".into(),
            learning: LearningRuntime::new(user_data),
        });
        open(&connected).await.unwrap();
        connected
    }

    pub(crate) async fn sql(c: &Connected, statement: &str) {
        rows::execute(&c.db.conn().unwrap(), statement, vec![])
            .await
            .unwrap();
    }

    const DATE: &str = "'2026-01-01 00:00:00.000 +00:00'";

    #[tokio::test]
    async fn open_clears_staging_and_unreferenced_files_but_keeps_referenced_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path())
            .unwrap()
            .join("learning-assets");
        std::fs::create_dir_all(root.join(".staging")).unwrap();
        let kept = "11111111-1111-4111-8111-111111111111.wav";
        let orphan = "22222222-2222-4222-8222-222222222222.png";
        for name in [kept, orphan, "notes.txt", ".staging/.x.stage"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let first = open_profile(dir.path()).await;
        assert!(!root.join(orphan).exists());
        assert!(!root.join(kept).exists(), "no row referenced it yet");
        sql(&first, &format!("INSERT INTO generated_assets (id, profile_id, created_at, updated_at, slot_id, relative_path, kind, mime_type, sha256, size_bytes) VALUES ('11111111-1111-4111-8111-111111111111', 'local', {DATE}, {DATE}, '33333333-3333-4333-8333-333333333333', '{kept}', 'audio', 'audio/wav', 'x', 1)")).await;
        for name in [kept, orphan, ".staging/.y.stage"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        first.learning.close().await;
        let _second = open_profile(dir.path()).await;
        assert!(root.join(kept).exists());
        assert!(!root.join(orphan).exists());
        assert!(
            root.join("notes.txt").exists(),
            "only asset-shaped names are touched"
        );
        assert_eq!(std::fs::read_dir(root.join(".staging")).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn closed_runtime_refuses_writes() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_profile(dir.path()).await;
        c.learning.close().await;
        let refused = c.learning.write(&c.db, async |_| Ok(())).await;
        assert_eq!(refused, Err("profile_closed".to_string()));
    }

    #[tokio::test]
    async fn expire_leases_interrupts_attempts_without_a_live_lease_of_this_connection() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_profile(dir.path()).await;
        let id = |n: u32| format!("aaaaaaaa-0000-4000-8000-{n:012}");
        sql(&c, &format!("INSERT INTO generation_jobs (id, profile_id, created_at, updated_at, resource_type, resource_id, revision_id, request_key, state) VALUES ('{}', 'local', {DATE}, {DATE}, 'map', '{}', '{}', 'k', 'running')", id(1), id(90), id(91))).await;
        let live = format!(
            "{{\"leaseExpiresAt\":4102444800000,\"ownerConnectionId\":\"{}\"}}",
            c.connection_id
        );
        let foreign = "{\"leaseExpiresAt\":4102444800000,\"ownerConnectionId\":\"other\"}";
        let lapsed = format!(
            "{{\"leaseExpiresAt\":1,\"ownerConnectionId\":\"{}\"}}",
            c.connection_id
        );
        for (stage, attempt, metadata) in [(2, 3, live.as_str()), (4, 5, foreign), (6, 7, &lapsed)]
        {
            sql(&c, &format!("INSERT INTO generation_stages (id, profile_id, created_at, updated_at, job_id, key, kind, state, active_attempt_id, expected_revision_id) VALUES ('{}', 'local', {DATE}, {DATE}, '{}', 'k{stage}', 'map', 'running', '{}', '{}')", id(stage), id(1), id(attempt), id(91))).await;
            sql(&c, &format!("INSERT INTO stage_attempts (id, profile_id, created_at, updated_at, stage_id, ordinal, state, provider, started_at, metadata) VALUES ('{}', 'local', {DATE}, {DATE}, '{}', 1, 'running', 'codex', {DATE}, '{metadata}')", id(attempt), id(stage))).await;
        }
        let mut expired = jobs::expire_leases(&c).await.unwrap();
        expired.sort();
        assert_eq!(expired, vec![id(5), id(7)]);
        let conn = c.db.conn().unwrap();
        let attempt = async |n: u32| {
            storage::find_one(&conn, &c, &STAGE_ATTEMPT, &[("id", json!(id(n)))])
                .await
                .unwrap()
                .unwrap()
        };
        assert_eq!(attempt(3).await["state"], "running");
        let stale = attempt(5).await;
        assert_eq!(
            (stale["state"].as_str(), stale["errorCode"].as_str()),
            (Some("interrupted"), Some("lease_expired"))
        );
        let job = jobs::get(&c, &json!(id(1))).await.unwrap();
        assert_eq!(job["job"]["state"], "interrupted");
        let states: Vec<&Value> = job["stages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|stage| &stage["state"])
            .collect();
        assert_eq!(states, ["running", "awaiting_retry", "awaiting_retry"]);
    }
}
