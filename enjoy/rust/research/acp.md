# ACP domain port: Electron main -> Rust (Tauri v2)

Decision: drop the bundled `@agentclientprotocol/claude-agent-acp` (0.75.1) and `@agentclientprotocol/codex-acp` (1.10.0); use agent CLIs already installed. Paths below are under `enjoy/`.

## 1. Inventory (src/main/agents, lines as of branch feat/rust-anything)

| Responsibility | Where | Port fate |
|---|---|---|
| IPC `acp-status`, `acp-invoke`, `acp-cancel`; push `acp-update`; sender guard; safe error codes (`^(acp\|native\|profile\|learning)_[a-z_]{1,60}$`) | acp-ipc.ts:17-52; preload.ts:13-22 (`__ENJOY_APP__.acp.{status,invoke,cancel,onUpdate}`) | KEEP -> Tauri commands + `Channel`/events. Renderer callers: renderer/context/ai-settings-provider.tsx (acpStatuses), components/preferences/provider-settings.tsx:41-152 |
| Request validation, 4-task cap, per-request temp workspace + private home, cancel, profile-scope cancellation | acp-text-service.ts:44-193 (invoke 98+, cancel, close, status) | KEEP |
| Status = probe + ACP handshake for model list (30s) | acp-discovery.ts:20-81; acp-text-service.ts status() | KEEP, retarget to generic agent list |
| ACP session driver: initialize, session/new, set model via config option, prompt, text accumulation (8 MiB cap), cancel + 1s grace kill, scope-violation kill, bounded session close | acp-client.ts:465-647 (runAcpSession), 448 closeSessionBounded | KEEP (core) |
| Permission policy: allow only the Enjoy MCP tools, deny everything else; tool-identity parsing incl. spoofed display names | acp-client.ts:262-312 (toolIdentity, isAllowedLearningTool, permissionResponse), 536-575 | KEEP |
| Client capabilities: terminal=false, fs read/write=false | acp-client.ts:~575 | KEEP (trivial: no fs/terminal callbacks needed) |
| MCP server handed to the agent (HTTP + bearer), `http` mcpCapability required | acp-client.ts:329-337, 584 | KEEP |
| Safety system prompt | acp-client.ts:79-84 | KEEP |
| Env building: adapter env (CLAUDE_CODE_EXECUTABLE, CODEX_PATH, CODEX_CONFIG blob disabling shell/plugins/memories, INITIAL_AGENT_MODE=read-only, NO_BROWSER) | acp-client.ts:98-158 | CHANGES: see below |
| Proxy env (HTTP(S)_PROXY, NO_PROXY loopback) | proxy-environment.ts:1-29 | KEEP |
| Auth env allowlist | native-discovery.ts:20-82 (nativeAuthEnvironment) | KEEP, extend per agent |
| Native CLI discovery + `--version` + auth status probe (`codex login status`, `claude auth status --json`), KNOWN_VERSIONS gate | native-discovery.ts:89-150, 382-470 | KEEP discovery; version allowlist must be relaxed (see risk) |
| Executable pinning (realpath, size/mtime/sha, not inside job root), allowlisted env, process groups, line/output caps | process-manager.ts:251 (pinExecutable), 295, 456-904 | KEEP the safety (spawn in own process group, kill group, caps); pinning becomes realpath + hash-at-spawn |
| **Bundled-only: Node resolution + version check** | acp-client.ts:160-187 (nodeCandidates, resolveAcpNode), 354-375 (verifyNodeVersion) | DELETE |
| **Bundled-only: adapter package resolve, asar-unpack path, sha256 pin and re-verify** | acp-client.ts:189-240 (unpackedExternalPath, pinAdapterFile, verifyAdapterPin, resolveAcpAdapter, resolveAcpAdapterEntry); `ENJOY_CODEX_ACP_ENTRY` override | DELETE |
| **Bundled-only: reading host Codex mcp_servers to disable them via CODEX_CONFIG** | acp-client.ts:377-446 (readCodexMcpServerNames) | DELETE with the adapter (host agent runs with its own config; see risk) |
| **Bundled-only: Claude `_meta` options (`claudeCode.options`, mcpServers: {}) ** | acp-client.ts:314-327 | DELETE or reduce to whatever the chosen agent honours |
| Out of scope (not ACP, not bundled): non-ACP native adapters | claude-native.ts (stream-json CLI, `--strict-mcp-config`), codex-native.ts (app-server, image gen), acp-native.ts (thin wrapper) | Separate unit if learning jobs still use them; they spawn the user's CLI already |
| MCP server (learning tools) | src/main/learning/mcp-server.ts, tool-registry.ts | see section 4 |

