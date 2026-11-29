//! Agent child processes (`src/main/agents/process-manager.ts`): an allowlisted
//! environment, an own process group so one kill reaches every descendant, and a cap
//! on the bytes the agent may write.

use super::error::AcpError;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub const MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
const KILL_WAIT: Duration = Duration::from_secs(2);

/// How to start one agent: the program, its arguments and the variables it adds to the
/// allowlisted environment (proxy and auth values the caller already decided on).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// The agent takes the MCP server from its own config (`OPENCODE_CONFIG_CONTENT`)
    /// instead of ACP `session/new`, because its ACP path cannot turn Code Mode off.
    pub mcp_via_config: bool,
}

/// Variables a host agent needs to find its own login and config; everything else of
/// the app's environment stays out.
const INHERITED: [&str; 12] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "TMPDIR",
    "TERM",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_DIR",
];
const INHERITED_PREFIXES: [&str; 8] = [
    "LC_",
    "XDG_",
    "ANTHROPIC_",
    "OPENAI_",
    "GEMINI_",
    "GOOGLE_",
    "CODEX_",
    "CLAUDE_",
];

fn allowed_variable(name: &str) -> bool {
    INHERITED.contains(&name)
        || INHERITED_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// A running agent. Dropping it kills the whole process group.
pub struct AgentProcess {
    child: Child,
    pid: Option<u32>,
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<CappedReader<ChildStdout>>,
    pub output_limit: Arc<AtomicBool>,
}

impl AgentProcess {
    pub fn spawn(launch: &Launch, cwd: &Path) -> Result<Self, AcpError> {
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.args)
            .current_dir(cwd)
            .env_clear()
            .envs(std::env::vars().filter(|(name, _)| allowed_variable(name)))
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .env("NO_BROWSER", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        let mut child = command
            .spawn()
            .map_err(|_| AcpError::new("native_process_failed"))?;
        let output_limit = Arc::new(AtomicBool::new(false));
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .map(|out| CappedReader::new(out, MAX_OUTPUT_BYTES, output_limit.clone()));
        Ok(Self {
            pid: child.id(),
            child,
            stdin,
            stdout,
            output_limit,
        })
    }

    /// SIGKILL to the group, then reap the leader. Idempotent.
    pub async fn kill(&mut self) {
        self.kill_group();
        let _ = tokio::time::timeout(KILL_WAIT, self.child.wait()).await;
    }

    fn kill_group(&mut self) {
        if let Some(pid) = self.pid.take() {
            // SAFETY: killpg only sends a signal; `pid` was this child's pid and is its group id.
            unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
        }
    }
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        self.kill_group();
    }
}

/// Reads at most `limit` bytes, then fails and raises `exceeded`.
pub struct CappedReader<R> {
    inner: R,
    read: AtomicU64,
    limit: u64,
    exceeded: Arc<AtomicBool>,
}

impl<R> CappedReader<R> {
    fn new(inner: R, limit: u64, exceeded: Arc<AtomicBool>) -> Self {
        Self {
            inner,
            read: AtomicU64::new(0),
            limit,
            exceeded,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for CappedReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(poll, Poll::Ready(Ok(()))) {
            let added = (buf.filled().len() - before) as u64;
            let total = self.read.fetch_add(added, Ordering::Relaxed) + added;
            if total > self.limit {
                self.exceeded.store(true, Ordering::Relaxed);
                return Poll::Ready(Err(std::io::Error::other("agent output limit")));
            }
        }
        poll
    }
}

#[cfg(test)]
mod tests {
    use super::allowed_variable;

    #[test]
    fn the_child_gets_its_login_but_not_the_apps_secrets() {
        for kept in ["PATH", "HOME", "XDG_DATA_HOME", "OPENAI_API_KEY", "LC_ALL"] {
            assert!(allowed_variable(kept), "{kept}");
        }
        for dropped in [
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "ENJOY_MCP_TOKEN",
            "DATABASE_URL",
        ] {
            assert!(!allowed_variable(dropped), "{dropped}");
        }
    }
}
