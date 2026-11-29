# Port map: Enjoy to Tauri and Rust

Goal: a Tauri 2 desktop app whose backend is pure Rust, with the React renderer unchanged and existing user data opening as is. The Electron app stays the reference until cut-over.

Read first: [DECISIONS.md](DECISIONS.md) (ADR-001 to ADR-011), then [HANDOFF.md](HANDOFF.md) when it exists, [GLOSSARY.md](GLOSSARY.md) and [RULES.md](RULES.md).
Intent and preflight: `analysis/enjoy/INTENT.md`, `analysis/enjoy/PREFLIGHT.md` at the repo root.

## Research

| Topic | File | State |
|---|---|---|
| Turso against the existing databases | research/turso.md | done: usable with workarounds (ADR-006, ADR-012) |
| Tauri replacements for Electron APIs | research/tauri-electron-apis.md | done: risks are media seeking over `enjoy://`, network policy, recording format |
| Word alignment without echogarden | research/alignment.md | done: port echogarden DTW with eSpeak-ng FFI |
| ACP agents from Rust | research/acp.md | done: agent-client-protocol 5.6.1 client; only opencode speaks ACP natively here |

## Units

Surface: 42 bridge namespaces, about 200 IPC channels (`src/preload.ts`). States: `open`, `claimed by <session> <date>`, `done`.

### Wave 0: shell

| Unit | Covers | State |
|---|---|---|
| W0.1 tauri-shell | `src-tauri` crate, window loading the Vite renderer, TS bridge that answers `not_ported` | done (2026-11-29): window shows the Thai renderer; clippy -D warnings and tsc pass |

### Wave 1: foundation

| Unit | Covers (bridge namespaces) | State |
|---|---|---|
| W1.1 app-and-settings | app, appSettings, system, path (settings.json compatibility, app paths) | done except print-as-pdf (2026-11-29): settings.json store, local profile, app-settings get-*, set-user, set-library (db closed, settings and both profiles backed up, rollback on failure), proxy get/set/refresh, platform info, quit/relaunch/reload/devtools, reset, reset-settings, disk usage and free, network-policy diagnostics (blocked and observed counters; the legacy-backend counters stay 0), create-issue, message box (1 to 3 buttons, rfd), microphone and camera access (AVCaptureDevice, `Info.plist` usage strings). Not ported: `print-as-pdf`, because Tauri has no printToPDF and WKWebView `createPDF` writes one unpaginated page, so a stable equivalent needs an NSPrintOperation spike. Gaps: `system-proxy-refresh` applies the proxy to reqwest only, since a Tauri webview takes its proxy at creation (needs the window built in Rust with `proxy_url` and the `macos-proxy` feature); `app-check-for-updates` and `app-quit-and-install` answer `false` as Electron does without a feed, until W7.1 wires `tauri-plugin-updater` |
| W1.2 window-shell-dialog | window, shell, dialog | done (2026-11-29): window controls and window-on-change events, shell open-external (retired-host check) and open-path via tauri-plugin-opener, open/save dialogs and error box via rfd 0.18 (tauri-plugin-dialog 2.8.4 conflicts with tauri 2.13 on gtk), overlay title bar with traffic lights at 10,8. dialog-show-message-box is in W1.1 (no renderer caller). Left: drag regions (`.draggable-region` CSS has no WKWebView effect) |
| W1.3 library-protocol | `enjoy://` with Range, learning asset protocol | done (2026-11-29): Range/206/416/HEAD port, 4 MB slice cap for open-ended ranges, CORS headers. Spike on macOS: image, fetch (200, full body) and `<video>` seek to 216.7 s of 270.9 s all work. Learning assets are served by the learning runtime (W6.1) |
| W1.4 ipc-replay | Electron IPC recorder and Rust replay harness (ADR-011) | open |

### Wave 2: data

