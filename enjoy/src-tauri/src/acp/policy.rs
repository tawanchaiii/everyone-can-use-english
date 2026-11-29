//! What an agent may do during a session: deny by default. The only calls allowed are
//! the Enjoy MCP tools of this session's own server (`acp-client.ts` toolIdentity,
//! isAllowedLearningTool, permissionResponse). Everything is read from the wire JSON,
//! because a host agent decides what it puts in a tool call.

use serde_json::Value;
use std::collections::HashSet;

/// `LEARNING_MCP_TOOL_NAMES` of `src/main/learning/tool-registry.ts`.
pub const LEARNING_MCP_TOOLS: [&str; 6] = [
    "enjoy.get_job_context",
    "enjoy.get_lesson_revision",
    "enjoy.get_job_status",
    "enjoy.submit_lesson_draft",
    "enjoy.submit_mindmap",
    "enjoy.submit_exercises",
];

/// Where a tool call says it comes from. Display names are never trusted.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ToolIdentity {
    /// One `(server, tool)` pair per source that named one (Codex-style `rawInput`,
    /// Claude-style `_meta.claudeCode.toolName`).
    pub claims: Vec<(String, String)>,
    pub display: Option<String>,
}

fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

fn direct_tool(server_name: &str, name: &str) -> Option<String> {
    let rest = name.strip_prefix(server_name)?.strip_prefix('_')?;
    LEARNING_MCP_TOOLS
        .iter()
        .find(|tool| tool.replace('.', "_") == rest)
        .map(|tool| tool.to_string())
}

pub fn tool_identity(server_name: &str, tool_call: &Value) -> ToolIdentity {
    let mut claims = Vec::new();
    let raw = tool_call.get("rawInput");
    if let (Some(server), Some(tool)) = (
        text(raw.and_then(|r| r.get("server"))),
        text(raw.and_then(|r| r.get("tool"))),
    ) {
        claims.push((server, tool));
    }
    let native = tool_call
        .pointer("/_meta/claudeCode/toolName")
        .and_then(Value::as_str);
    if let Some(native) = native {
        let prefix = format!("mcp__{server_name}__");
        // A name outside our server's prefix is a claim for some other server.
        let claim = native.strip_prefix(&prefix).map_or_else(
            || ("foreign".to_string(), native.to_string()),
            |encoded| {
                (
                    server_name.to_string(),
                    encoded.replacen("enjoy_", "enjoy.", 1),
                )
            },
        );
        claims.push(claim);
    }
    // OpenCode (direct MCP tools, Code Mode off): `<server>_<tool with . as _>` in both
    // `name` and `title`, empty `rawInput`. The server name is a per-session random id.
    let direct =
        |field: &str| text(tool_call.get(field)).and_then(|n| direct_tool(server_name, &n));
    if let Some(tool) = direct("name").filter(|tool| direct("title").as_ref() == Some(tool)) {
        claims.push((server_name.to_string(), tool));
    }
    ToolIdentity {
        claims,
        display: text(tool_call.get("name")).or_else(|| text(tool_call.get("title"))),
    }
}

impl ToolIdentity {
    /// Every source names this session's server and a known Enjoy tool, and there is a source.
    pub fn is_allowed(&self, server_name: &str) -> bool {
        !self.claims.is_empty()
            && self.claims.iter().all(|(server, tool)| {
                server == server_name && LEARNING_MCP_TOOLS.contains(&tool.as_str())
            })
    }

    pub fn tool(&self) -> Option<String> {
        self.claims.first().map(|(_, tool)| tool.clone())
    }
}

/// The `session/request_permission` answer: the `allow_once` option for a tool call
/// seen earlier and allowed, otherwise a cancelled outcome.
pub fn permission_option(
    request: &Value,
    server_name: &str,
    has_mcp: bool,
    allowed_ids: &HashSet<String>,
) -> Option<String> {
    let call = request.get("toolCall")?;
    let id = call.get("toolCallId")?.as_str()?;
    if !(has_mcp
        && allowed_ids.contains(id)
        && tool_identity(server_name, call).is_allowed(server_name))
    {
        return None;
    }
    request
        .get("options")?
        .as_array()?
        .iter()
        .find(|option| option.get("kind").and_then(Value::as_str) == Some("allow_once"))
        .and_then(|option| text(option.get("optionId")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn spoofed_names_and_split_claims_are_denied() {
        let ours = json!({"rawInput": {"server": "s1", "tool": "enjoy.get_job_context"},
            "_meta": {"claudeCode": {"toolName": "mcp__s1__enjoy_get_job_context"}}});
        assert!(tool_identity("s1", &ours).is_allowed("s1"));
        let foreign = json!({"name": "enjoy.get_job_context", "title": "mcp.enjoy.enjoy.get_job_context",
            "rawInput": {"server": "foreign", "tool": "enjoy.get_job_context"},
            "_meta": {"claudeCode": {"toolName": "mcp__foreign__enjoy_get_job_context"}}});
        assert!(!tool_identity("s1", &foreign).is_allowed("s1"));
        let split = json!({"rawInput": {"server": "foreign", "tool": "enjoy.get_job_context"},
            "_meta": {"claudeCode": {"toolName": "mcp__s1__enjoy_get_job_context"}}});
        assert!(!tool_identity("s1", &split).is_allowed("s1"));
        let shell = json!({"title": "Bash", "name": "Bash"});
        assert!(!tool_identity("s1", &shell).is_allowed("s1"));
        // OpenCode's direct names: both name and title, exactly our server's prefix.
        let direct = json!({"name": "s1_enjoy_submit_mindmap", "title": "s1_enjoy_submit_mindmap", "rawInput": {}});
        assert!(tool_identity("s1", &direct).is_allowed("s1"));
        assert_eq!(
            tool_identity("s1", &direct).tool().as_deref(),
            Some("enjoy.submit_mindmap")
        );
        for bad in [
            json!({"name": "s1_enjoy_submit_mindmap", "title": "execute"}),
            json!({"name": "s1_enjoy_submit_mindmap"}),
            json!({"name": "s2_enjoy_submit_mindmap", "title": "s2_enjoy_submit_mindmap"}),
            json!({"name": "s1_enjoy_delete_everything", "title": "s1_enjoy_delete_everything"}),
            json!({"name": "execute", "title": "execute", "rawInput": {}}),
            json!({"name": "s1_enjoy_get_job_context", "title": "s1_enjoy_get_job_context",
                "rawInput": {"server": "foreign", "tool": "enjoy.get_job_context"}}),
        ] {
            assert!(!tool_identity("s1", &bad).is_allowed("s1"), "{bad}");
        }
        let unknown = json!({"rawInput": {"server": "s1", "tool": "enjoy.delete_everything"}});
        assert!(!tool_identity("s1", &unknown).is_allowed("s1"));
    }
}