## 2. Rust side: agent-client-protocol 5.6.1

Yes, it provides the client side. Evidence (docs.rs/agent-client-protocol/5.6.1, repo github.com/agentclientprotocol/rust-sdk):
- "What can you build": "Clients that talk to ACP agents"; roles `Client`, `Agent`, `Proxy`, `Conductor`; `Client.v1().name(..).connect_with(transport, async |cx| ..)` (stable v1; v2 behind `unstable_protocol_v2`).
- Quick start: `cx.send_request(InitializeRequest::new(ProtocolVersion::V1))`, `cx.build_session_cwd()` -> `SessionSetup { session }`, `session.send_prompt(..)`, `session.read_to_string()`. `v1::ActiveSession` reads updates from its own stream, so `session/update` streaming is available (read per-update API must be confirmed in a spike; `read_to_string` alone is not enough for chunk streaming).
- Spawning: cargo feature `process` gives `AcpAgent`/`AcpAgentConfig` (native subprocess over stdio); `stdio` feature is for the agent side. No default features: `agent-client-protocol = { version = "5", features = ["process"] }`. Generic `ConnectTo` also lets us pass our own byte streams (needed to spawn via our own process-group manager).
- Callbacks: `on_receive_request` handlers on the builder (permission, fs, terminal requests are schema types in `v1::schema`). We advertise no fs/terminal, so only `session/request_permission` needs a handler.
- Extras: `agent-client-protocol-rmcp` (bridge to rmcp), MCP-over-ACP behind `unstable_mcp_over_acp` (not needed; we use HTTP MCP).
- Cookbook crate `agent-client-protocol-cookbook` "Connecting as a client".

Versus `@agentclientprotocol/sdk` 1.4.0 here: used only as client: `client({name}).onRequest(requestPermission).onNotification(session.update)`, `app.connect(ndJsonStream(..))`, `agent.request(initialize | session.new | session.setConfigOption | session.prompt)`, `agent.notify(session.cancel)`. The Rust crate covers the same set. Gaps to check in spike: `session/set_config_option` (model selection) and `session/close` as typed requests (else use raw/untyped request); per-update streaming API on `ActiveSession`; v1 vs v2 negotiation (adapters serve v1 unless client asks v2 - stay on v1).

## 3. Agents installable/discoverable on macOS

On this machine (`command -v`, no installs): claude `~/.local/bin/claude` (2.1.332), codex `/opt/homebrew/bin/codex` (0.172.0), opencode `/opt/homebrew/bin/opencode` (v2.4.2), goose `~/go/bin/goose`, npx (fnm). Absent: gemini, codex-acp, claude-agent-acp, claude-code-acp, qwen, cursor-agent, copilot. `codex --help`, `claude --help`, `goose acp --help` print no "acp" line.

| Agent | Launch for ACP | Native ACP? | Source |
|---|---|---|---|
| OpenCode | `opencode acp` (confirmed: `opencode acp --help` works here); needs prior `opencode auth login` | yes | opencode.ai/docs/acp |
| Gemini CLI | `gemini --acp` (older: `--experimental-acp`) | yes | github.com/google-gemini/gemini-cli docs/cli/acp-mode.md |
| Claude Code | NOT native. Adapter `@agentclientprotocol/claude-agent-acp` via `npx`, or standalone release binary `claude-agent-acp` (macOS arm64, no Node; ships its own `claude`; `CLAUDE_CODE_EXECUTABLE` points it at the user's CLI, but then MCP servers go on that CLI's argv where other users can read headers/bearer) | adapter | github.com/agentclientprotocol/claude-agent-acp README (formerly zed-industries/claude-code-acp) |
| Codex | NOT native. Adapter `@agentclientprotocol/codex-acp` (agentclientprotocol/codex-acp; old `@zed-industries/codex-acp` is superseded) via npx or release binary `codex-acp`; it starts the Codex App Server from the installed codex | adapter | github.com/agentclientprotocol/codex-acp README, github.com/zed-industries/codex-acp README |
| Others in registry | Goose, Kimi, Qwen Code, Copilot (preview), Junie, Kiro, Cline, OpenHands, Pi (pi-acp) | mixed | agentclientprotocol.com/overview/agents |

Implication: dropping the bundle does NOT remove the adapter requirement for Claude and Codex. Their ACP side is a separate program (Node package or standalone binary). Only OpenCode and Gemini are "installed CLI + flag". Plan: discovery table `{id, probe binary, launch argv, auth probe}`; for Claude/Codex discover an adapter (`claude-agent-acp`/`codex-acp` on PATH, then `npx -y @agentclientprotocol/...` if npx exists) and report `adapter_missing` otherwise. Do not auto-install.