| Unit | Covers | State |
|---|---|---|
| W2.1 db-core | turso connection, migrations table compatibility, db namespace | partial (2026-11-29): Db open with pre-Turso backup, schema for new files, SequelizeMeta check, row/JSON mapping, db-connect/disconnect/backup/restore, lsof guard (ADR-012); runs on a copy of the real library. db-connect opens the learning runtime on the connection (W6.1) |
| W2.2 settings-cache | userSettings, cacheObjects | partial: userSettings get/set/delete/clear; cacheObjects get/set/delete/clear/write-file (replay 16/16; clear skips the in-place `VACUUM` Turso lacks). Left: cloudflare_transcribe and azure_openai secrets (safeStorage), provider-selection planning for new databases |
| W2.3 media-records | audios, videos, transcriptions, segments, waveforms | partial: audios and videos (find-all with the transcription include and the video cover backfill, find-one, create from a local file with md5, uuid v5 id, ffmpeg compress and probe, same-model hand-over for the other kind, update, destroy with hooks, crop, clean-up, notify; `commands/media_records.rs` holds the shared model); replay 39/39 and 44/44. Downloads (`http` URLs) answer `not_ported:<channel>:download`. Transcriptions (find-or-create, update, stale-`processing` expiry, notify) and segments (create via ffmpeg crop, find, find-all with `target`): replay 9/11 and 15/16; the misses return a raw Sequelize instance in Electron, nothing in the renderer reads it. Left: waveforms; segments-create finds ffmpeg through `ENJOY_FFMPEG`, an `ffmpeg-static` above the crate, then PATH (W3.1 replaces it) |
| W2.4 practice-records | recordings, pronunciationAssessments, speeches, notes | done for recorded cases (2026-11-29): notes 27/27; recordings 50, pronunciationAssessments 32, speeches 13 cases replay (95 new, all pass). Ported: every recordings channel (create decodes `{"$base64"}`, trims silence like echogarden, hashes the WAV, compresses with ffmpeg, bumps the audio or video counters; soft delete; stats, group-by-date, group-by-target, group-by-segment, stats-for-delete-bulk, export), assessments find/create/update/destroy and the early checks of `assess`, speeches find-one/create/delete. Kept as Electron has them (ADR-007): every recording `toJSON` throws `The "path" argument must be of type string. Received null` once the file is gone, so re-creating a recording identical to a deleted one fails; stats and the group-by calls count soft-deleted rows. `not_ported`: `assess` after its checks (scoring needs echogarden alignment W5.2, Azure dropped), `speeches-generate` after its provider-selection check (W4.3), `azure-speech-config-get/set` (ADR-004). Non-WAV blobs are decoded through ffmpeg, but no case covers them. `recordings-update` has no Electron handler and stays `not_ported`. Not recorded: `recordings-group-by-target` without `from`/`to` (7-day default, wall-clock). The replay now masks bare `YYYY-MM-DD` dates. |
| W2.5 conversations | conversations, messages, chats, chatAgents, chatMembers, chatMessages | partial: conversations (26/26 replayed, incl. migrate-to-chat with raw SQL for the Chat rows) and messages (20/20). Left: chats, chatAgents, chatMembers, chatMessages namespaces; messages speeches (reads answer `speeches: []`, `messages-create-speech` is not_ported, destroying a message keeps its speeches), wait for W2.4 |
| W2.6 documents-study | documents, localStudy | done except the items left (2026-11-29): documents ported (find-all, find-one, create, update, destroy, clean-up; replay 17/17). localStudy ported (10 channels: stories, meanings, reviews; replay 132/132, profile scoping and retired-host sanitizing included; Rust reads the profile from the connection, as `localStudyHandler.connect` did). Left: http download in documents-create (not_ported), magic-byte file detection beyond zip/epub; `new Date()` spellings beyond RFC 3339, date-only and local date-time for review dueAt/dueBefore |
| W2.5b chats | chats, chatAgents, chatMembers, chatMessages | done for recorded cases (2026-11-29): 89 of 89 replay cases pass (chats 29, chatAgents 18, chatMembers 22, chatMessages 20). Left: messages with a recording or speech answer `not_ported` (needs W2.4), and `recordingUrl` stops at the missing-file error |

### Wave 3: media tools

| Unit | Covers | State |
|---|---|---|
| W3.1 ffmpeg | ffmpeg namespace, metadata, compress, covers, crop (ffmpeg as a bundled binary) | done: `media::ffmpeg`, `commands/ffmpeg.rs`; argv and metadata equal fluent-ffmpeg (`rust/app-cases/ffmpeg`); sidecar bundling left for W7.1 (ADR-014) |
| W3.2 waveform | audiowaveform | done: `media::waveform`, `commands/waveforms.rs` (`waveforms-find/save`); `audiowaveform-*` has no Electron handler, stays `not_ported` |
| W3.3 downloads | download, decompress, youtube/yt-dlp | done: `decompress` (`commands/decompress.rs`), the `download-*` channels (`commands/downloads.rs`: reqwest stream, pause/resume with `Range`, `download-on-state` events, redirects checked against the retired hosts) and yt-dlp / youtubedr (`commands/youtube.rs`, binaries per ADR-014 with `ENJOY_YT_DLP`, `ENJOY_YOUTUBEDR`, `PATH` for yt-dlp). `audios/videos/documents-create` download http URIs and keep the URL as `source`; tests on a local mock server and fake yt-dlp and youtubedr scripts. Left: aborting the previous YouTube download when a new one starts, the settings proxy for plain downloads (reqwest reads the environment only), an interrupted download is final (Electron could resume it) |

