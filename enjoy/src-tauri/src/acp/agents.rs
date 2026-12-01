//! Which agent CLIs are installed and how each one speaks ACP. ADR-004 drops the
//! bundled Codex and Claude adapters, so this only finds what the user already has:
//! OpenCode and Gemini speak ACP themselves; Claude and Codex need a separate adapter
//! program (`claude-agent-acp`, `codex-acp`, or `npx -y <package>`), reported as
//! `acp_adapter_missing` when neither exists. Nothing is installed for the user.

use super::process::Launch;
use serde_json::Value;
use std::path::PathBuf;

pub struct AgentSpec {
    pub id: &'static str,
    /// Programs that speak ACP, tried in order.
    pub programs: &'static [(&'static str, &'static [&'static str])],
    /// `npx` fallback package, when the agent only has an adapter.
    pub npx_package: Option<&'static str>,
    /// The agent's own CLI. Without an ACP program, its presence only picks the reason.
    pub cli: Option<&'static str>,
    /// The variable that points the adapter at that CLI (`acp-client.ts` `CODEX_PATH`,
    /// `CLAUDE_CODE_EXECUTABLE`), so it runs the user's install, not its bundled copy.
    pub cli_env: Option<&'static str>,
    /// ADR-023: OpenCode gets the MCP server through its config with Code Mode off.
    pub mcp_via_config: bool,
}

pub const AGENTS: [AgentSpec; 5] = [
    AgentSpec {
        id: "opencode",
        programs: &[("opencode", &["acp"])],
        npx_package: None,
        cli: None,
        cli_env: None,
        mcp_via_config: true,
    },
    AgentSpec {
        id: "antigravity",
        programs: &[("agy", &["acp"]), ("antigravity", &["acp"])],
        npx_package: None,
        cli: None,
        cli_env: None,
        mcp_via_config: false,
    },
    AgentSpec {
        id: "gemini",
        programs: &[("gemini", &["--acp"])],
        npx_package: None,
        cli: None,
        cli_env: None,
        mcp_via_config: false,
    },
    AgentSpec {
        id: "claude",
        programs: &[("claude-agent-acp", &[]), ("claude-code-acp", &[])],
        npx_package: Some("@agentclientprotocol/claude-agent-acp"),
        cli: Some("claude"),
        cli_env: Some("CLAUDE_CODE_EXECUTABLE"),
        mcp_via_config: false,
    },
    AgentSpec {
        id: "codex",
        programs: &[("codex-acp", &[])],
        npx_package: Some("@agentclientprotocol/codex-acp"),
        cli: Some("codex"),
        cli_env: Some("CODEX_PATH"),
        mcp_via_config: false,
    },
];

pub fn agent_ids() -> Vec<&'static str> {
    AGENTS.iter().map(|agent| agent.id).collect()
}

/// A Finder-launched app has a bare PATH, so the usual install folders are added.
pub fn search_path() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for sub in [
            ".local/bin",
            ".opencode/bin",
            "go/bin",
            ".bun/bin",
            ".cargo/bin",
        ] {
            dirs.push(home.join(sub));
        }
    }
    for fixed in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        dirs.push(fixed.into());
    }
    dirs
}

fn find_in(program: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    dirs.iter()
        .map(|dir| dir.join(program))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .and_then(|found| std::fs::canonicalize(found).ok())
}

/// The launch for one agent, or the status reason it cannot run.
pub fn resolve(
    spec: &AgentSpec,
    dirs: &[PathBuf],
    proxy: &[(String, String)],
) -> Result<Launch, &'static str> {
    let path = std::env::join_paths(dirs)
        .map(|joined| joined.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut env = proxy.to_vec();
    env.push(("PATH".into(), path));
    let cli = spec.cli.and_then(|cli| find_in(cli, dirs));
    if let (Some(var), Some(found)) = (spec.cli_env, &cli) {
        env.push((var.into(), found.to_string_lossy().into_owned()));
    }
    for (program, args) in spec.programs {
        if let Some(found) = find_in(program, dirs) {
            return Ok(Launch {
                program: found,
                args: args.iter().map(|a| a.to_string()).collect(),
                env,
                mcp_via_config: spec.mcp_via_config,
            });
        }
    }
    if let Some(package) = spec.npx_package {
        return match find_in("npx", dirs) {
            Some(npx) => Ok(Launch {
                program: npx,
                args: vec!["-y".into(), package.into()],
                env,
                mcp_via_config: spec.mcp_via_config,
            }),
            None => Err("acp_adapter_missing"),
        };
    }
    Err(if cli.is_some() {
        "acp_adapter_missing"
    } else {
        "native_unavailable"
    })
}

/// `OPENCODE_CONFIG_CONTENT` for one session: our MCP server as a remote server with
/// `codemode: false`, so OpenCode lists its tools directly and not behind `execute`.
/// The variable belongs to the child alone; the user's own OpenCode config is untouched.
pub fn opencode_config_env(server: &str, url: &str, token: &str) -> (String, String) {
    let config = serde_json::json!({"mcp": {server: {
        "type": "remote", "url": url, "oauth": false, "codemode": false,
        "headers": {"Authorization": format!("Bearer {token}")},
    }}});
    ("OPENCODE_CONFIG_CONTENT".into(), config.to_string())
}