## 4. MCP server Enjoy exposes

src/main/learning/mcp-server.ts (`createLearningMcpServer`, node:http on 127.0.0.1 ephemeral port, bearer token -> capability grant, per-request `McpServer` "Enjoy Learning MCP" 0.1.0 + `StreamableHTTPServerTransport` stateless; body cap, concurrency cap, 401/413/429 paths). Tools (tool-registry.ts `LEARNING_MCP_TOOL_NAMES`): `enjoy.get_job_context`, `enjoy.get_lesson_revision`, `enjoy.get_job_status` (read), `enjoy.submit_lesson_draft`, `enjoy.submit_mindmap`, `enjoy.submit_exercises` (submit; zod schemas from lib/learning-schemas, payloadHash recomputed server side). Claude sees them as `mcp__enjoy__enjoy_*` (claude-native.ts:23-36); the ACP path uses a per-session name `enjoy_learning_<uuid>` (acp-client.ts:~489).

Rust: `rmcp` 3.12.0 (crates.io, github.com/modelcontextprotocol/rust-sdk; stable spec 2026-07-28, compatible with 2025-11-25) with streamable HTTP server transport (axum), `rmcp-macros` for tools, `schemars` for input schemas (replace zod; keep the JSON Schema output identical). Mount behind axum with a bearer middleware; stateless mode. Verify the exact feature names (`server`, `transport-streamable-http-server`) at implementation.

## 5. Port plan (one verifiable unit each)

Existing proofs: scripts/check-acp-client.mjs (296 lines, 20+ cases incl. cancel, kill-on-violation, text limit, bounded close, proxy env, model select), check-acp-text-service.mjs (567), check-acp-chat-model.mjs (211), all driven by scripts/fixtures/acp/fixture-agent.mjs (a scripted ACP agent). e2e/local-acp.spec.ts (provider lesson flow, cancel, unavailable model) and local-acp-errors.spec.ts.

1. Fixture + harness: reuse `fixture-agent.mjs` unchanged (Node only in tests) as the stand-in agent. Proof: `cargo test` spawns it over stdio.
2. Process layer: spawn in own process group, caps (32 MiB line / 64 MiB out), group kill, timeout, env allowlist + proxy env. Proof: port the cancel/force-kill/no-orphan cases (check-acp-client "force-kills...", "cancels an active prompt and cleans up its child").
3. ACP client spike on the fixture: initialize (v1, fs/terminal off), session/new, set model, prompt, collect `agent_message_chunk`, close. Proof: "streams text and applies an explicit model", "rejects unsupported model", bounded-close case. Resolves the section 2 API gaps.
4. Policy: permission handler + tool-identity + violation/limit kill. Proof: "allows one declared Enjoy MCP call", "rejects out-of-scope traffic", "does not trust a spoofed display name", text-limit case.
5. Discovery + status: agent table, `--version`/auth probes, adapter discovery, status with models. Proof: unit tests on fake PATH dirs; real run against opencode here (`opencode acp` handshake lists models); port the status cases of check-acp-text-service.
6. Text service + Tauri commands/events: validation, 4-task cap, temp dirs, cancel, profile-scope cancel; preload shim -> `invoke`/`Channel`. Proof: check-acp-text-service cases, then renderer unchanged against `window.__ENJOY_APP__.acp` shim.
7. MCP server on rmcp: six tools, bearer scope, caps. Proof: MCP client (rmcp client or the Node SDK in a test) lists the six tools with schemas matching the zod JSON Schema, 401/413/429 cases, read tools return grant-scoped data.
8. End-to-end with a real installed agent (opencode first; then claude-agent-acp/codex-acp if present) calling an `enjoy.*` tool through the MCP server. Proof: port e2e/local-acp.spec.ts flow, cancel and unavailable-model specs.
9. Delete: Node/adapter pinning code, `@agentclientprotocol/{claude,codex}-acp` deps and asar unpack of them, `ENJOY_CODEX_ACP_ENTRY`. Proof: build size drops, no references (grep).

## Main risk

The CLIs you have installed (claude, codex) do not speak ACP themselves. Without the bundle the app depends on a separately installed adapter (npx or release binary) or limits ACP to OpenCode and Gemini. Second: the bundle gave version pinning (KNOWN_VERSIONS) and a locked-down config (CODEX_CONFIG disabling shell, host MCP servers, memories; read-only mode). A host agent runs with the user's own config, so the "answer text only, MCP tools only" guarantee now rests on the permission handler alone. Unit 4 must treat that as a hard deny-by-default.

Not checked: ActiveSession per-update streaming signature, rmcp feature names, gemini/goose ACP flags on this machine.