### Wave 4: local AI and lookups

| Unit | Covers | State |
|---|---|---|
| W4.1 translation-engine | translationEngine (Hy-MT3 server) | done: `commands/translation_engine.rs`, same request as the lmstudio client (one user message, temperature 0.7, no auth header), 4 tests on a mock server, live Hy-MT3 call OK. Left: SDK-style retries; English names come from a fixed ISO 639-1 table, not `Intl.DisplayNames` |
| W4.2 learning-asr | learningAsr (local nemotron server, MAI, Cloudflare), cloudflareTranscribe | partial: providers (`src/asr.rs`: local_server, MAI, Cloudflare, OpenAI; Azure answers `asr_auth`) with status/refused/limit mapping, `learning-asr-start` (validation, profile check, trusted cache WAV, one whole-WAV request, progress events) and `-cancel`, `cloudflare-transcribe-config-get`; 16 tests; live nemotron call OK. Not ported: after the provider answers, `align_and_build_timeline` in `commands/learning_asr.rs` answers `not_ported:learning-asr-align` (echogarden word alignment, speech-gap repair, study timeline: W5.1), so start ends there; windowing for WAV over 25 MB; Cloudflare token (`learning-asr-start:cloudflare_token`, `cloudflare-transcribe-config-set`: Electron safeStorage Keychain blob) |
| W4.3 speech | local TTS server engine | partial: `src/tts.rs` (`synthesize_local`, `generate` picks local_server/azure-not-configured), 6 tests, live Kokoro call OK. No IPC channel claimed: `speeches-generate` and `messages-create-speech` also write the `speeches` row and file, which is W2.4; it calls `tts::generate` |
| W4.4 dictionaries | dict, mdict, bilingual (no en-vi data, ADR-004) | done: `commands/{dict,mdict,bilingual}.rs`, reader in `src/mdict` (ADR-015); 160 lookups, 10 resource reads and the handler's link, stylesheet and resource logic equal js-mdict (`rust/app-cases/mdict`, `scripts/mdict-record.mjs`); LEGACY_DICTS generated by `scripts/legacy-dicts-to-rust.mjs` |
| W4.5 providers | providers, view (TED, Audible, YouTube pages) | done: parsers in `src/providers` equal the Electron providers on 21 saved pages (26 cases, `rust/app-cases/providers`; `scripts/providers-record.mjs` runs the real provider classes with a stub `WebContentsView`); `view-*`, `view-scrape` and the provider channels in `commands/views.rs` (ADR-016: child webview, hidden scrape window, `did-fail-load` is a 30 s timeout). Live loads ran only against a local page, not TED, Audible or YouTube |

### Wave 5: alignment and pronunciation

| Unit | Covers | State |
|---|---|---|
| W5.1 alignment | echogarden namespace replacement | open, waits for research/alignment.md |
| W5.2 local-pronunciation | local word-level scoring | open |

### Wave 6: learning and agents