const LOOPBACK_PROXY_BYPASS: &str = "localhost,127.0.0.1,::1,[::1]";

/// `nativeProxyEnvironmentFor`: the configured proxy for the child, loopback excluded.
pub fn proxy_environment(config: Option<&Value>) -> Vec<(String, String)> {
    let Some(config) = config.filter(|c| c.get("enabled").and_then(Value::as_bool) == Some(true))
    else {
        return vec![];
    };
    let Some(url) = config
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.trim().is_empty())
    else {
        return vec![];
    };
    let Ok(parsed) = crate::network_policy::assert_allowed_network_url(
        url,
        "native-subprocess",
        "configured-proxy",
    ) else {
        return vec![];
    };
    let url = parsed.to_string();
    [
        ("HTTP_PROXY", url.as_str()),
        ("HTTPS_PROXY", url.as_str()),
        ("NO_PROXY", LOOPBACK_PROXY_BYPASS),
        ("http_proxy", url.as_str()),
        ("https_proxy", url.as_str()),
        ("no_proxy", LOOPBACK_PROXY_BYPASS),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

pub fn spec(id: &str) -> Option<&'static AgentSpec> {
    AGENTS.iter().find(|agent| agent.id == id)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn install(dir: &Path, name: &str) {
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn finds_installed_agents_and_explains_the_missing_ones() {
        let empty = tempfile::tempdir().unwrap();
        let dirs = vec![empty.path().to_path_buf()];
        assert_eq!(
            resolve(spec("opencode").unwrap(), &dirs, &[]).unwrap_err(),
            "native_unavailable"
        );
        assert_eq!(
            resolve(spec("claude").unwrap(), &dirs, &[]).unwrap_err(),
            "acp_adapter_missing"
        );

        install(empty.path(), "opencode");
        let launch = resolve(spec("opencode").unwrap(), &dirs, &[]).unwrap();
        assert_eq!(launch.args, ["acp"]);
        assert!(launch.program.ends_with("opencode"));

        assert_eq!(
            resolve(spec("antigravity").unwrap(), &dirs, &[]).unwrap_err(),
            "native_unavailable"
        );
        install(empty.path(), "agy");
        let launch = resolve(spec("antigravity").unwrap(), &dirs, &[]).unwrap();
        assert_eq!(launch.args, ["acp"]);
        assert!(launch.program.ends_with("agy"));

        // The CLI alone is not an ACP agent: Codex needs its adapter or npx.
        install(empty.path(), "codex");
        assert_eq!(
            resolve(spec("codex").unwrap(), &dirs, &[]).unwrap_err(),
            "acp_adapter_missing"
        );
        install(empty.path(), "npx");
        let launch = resolve(spec("codex").unwrap(), &dirs, &[]).unwrap();
        assert_eq!(launch.args, ["-y", "@agentclientprotocol/codex-acp"]);
        // The adapter runs the installed CLI, not the copy npx bundles with it.
        let codex = std::fs::canonicalize(empty.path().join("codex")).unwrap();
        assert!(
            launch
                .env
                .contains(&("CODEX_PATH".into(), codex.to_string_lossy().into_owned())),
            "{:?}",
            launch.env
        );
        install(empty.path(), "codex-acp");
        assert!(
            resolve(spec("codex").unwrap(), &dirs, &[])
                .unwrap()
                .args
                .is_empty()
        );
    }

    #[test]
    fn only_opencode_takes_the_mcp_server_from_its_config_with_code_mode_off() {
        let via_config: Vec<_> = AGENTS
            .iter()
            .filter(|a| a.mcp_via_config)
            .map(|a| a.id)
            .collect();
        assert_eq!(via_config, ["opencode"]);
        let (name, content) = opencode_config_env("srv", "http://127.0.0.1:1/mcp", "tok");
        assert_eq!(name, "OPENCODE_CONFIG_CONTENT");
        let config: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(
            config,
            json!({"mcp": {"srv": {"type": "remote", "url": "http://127.0.0.1:1/mcp",
                "oauth": false, "codemode": false,
                "headers": {"Authorization": "Bearer tok"}}}})
        );
    }

    #[test]
    fn proxy_environment_follows_the_saved_setting() {
        assert!(proxy_environment(None).is_empty());
        assert!(
            proxy_environment(Some(
                &json!({"enabled": false, "url": "http://127.0.0.1:8123"})
            ))
            .is_empty()
        );
        let env = proxy_environment(Some(
            &json!({"enabled": true, "url": "http://127.0.0.1:8123"}),
        ));
        assert!(env.contains(&("HTTPS_PROXY".into(), "http://127.0.0.1:8123/".into())));
        assert!(env.contains(&("no_proxy".into(), LOOPBACK_PROXY_BYPASS.into())));
        assert!(
            proxy_environment(Some(&json!({"enabled": true, "url": "https://enjoy.bot"})))
                .is_empty()
        );
    }
}