| Unit | Covers | State |
|---|---|---|
| W6.1 learning | learning namespace (studio, lessons, assets) | done (2026-11-30): `commands/learning/`. Runtime, storage, jobs, practice grading and `enjoy://library/learning-assets/...` as before; generation behind `runtime::Generation` is `generation::AcpGeneration`: `generate`, `retryGeneration`, `generateAsset`, `narrateMapNode`, the attempt tracking (cancel token, workspace `<userData>/native-jobs/<connectionId>/<attemptId>/workspace`, stop before release), the asset drain after a commit, the watchdog's retry of failed stops (`pending_stops`) and shutdown of every attempt on disconnect. `jobs.rs` has create/beginAttempt/failUnstartedStage/commit/failAttempt; `application.rs` is `service.ts` (job context, lesson revision, status, `submitCandidate` through the ported validators, invalid drafts stored and counted to 3, asset stages per scene/section/group) and the MCP application of the `enjoy.*` tools. Providers: `codex`, `claude`, `opencode` over ACP (resolved through `TextService::resolver`, so the saved proxy applies) and `azure-openai` over HTTP Chat Completions in JSON mode (`azure.rs`, prompt and 3 retries of `azure-text-generation.ts`, JSON Schemas from `node scripts/learning-json-schemas.mjs`). Narration stages synthesize with `crate::tts` from the saved `tts_config` (local server) and import through ffprobe. Proof: replay 163/163 plus `learningGeneration` 34/34, recorded by `node scripts/ipc-record.mjs learningGeneration` with the real `NativeLearningGeneration` and replayed in Rust against the fixture ACP agent playing the same conversation (`scripts/fixtures/acp/learning-conversation.mjs`, `rust/app-cases/ipc/fixtures/learning-generation.json`): lesson accepted then narration `speech_not_configured`, idempotent request key, busy resource, validator rejection and retry, cancellation, map generation, node narration; `generation_tests.rs` (fixture agent: full flow with a successful narration, rejected answer, cancellation, map, unresolvable agent, capabilities; mock Azure: retry on malformed JSON, 401/429/500, cancel, timeout). Known diffs: `learning-context` lists `opencode` (Electron has no OpenCode learning provider). Differences: a job starts after resolving the agent, without Electron's full ACP handshake per request (the capability refresh does it); agents keep the user's home (ADR-004). Left: image stages answer `native_image_unavailable` (Codex app-server image generation, `codex-native.ts`, has no Rust port, so image import into the asset store has no producer either); Azure's key is read only when stored in plain `key` (Electron's safeStorage `encryptedKey` waits for W2.2); narration over 3,800 characters fails `speech_failed` instead of splitting and merging with ffmpeg (`narration-chunks.ts`); OpenAI TTS is not ported |
| W6.2 acp | acp namespace with installed CLIs (ADR-004) | done (2026-11-29): `src-tauri/src/acp`: process group + caps, ACP client on `agent-client-protocol` 5.6.1 (own process layer, so no `process` feature), deny-by-default policy, discovery for opencode/gemini and claude/codex adapters, `TextService`, six `enjoy.*` MCP tools on rmcp with bearer grants (401/413/429). Channels `acp-status/invoke/cancel` + `acp-update`. Proof: Rust ports of check-acp-client and check-acp-text-service on the Node fixture agent; live `opencode acp` call (status, answer, model switch). 2026-11-30: learning generation runs on it (W6.1), `CapabilityRegistry::revoke_attempt`, `TextService::resolver`; OpenCode is a learning provider in the renderer pickers. Left: OpenCode 2.4.2 cannot finish a learning job: its ACP adapter turns every ACP `mcpServers` entry into a remote MCP config without `codemode`, so our tools are reachable only through Code Mode's `execute` tool (title and name `execute`, empty `rawInput`), and the policy kills the session with `native_foreign_tools` (live run 2026-11-30, `cargo test live_opencode -- --ignored`). Allowing `execute` would also let that VM reach MCP servers the user configured in OpenCode, so it needs a decision: either accept Code Mode for OpenCode, or give OpenCode the server through `OPENCODE_CONFIG_CONTENT` with `codemode: false` and teach the policy its direct tool names. Gemini and Claude/Codex adapters untested live |

### Wave 7: cut-over

| Unit | Covers | State |
|---|---|---|
| W7.1 cutover | delete Electron, forge, `src/main`, preload; packaging for macOS arm64; e2e on Tauri | partial (2026-11-29): release sidecars for ffmpeg, ffprobe, youtubedr (`yarn tauri:build`, tauri.bundle.conf.json). Left: eSpeak-ng shipping (W5.1 ADR), a release build run on a library copy, the updater (no feed today, like Electron), e2e strategy (tauri-driver has no macOS driver), making Tauri the default `start`/`make`, then deleting Electron only after the user agrees (`src/preload.ts` stays: the Tauri bridge is built from it) |

## Out of scope

whisper.cpp, Azure Speech SDK, en-vi/vi-en dictionaries, bundled Codex/Claude binaries (ADR-004). Windows and Linux builds (ADR-008). Other folders of the repository (`1000h-portal`, `book`, `services`).

## Open questions

- ACP agents in the UI: the renderer offers only codex and claude (`src/types/acp-api.ts`), which now need an installed ACP adapter (`codex-acp`, `claude-agent-acp`, or `npx`) since ADR-004 dropped the bundled ones. The user's working agent is opencode, which Rust supports (`acp/agents.rs`). Adding it to the renderer is a feature change across about 8 files: the user decides.
- print-as-pdf: Tauri has no paginated printToPDF; WKWebView createPDF gives one long page.
