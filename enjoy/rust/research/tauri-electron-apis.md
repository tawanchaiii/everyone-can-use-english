# Electron API to Tauri v2.13 mapping for Enjoy

Date: 2026-11-29. Read-only research. Target: macOS Apple Silicon, `tauri` 2.13.0, `wry` 0.58.2, React renderer kept, no Node sidecar.
Labels: **[V]** verified in this repo's code or in a primary source named beside it. **[I]** inferred. **[S]** needs a spike before relying on it.
Crate versions are `max_stable_version` from the crates.io API on 2026-11-29. `@tauri-apps/api` is 2.13.0 on npm.

Corrections to `docs/research/2026-11-29-electron-to-tauri-assessment.md` found while verifying:

- "35 `webContents.send` push sites" is low. There are 66 literal send sites over 10 channels (counted by grep over `src/main`): `on-notification` 22, `db-on-transaction` 15, `view-on-state` 10, `window-on-change` 5, `download-on-state` 5, `app-on-updater` 4, `app-on-cmd-output` 2, `decompress-tasks-update` 1, `decompress-task-done` 1, `acp-update` 1. The preload has 13 `ipcRenderer.on` listeners. The channel count (10) is what matters for the port. **[V]**
- The assessment says `SharedArrayBuffer` needs COOP/COEP. The app does not need it. The one wasm user (`src/asr-classifier/src.ts:29-31`) loads the non-threaded `litert_wasm_internal` with `numThreads: 1`. The Electron switch at `src/main.ts:24` is vestigial. **[V]**
- The assessment says Tauri multiwebview is behind `unstable`. Correct, but only the child-webview pieces. Everything the scrapers need can be done with the stable `WebviewWindowBuilder` (section 3). **[V]**
- Encrypted values are not in `settings.json`. They are in the SQLite `UserSetting` rows (`src/main/speech/azure-config.ts:67`) and in provider config records. Only `library`, `user`, `proxy` live in `settings.json` (checked on this machine). **[V]**

## 1. Custom protocol `enjoy://` with Range/206

**Where used.** Registration `src/main.ts:81-95` (privileges: standard, secure, bypassCSP, supportFetchAPI, stream, corsEnabled, codeCache, allowServiceWorkers). Handler `src/main.ts:115-135`. It maps `enjoy://library/(audios|videos|recordings|speeches|segments|documents)/...` to `<userDataPath>/...`, other `enjoy://library/...` to `<libraryPath>/...`, and `enjoy://library/learning-assets/<connectionId>/...` to `db.learning.protocol` (`src/renderer/components/learning/learning-studio.tsx:779`). File serving with Range is `src/main/library-file-response.ts:62-120`: it handles GET and HEAD, single-range `bytes=a-b`, suffix `bytes=-n`, 416 with `Content-Range: bytes */size`, 206 with `Content-Range`, `Accept-Ranges`, streamed body, abort via `request.signal`.

**Tauri replacement.** `tauri::Builder::register_asynchronous_uri_scheme_protocol(scheme, |ctx, Request<Vec<u8>>, UriSchemeResponder|)`. Stable, core `tauri` 2.13.0, no feature flag. Source: [docs.rs Builder](https://docs.rs/tauri/2.13.0/tauri/struct.Builder.html). **[V]**

**URL form on macOS.** `enjoy://localhost/<path>`. The `convertFileSrc` docs for the `asset` protocol state: on Windows and Android `http://{protocol}.localhost/{path}` (`https://` with `use_https_scheme`), on macOS, Linux and iOS `{protocol}://localhost/{path}` ([Webview docs](https://docs.rs/tauri/2.13.0/tauri/webview/struct.Webview.html)). The same convention applies to every custom scheme **[I]**: wry builds the URL from the `NSURLRequest`, and the handler receives `request.uri()` with host `localhost`. The renderer currently builds `enjoy://library/...` where `library` is the host. Under Tauri, move `library` into the path, or write the handler to accept both. Never match on the host.

**Traps (all [V] from wry 0.58.2 `src/wkwebview/class/url_scheme_handler.rs`).**

1. **No streaming body.** The handler type is `Response<Cow<'static,[u8]>>`. wry calls `didReceiveResponse`, then one `didReceiveData(&whole_body)`, then `didFinish`. A 206 response must therefore read only the requested slice into memory. The Electron code streams a whole file on a plain GET (200, no Range). Under wry a 200 for a 2 GB video would allocate 2 GB. Mitigation: always answer with a capped 206, as Tauri's own `asset` protocol does (`MAX_LEN = 1000 * 1024` in `crates/tauri/src/protocol/asset.rs`, tag `tauri-v2.13.0`). If the first request has no Range header, still return a 206 for `0..MAX_LEN` with `Content-Range` and the full length; WebKit then issues follow-up Range requests. **[S]**
2. **Request headers are copied** (`allHTTPHeaderFields`), so `Range` reaches the handler on macOS. WebKit bug [203302](https://bugs.webkit.org/show_bug.cgi?id=203302) is titled "WKURLSchemeHandler request don't have Range headers". Its comments need a login and I could not read the scope. Third-party summaries say it affects iOS (AVAssetResourceLoader) but not macOS. Treat macOS `<video>` seeking over a custom scheme as **unproven until a spike** plays a 500 MB mp4 and seeks. The wry repo ships `examples/streaming.rs` with a Range/206 handler for macOS, which is the closest primary evidence that it works. **[S]**
3. **Tauri has a ready-made alternative.** The `asset` protocol (`protocol-asset` feature, `tauri` crate) already implements Range, 206, multipart and 416, with a path scope in `app.security.assetProtocol`. It needs the CSP `media-src 'self' asset: http://asset.localhost`. Limits: a static glob scope, and the library path is user-configurable at runtime (`settings.json` `library`). Use it only if the scope can be widened to `$HOME/**` or set at runtime; otherwise keep a custom `enjoy` handler and copy the asset.rs range logic. **[V]**
4. **Cancellation.** wry validates that the task is still live before every `didReceive*` call and returns `CustomProtocolTaskInvalid` when WebKit has stopped the task (seek aborts the previous request). The Electron code listened to `request.signal.abort`. In Tauri you cannot observe the stop early. Keep slice reads short so aborted requests waste little work.
5. **`privileges` do not exist.** There is no `registerSchemesAsPrivileged`. Under WKWebView the custom scheme is secure-context-like only through `tauri://localhost`. Pages served from `enjoy://` are not a secure context **[I]**. `fetch('enjoy://...')` from the `tauri://localhost` origin is cross-origin: the handler must answer with `Access-Control-Allow-Origin` (use `tauri://localhost`) and `Access-Control-Expose-Headers: Content-Range`. `crossOrigin="anonymous"` on media (`src/renderer/components/enjoy/media-card.tsx:93`) needs CORS headers; plain `<video src>` does not. **[I]**
6. **CSP.** `bypassCSP` is gone. Add `enjoy:` to `media-src`, `img-src`, `connect-src` in `app.security.csp`.
7. **Threading.** The sync variant `register_uri_scheme_protocol` blocks the main thread. Use the async one and `std::thread::spawn` or a Tokio task, as in the docs.rs example.

## 2. Network policy (`session.webRequest`)

**Where used.** `src/main/network-policy.ts:42-52` registers `onBeforeRequest` on the default session and on every `session-created`. The decision is `assertAllowedNetworkUrl` (`src/lib/network-policy.ts`) against retired hosts `enjoy.bot`, `api.getenjoyapp.com`, `enjoy-storage.baizhiheizi.com`. `src/main.ts:57` installs it. The classifier window gets an extra allow-only-own-origin rule (`src/main/learning-asr/music-classifier.ts:205-209`). `e2e/no-enjoy-network.spec.ts` asserts the block. Node-side calls go through a separate guard (`installNodeNetworkObserver`, `guardedFetch`); that half moves to Rust and becomes a `reqwest` wrapper.

**What Tauri 2.13 offers and what it cannot do.**

| Tool | What it covers | What it cannot do |
|---|---|---|
| `WebviewBuilder::on_navigation(Fn(&Url)->bool)` / `WebviewWindowBuilder::on_navigation` | Top-level navigations and redirects of the main frame. Return `false` to cancel. [V docs.rs] | Subresource, `fetch`, XHR, WebSocket, `<img>`, `<script>` loads |
| `on_web_resource_request` | **Only the `tauri` URI scheme** ("Currently only implemented for the `tauri` URI protocol", also not run for external or dev-server URLs). [V docs.rs] | It does not see outbound network requests. It is a response-header hook, not a firewall. Do not use it for policy. |
| CSP in `app.security.csp` (`connect-src`, `img-src`, `media-src`, `frame-src`, `script-src`) | Allow-list for subresources and fetch in the app webview. Enforced by WebKit. [V v2.tauri.app/security] | Needs a list of allowed hosts, which the app does not have (remote avatar images, TED, YouTube, Audible, dictionaries, LLM endpoints from user settings). A deny-list of three hosts cannot be expressed as CSP. |
| WebKit content rule list (`WKContentRuleListStore.compileContentRuleList`, JSON `{"trigger":{"url-filter":"..."},"action":{"type":"block"}}`), attached through `Webview::with_webview` to `WKUserContentController.add(ruleList)` | Real deny-list at the network layer of that WKWebView: blocks subresources, fetch, XHR, workers. Format: [WebKit content blockers](https://webkit.org/blog/3476/content-blockers-first-look/). **[V** format; **S** wiring through `with_webview` with `objc2-web-kit`**]** | Only affects the webview it is attached to. Must be attached to every webview, including each scraper window. Rust-side HTTP is not covered. |
| `Webview::with_webview(FnOnce(PlatformWebview))` | Gives `WKWebView` and `WKUserContentController` pointers on macOS ([docs.rs](https://docs.rs/tauri/2.13.0/tauri/webview/struct.Webview.html)). Docs warn `objc2_web_kit` may change in minor releases: pin `tauri = "=2.13.x"`. | |

**Recommended design.** (a) Compile one content rule list blocking the three retired host families (plus subdomains via `url-filter` regex) and attach it to every webview at creation; (b) set `on_navigation` on every webview (main: allow `tauri://localhost` and the dev URL only; scrapers: use the same `assertAllowedNetworkUrl` logic); (c) a strict CSP on the main webview; (d) one Rust `guarded_fetch` for all backend HTTP; (e) keep the counting/diagnostics (`getNetworkPolicyDiagnostics`) in Rust for the diagnostic IPC. **Cannot be enforced:** per-request observation inside WKWebView with counters (content rule lists block but do not report), blocking of requests made by WebKit internals (e.g. media loader for `<video src=https://...>` is covered by rule lists but not by `on_navigation`), and enforcement inside a webview you did not create. `e2e/no-enjoy-network.spec.ts` must be rewritten: `tauri-driver` has no macOS WKWebView driver, so the realistic test is a Rust integration test that builds the app, loads a page that fetches a blocked host, and asserts the rule list fired through `WKContentRuleList` error callbacks or through a loopback listener never receiving a connection. **[I]**

Risk: **high** for the behavioural parity of the e2e, medium for the actual enforcement.

## 3. `WebContentsView` + `executeJavaScript` scraping (`providers/*`, `view-*` IPC)

**Where used.**

- `src/main/window.ts:249-310` `view-load`: a visible child view, bounds from the renderer, events `did-navigate`, `did-fail-load`, `did-finish-load` (then `executeJavaScript('document.documentElement.innerHTML')`), `will-redirect`, `will-navigate` (cancelled unless `navigatable`).
- `window.ts:312-345` `view-resize`, `view-hide`, `view-show`, `view-remove`.
- `window.ts:366-440` `view-scrape`: hidden view, 30 s timeout, HTML pushed on `view-on-state`.
- `src/main/providers/{ted,youtube,audible}-provider.ts` each create a `new WebContentsView()` per scrape, wait for `did-stop-loading`, run `executeJavaScript`, `contents.close()` (youtube-provider.ts:31-60).

**Tauri status.**

- Child webviews inside a window (`Window::add_child`, `WebviewBuilder`) are behind the **`unstable`** Cargo feature: the docs.rs page for `WebviewBuilder` says "Available on crate feature `unstable` only" ([WebviewBuilder](https://docs.rs/tauri/2.13.0/tauri/webview/struct.WebviewBuilder.html)). **[V]**
- `WebviewWindowBuilder` (a top-level window with one webview) is **stable** and has everything the scrapers need: `visible(false)`, `on_navigation`, `on_page_load`, `initialization_script`, `proxy_url`, `incognito`, `devtools`. `Webview::eval_with_callback(js, Fn(String))` returns the JSON-serialized result of the script ([docs.rs](https://docs.rs/tauri/2.13.0/tauri/webview/struct.Webview.html)). **[V]**
- Webview `eval` without callback returns `()`; `eval_with_callback` ignores JS exceptions (documented "Windows limitation": catch in JS and return a string). **[V]**

**Mapping.**

| Electron use | Tauri 2.13 |
|---|---|
| `view-scrape` and the three providers (hidden, no UI) | Stable: `WebviewWindowBuilder::new(app, "scrape-<uuid>", WebviewUrl::External(url)).visible(false).on_navigation(policy).on_page_load(...)`, then `eval_with_callback("document.documentElement.innerHTML", ...)` on `PageLoadEvent::Finished`, then `close()`. Wrap in a `tokio::sync::oneshot` plus `tokio::time::timeout`. |
| `view-load` (visible embedded browser positioned by renderer bounds, in-app TED/Audible/YouTube browsing) | Two options. (A) `unstable` child webview with `add_child`, `set_bounds`, `hide/show`, `reparent`, `auto_resize`. (B) stable: open the page in a separate visible `WebviewWindow`, or drop embedding and show scraped data only. Option A means enabling `unstable` for the whole crate, which opens every `unstable` API to semver breaks. |
| `will-navigate` + `preventDefault` when `!navigatable` | `on_navigation(|url| navigatable || url == initial)` |
| `will-redirect` event | Not exposed separately. `on_navigation` fires per redirect hop **[I]**. |
| `did-fail-load` with error description | No equivalent. `on_page_load` only reports Started/Finished. WKWebView failure is `webView:didFailProvisionalNavigation:` in wry and is not forwarded to Tauri **[I]**. Mitigation: timeout plus `eval` probe (`document.readyState`). The providers match error strings such as `ERR_INTERNET_DISCONNECTED` and `ERR_PROXY_CONNECTION_FAILED` (youtube-provider.ts:11-20). Those are Chromium codes. They will never appear. Replace with a pre-flight Rust `reqwest` HEAD or a timeout classification. |
| Session isolation (`session.fromPartition`) | `incognito(true)` gives a non-persistent `WKWebsiteDataStore`; `profile_identifier`/`data_store_identifier([u8;16])` gives separate persistent stores on macOS 14+ only (docs.rs: `data_store_identifier` deprecated in 2.13.0 in favour of `profile_identifier`). **[V]** |

**Traps.**

1. Scraped sites (YouTube, TED, Audible) detect WKWebView less often than headless Chromium, but the user-agent differs from what `src/main/providers/*-parser.ts` were tuned on. Re-run the parser fixtures against WebKit-rendered HTML. **[S]**
2. A hidden `WebviewWindow` on macOS: WKWebView in an `orderOut` window can have timers and rAF throttled. `document.documentElement.innerHTML` after `did-finish-load` is fine; scripts that wait on `requestAnimationFrame` are not. **[I]**
3. `initialization_script` runs on every top-level navigation; guard on `location.origin`. The Tauri IPC bridge is re-injected after navigating to a remote URL, and remote pages can only call commands whose capability has a matching `remote` context (Webview::navigate docs). Do **not** add a `remote` capability for scraper windows. **[V]**
4. All pages loaded in a webview with the IPC bridge present can attempt `invoke`. Keep scraper windows out of every capability file (`windows: ["main"]` only).
5. WKWebView web content process memory is not freed on `close()` until the process exits; scraping in a loop should reuse one hidden window and `navigate`. **[I]**

Risk: **medium** (scraping) and **high** (embedded visible browser via `unstable`).

## 4. Hidden window running YAMNet through LiteRT WASM

**Where used.** `src/main/learning-asr/music-classifier.ts:80-260`. It spins a loopback HTTP server on 127.0.0.1 with a per-run random namespace path, strict CSP (`script-src 'self' 'wasm-unsafe-eval'`), `Cross-Origin-Resource-Policy: same-origin`; creates a temp partition; denies permissions; installs the allow-only-origin request filter; opens a hidden `BrowserWindow`; calls `executeJavaScript('window.classifyYamnetGap({samples})')` per gap and validates the result. The page is `src/asr-classifier/{index.html,src.ts}`; it fetches `./model/yamnet.tflite`, checks SHA-256, `loadAndCompile(..., {accelerator: 'wasm', cpuOptions: {numThreads: 1}})`.

**Tauri replacement.** Hidden `WebviewWindow` as in section 3, serving the classifier assets from a **second custom protocol** (`enjoy-classifier://localhost/<namespace>/...`) registered with `register_asynchronous_uri_scheme_protocol`, instead of a loopback TCP server. The page then has no network at all. Results come back through `eval_with_callback` (JSON string) or through a Tauri command. Inputs: `samples` is an Int16 PCM array: use `eval` with `JSON.stringify` as now (a 30 s mono 16 kHz window is about 480k numbers, a few MB of JS text; acceptable) or write the PCM to a file the page fetches over the custom scheme. **[I]**

**WKWebView traps.**

1. WebAssembly and `wasm-unsafe-eval`: WebKit honours `'wasm-unsafe-eval'` in CSP. Set it in the response CSP header or `<meta>` of the classifier page. For the main webview, `tauri.conf.json` CSP must include it if wasm ever loads there. **[I]**
2. No SAB needed: single-thread build. Do not set COOP/COEP (section 8). **[V]**
3. `litert_wasm_internal.wasm` must be served with `Content-Type: application/wasm` for `WebAssembly.instantiateStreaming`. The custom handler must set it. **[I]**
4. WebKit refuses `fetch()` of custom-scheme URLs unless CORS headers are present when the page origin differs. Serve the page and the model from the same scheme and host so it is same-origin. **[I]**
5. The accelerator is `wasm`, so no WebGPU is needed. Avoid the JSPI variant (`litert_wasm_jspi_internal`); it needs newer engine support. **[I]**

**Alternative (recommended, subtract before adding).** Drop the webview entirely: run YAMNet in Rust with `ort` (ONNX Runtime; convert the model) or `tract`/`tflite` bindings. It removes a window, a server, a CSP, the wasm trap list and the 60 s deadline logic. Model conversion and parity testing against the current WASM results is the cost. **[I]** Decision belongs to the ASR owner.

Risk: **medium** with the webview route, **low-medium** with a native Rust classifier.

## 5. Secrets: `safeStorage` -> Keychain

**Where used (13 calls).** `src/main/azure-provider-secret.ts:13,30,38`, `src/main/cloudflare-transcribe/config.ts:30,37,87,93`, `src/main/speech/azure-config.ts:79,118,156`. Pattern: `safeStorage.encryptString(secret).toString('base64')` stored in SQLite `UserSetting` JSON (`encryptedKey`, `encryptedToken`) and provider config records. Decrypt: `safeStorage.decryptString(Buffer.from(b64,'base64'))`.

**Can Rust read what Electron wrote? Yes, on macOS, exactly.** Electron's `safeStorage` is Chromium `OSCrypt` on macOS. Primary sources:

- Electron 34.3.3 `shell/browser/electron_browser_main_parts.cc:539-540`: `KeychainPassword::GetServiceName() = app_name + " Safe Storage"; KeychainPassword::GetAccountName() = app_name;`. **[V]**
- `app_name` is `app.name`. This app's `package.json` has `productName: "Enjoy"`, `name: "enjoy"`; packaged Electron uses `productName`, so service `Enjoy Safe Storage`, account `Enjoy`. **[I]** (confirm with `security find-generic-password -s "Enjoy Safe Storage"` on a machine that has stored a key; none exists on this dev machine, checked with `security dump-keychain`.)
- Chromium tag 134.0.6998.0 `components/os_crypt/sync/keychain_password_mac.mm`: the Keychain item is a generic password whose value is a base64 string of 16 random bytes; read with `FindGenericPassword`. **[V]**
- `os_crypt_mac.mm` (same tag): key = **PBKDF2-HMAC-SHA1**, password = the keychain string (as UTF-8 bytes of the base64 text, not decoded), salt = `"saltysalt"` (9 bytes), **1003** iterations, derived length 16 bytes. Cipher = **AES-128-CBC**, IV = 16 bytes of ASCII space (`0x20`), PKCS#7 padding. Output = ASCII `"v10"` followed by the ciphertext. Decrypt requires the `v10` prefix; no prefix means failure, not plaintext. **[V]**
- Electron `electron_api_safe_storage.cc` wraps `OSCrypt::EncryptString/DecryptString` directly. `encryptString` returns the `v10` + ciphertext bytes. The app stores `base64(v10 || ct)`. **[V]**

**Rust reader (about 25 lines).** `security-framework` 3.7.0 `passwords::get_generic_password("Enjoy Safe Storage", "Enjoy")` -> bytes -> `pbkdf2::pbkdf2_hmac::<Sha1>(pw, b"saltysalt", 1003, &mut key[..16])` (`pbkdf2` 0.13.0, `sha1`) -> `cbc::Decryptor::<aes::Aes128>` (`cbc` 0.2.1, `aes` 0.9.4) with IV `[0x20; 16]` and `Pkcs7`. Strip the 3-byte `v10` prefix first.

**Traps.**

1. **Keychain ACL prompt.** The item was created by the Electron binary. Reading from a different code signature (the Tauri app, new bundle identifier, new Developer ID or ad-hoc) triggers "Enjoy wants to use your confidential information stored in 'Enjoy Safe Storage'". The user must click Allow or Always Allow. A silently failed `get` returns `errSecAuthFailed`/`errSecUserCanceled`; show a clear UI. Not testable in CI. **[I]**
2. **Migrate once, then stop depending on it.** On first launch: decrypt every `encryptedKey`/`encryptedToken`, write them with the new store, keep the old fields for one release so the Electron build still works if the user rolls back. **Do not delete Electron's Keychain item.** **[I]**
3. **New store choice.** `keyring` 4.2.0 (macOS backend = Keychain, Security framework) is the simplest: one `Entry::new("<service>", "<account>")` per secret. `tauri-plugin-stronghold` 2.4.0 needs a user-supplied password hash and a snapshot file, and is for JS-side usage; it is not an OS-keychain wrapper. Prefer `keyring`, or call `security-framework` directly, since Rust owns every secret read and nothing needs to cross into JS. **[V]** (stronghold docs: [v2.tauri.app/plugin/stronghold](https://v2.tauri.app/plugin/stronghold/)).
4. **Data protection keychain vs login keychain.** `security-framework`/`keyring` default to the file-based login keychain, the same one Electron used. Do not switch to `kSecUseDataProtectionKeychain` unless signing includes a keychain-access-groups entitlement; otherwise reads fail. **[I]**
5. **Electron is deprecating the sync `safeStorage` API** (docs say removal in Electron 46); irrelevant after the port, relevant if the port slips. **[V]** ([electronjs.org safe-storage](https://electronjs.org/docs/latest/api/safe-storage))
6. Dev builds (`electron .` unpackaged) use app name `Electron`, so the dev machine's items are `Electron Safe Storage`. Test against a packaged Enjoy build.

Risk: **medium** (format is verified; the signature/ACL prompt is the only unknown).

## 6. MediaRecorder in WKWebView

**What the renderer requests.**

- `react-audio-voice-recorder` 2.2.0 (`node_modules/react-audio-voice-recorder/dist/react-audio-voice-recorder.es.js:641`) does `new MediaRecorder(stream, options)` with the hook's third argument. All five call sites pass `useAudioRecorder(recorderConfig, onError)` or `useAudioRecorder()`: `src/renderer/context/media-shadow-provider.tsx:297`, `chat-session-provider.tsx:138`, `pronunciation-assessment-form.tsx:325`, `lookup-widget.tsx`, and one more. `recorderConfig` goes in the first slot, which is `MediaTrackConstraints` (device id, noise suppression, and so on). **No `mimeType` is requested**, so the browser default is used. **[V]**
- Blob type is read after the fact: `recordingBlob.type.split(';')[0]` (`media-shadow-provider.tsx:544`) and sent to the main process.
- The learning practice recorder (`src/renderer/components/learning/practice-panel.tsx:255-266`) does request a type and probes in order: `audio/webm;codecs=opus`, `audio/webm`, `audio/ogg;codecs=opus`, `audio/ogg`, `audio/wav`. If none is supported it errors (`practice-panel.tsx:701-704`). The main side only accepts `audio/webm`, `audio/ogg`, `audio/wav` (`src/main/learning/controller.ts:24,41`, `src/lib/learning-schemas.ts:410`). **`audio/mp4` is rejected.** **[V]**

**What WKWebView supports.**

- Safari 18.4 release notes ([Apple](https://developer.apple.com/documentation/safari-release-notes/safari-18_4-release-notes.md)): "Added WebM support to MediaRecorder" and Ogg Opus/Vorbis playback support (macOS Sequoia 15.4 and later). **[V]** Before 15.4 the only recordable container is `audio/mp4` (AAC). **[I]** (older release notes not re-read).
- Tauri's WKWebView is the system WebKit, so the codec set depends on the user's macOS version, not on the app. Safari 18.4 notes also list a seek-in-WebM fix, so earlier systems may have WebM playback quirks. **[V]**
- Default mime when no `mimeType` is given: Chromium gives `audio/webm;codecs=opus`. WebKit's default is `audio/mp4` on pre-18.4 and **[S]** probably still mp4 on 18.4+ (check `new MediaRecorder(stream).mimeType` in a spike). Ogg Opus recording is disputed in third-party reports; do not rely on it. **[S]**

**Consequences and mitigation.**

1. Generic recorder paths (`recordings` table, pronunciation assessment): the main process receives a blob with whatever type WebKit chose. Check `src/main/db/models/recording.ts` and the ffmpeg conversion (`recording.ts:286` writes a `.wav` into the cache) accept `audio/mp4`; ffmpeg does, but any extension-from-MIME code needs an `audio/mp4 -> m4a` row. **[I]**
2. Learning practice: add `audio/mp4` to `RecordingContainer` and `RECORDING_MIME` lists, or record PCM with `AudioWorklet` and encode `audio/wav`, which the controller accepts and every macOS version can do. A WAV path removes the dependency on the macOS version entirely. **Recommended.**
3. Set `mimeType` explicitly through the third hook argument in every call site, with `MediaRecorder.isTypeSupported` probing, so behaviour is not browser-default dependent.

Risk: **medium** (macOS < 15.4), **low** (15.4+ plus explicit probing).

## 7. Microphone permission

**Where used.** `src/main/window.ts:569-590` handler `system-preferences-media-access`: on darwin it calls `systemPreferences.getMediaAccessStatus('microphone')` and, if not granted, `askForMediaAccess`. The renderer calls it before `getUserMedia`. There is no `setPermissionRequestHandler` on the main window; Electron's default grants.

**Tauri.**

- `getUserMedia` inside WKWebView calls the UI delegate `webView:requestMediaCapturePermissionForOrigin:...`. wry 0.58.2 implements it (`src/wkwebview/class/wry_web_view_ui_delegate.rs:138-174`) and, **when no permission handler is configured, returns `WKPermissionDecision::Grant`** for every origin. Tauri 2.13 forwards a `permission_request_handler` into `with_permission_handler` (`crates/tauri-runtime-wry/src/lib.rs:5200`), with `PermissionKind::{Microphone, Camera, Other}` and `PermissionResponse::{Allow, Deny, Default}`. I could not find the public builder method name on `WebviewWindowBuilder` in the docs.rs index; confirm before relying on it. **[V** wry/runtime; **S** public API**]**
- The OS prompt comes from TCC the first time the process touches the microphone, and needs `NSMicrophoneUsageDescription` in the bundle's `Info.plist`. Tauri merges `src-tauri/Info.plist` into the generated one at bundle time ([macOS bundle docs](https://v2.tauri.app/distribute/macos-application-bundle/)); the docs' own example shows `NSMicrophoneUsageDescription` and `NSCameraUsageDescription`. **[V]**
- With the hardened runtime (needed for notarization) the app also needs the entitlement `com.apple.security.device.audio-input`; set `bundle.macOS.entitlements` to an `Entitlements.plist` (same docs page). Without it the mic silently returns no audio under a notarized build. **[V]** docs for the entitlements mechanism; **[I]** that the key is `audio-input` (Apple documentation, not re-fetched).
- `askForMediaAccess` has no Tauri core equivalent. Options: (a) rely on the first `getUserMedia` to trigger the TCC prompt (no pre-check); (b) call `AVCaptureDevice.authorizationStatus(for: .audio)` / `requestAccess(for: .audio)` through `objc2-av-foundation` 0.3.2 inside a command, returning the result to the renderer exactly as now; (c) the community crate `tauri-plugin-macos-permissions` 2.3.0 (not official; last updated 2025-05). Option (b) preserves the existing `EnjoyApp.system.preferences.mediaAccess` contract. **[I]**

**Traps.**

1. **`tauri dev` is not a bundle.** The dev binary has no `Info.plist`, so macOS either kills the process on mic access or attributes the request to the parent terminal. Test microphone only from a built `.app`. **[I]**
2. TCC grants are tied to bundle identifier plus code signature. Changing either (or ad-hoc signing each build) re-prompts, and the old Electron "Enjoy" grant does not carry over. **[I]**
3. The default `Grant` applies to scraper windows too: a remote page in a scraper window could call `getUserMedia`. Install a deny-all permission handler on every scraper webview. **[V]** default; **[S]** API.

Risk: **medium** (signing and plist plumbing, easy to get wrong silently).

## 8. SharedArrayBuffer / COOP-COEP

- Electron: `app.commandLine.appendSwitch('enable-features', 'SharedArrayBuffer')` at `src/main.ts:24`. Repo-wide grep: only the classifier uses wasm, and it is single-thread. **No code needs SAB.** Drop the switch. **[V]**
- If a threaded wasm ever returns: Tauri 2.x config `app.security.headers` sets response headers on served assets. The official page's example is `"Cross-Origin-Opener-Policy": "same-origin"`, `"Cross-Origin-Embedder-Policy": "require-corp"`, "set to allow for the use of SharedArrayBuffer" ([v2.tauri.app/security/http-headers](https://v2.tauri.app/security/http-headers/)). In `tauri dev` headers come from the Vite dev server (`server.headers`) because `on_web_resource_request` and `app.security.headers` do not apply to external dev URLs (docs.rs note). **[V]**
- **Trap if enabled:** `COEP: require-corp` blocks every cross-origin subresource that lacks CORP or CORS: `enjoy://` media, remote avatar and cover images, `crossOrigin="anonymous"` images from TED/Audible. Every custom-protocol response would need `Cross-Origin-Resource-Policy: cross-origin`. `crossOriginIsolated` support in WKWebView is Safari 15.2+ **[I]**.
- Recommendation: do not enable.

Risk: **low** (not needed).

## 9. Other Electron features

### 9.1 Dialogs

| | |
|---|---|
| Used at | `src/main/window.ts:649-673` `dialog.showOpenDialogSync/showSaveDialogSync/showMessageBoxSync/showErrorBox`; `src/main.ts:167` `showErrorBox` on quit failure |
| Tauri | `tauri-plugin-dialog` 2.8.4 (official). JS `open`/`save`/`message`/`ask`/`confirm` or Rust `app.dialog().file().pick_file(cb)` and `blocking_pick_file()`. Permissions `dialog:allow-open`, `allow-save`, `allow-message`; `allow-ask` is deprecated alias of message ([plugin page](https://v2.tauri.app/plugin/dialog/)). **[V]** Stable. |
| Traps | Electron options (`properties: ['openDirectory','multiSelections']`, `filters`, `defaultPath`) differ from plugin options (`directory`, `multiple`, `filters`, `defaultPath`); write one adapter keeping the renderer's option shape. The plugin's `blocking_*` calls must not run on the main thread. `showMessageBox` returns a button index in Electron; the plugin's `message`/`ask` return bool or button label. Choose 2-button flows only, or use `MessageDialogButtons::OkCancelCustom`. `showErrorBox` has no plugin twin: use `message` with `kind: 'error'`. |

### 9.2 `shell.openExternal` / `shell.openPath`

| | |
|---|---|
| Used at | `window.ts:638-646`, `window.ts:104-117`, `window.ts:562` (issue URL), after `assertAllowedNetworkUrl` |
| Tauri | `tauri-plugin-opener` 2.7.3 (`openUrl`, `openPath`, `revealItemInDir`). Rust: `app.opener().open_url(url, None::<&str>)`. `tauri-plugin-shell` 2.6.0 is for sidecars and commands; its `open` is superseded by opener. **[V]** ([opener page](https://v2.tauri.app/plugin/opener/)) |
| Traps | Keep the call in Rust (`#[tauri::command]`) and run `assert_allowed_network_url` first; do **not** grant the renderer `opener:allow-open-url` with a wide scope, or the policy is bypassable. Scopes are glob patterns on `url` and `path`. |

### 9.3 Application `Menu`

| | |
|---|---|
| Used at | `window.ts:56-124`: app menu (about, toggleFullscreen, hide, unhide, quit), Edit (undo, redo, cut, copy, paste, selectAll), Help (check updates or open download page, report issue); labels are i18n |
| Tauri | Core `tauri::menu` (`Menu`, `Submenu`, `MenuItem`, `PredefinedMenuItem`), no plugin. JS `@tauri-apps/api/menu` or Rust `MenuBuilder`. `Menu::set_as_app_menu` / `app.set_menu`. Predefined items: Undo, Redo, Cut, Copy, Paste, SelectAll, Quit, About, Hide, ShowAll, Fullscreen, Separator ([window-menu guide](https://v2.tauri.app/learn/window-menu/)). **[V]** |
| Traps | `role: 'about'`, `hide`, `unhide`, `togglefullscreen`, `quit` map to `PredefinedMenuItem::{about, hide, show_all, fullscreen, quit}`. The first submenu on macOS becomes the application menu, so keep the name. The menu docs note macOS injects "Writing Tools" items into the Edit menu. Rebuild the menu on language change (labels are i18n), as the Electron code does by calling `buildApplicationMenu` on i18n events. Cut/copy/paste only work in the webview if the predefined items are present. Rust menu events: `on_menu_event`. |

### 9.4 Context menu (`electron-context-menu`)

| | |
|---|---|
| Used at | `src/main.ts:10,27-66`: shows only for editable fields or non-empty selection; entries Cut/Copy/Paste plus custom "Lookup" (single word) and "AI translate" (any selection) that send `on-lookup`/`on-translate` with `{x, y, selectionText}` |
| Tauri | No built-in WebKit context-menu hook. Build it in the renderer: on `contextmenu`, `preventDefault()`, read `window.getSelection().toString()` and `event.clientX/Y`, then `Menu.new({items}).popup()` from `@tauri-apps/api/menu` (native popup menu). Then the Lookup/Translate actions run in the renderer directly; the `on-lookup`/`on-translate` push events disappear (2 of the channels, not counted above). **[I]** |
| Traps | Editable-field detection: use `target.closest('input,textarea,[contenteditable]')`. Without custom menu the WKWebView default menu shows "Inspect Element" only when devtools are on, and shows "Look Up", "Translate", "Search with Google": the default menu cannot be trimmed. Native popup needs the menu capability `core:menu:default`. |

### 9.5 Auto-update (Squirrel `autoUpdater`)

| | |
|---|---|
| Used at | `src/main/window.ts:52-70` `setFeedURL` with `serverType: 'json'` on darwin; `window.ts:495-540` events `checking-for-update`, `update-available`, `update-downloaded`, `error`; `app-quit-and-install` |
| Tauri | `tauri-plugin-updater` 2.14.1 (official) + `tauri-plugin-process` 2.4.0 for `relaunch()`. JS or Rust `app.updater()?.check().await`, then `download_and_install(progress_cb, finish_cb)`. **[V]** ([updater page](https://v2.tauri.app/plugin/updater/)) |
| Feed format | Different. Static JSON requires `version`, `platforms.<os>-<arch>.url` and `.signature` (`darwin-aarch64`); a dynamic server may answer 204 for "no update". Squirrel.Mac JSON (`url`, `name`, `notes`, `pub_date`) cannot be reused. **[V]** |
| Artifacts | `bundle.createUpdaterArtifacts: true` yields `Enjoy.app.tar.gz` and `.sig` on macOS. Needs a minisign keypair (`tauri signer generate`); private key in `TAURI_SIGNING_PRIVATE_KEY` (`.env` files do not work). The public key is embedded in config. This is separate from Apple code signing/notarization. **[V]** |
| Traps | (1) **Cross-framework hop.** Installed Electron apps cannot self-update into the Tauri build: Squirrel.Mac wants a zip of the same app and a matching code-signing designated requirement. The Tauri bundle has a different bundle identifier and updater format. Plan a manual download or one last Electron release whose feed points at a Tauri DMG. **[I]** (2) Updater runs only in the signed, installed `.app`. (3) Progress: Tauri gives `DownloadEvent::{Started, Progress, Finished}` via callback: map to a `Channel`, not the 4 `app-on-updater` events. (4) `DISTRIBUTION_CONFIG.updateFeedUrl` empty mode (`window.ts:495`) becomes "plugin not built or endpoints empty". |

### 9.6 Single instance

| | |
|---|---|
| Used at | **Not used.** `grep requestSingleInstanceLock` over `src` returns nothing. The only related declaration is the `x-scheme-handler/enjoy` mime type in `forge.config.js:73` (deb), with no `setAsDefaultProtocolClient` or `open-url` handler. |
| Tauri | `tauri-plugin-single-instance` 2.5.5 if wanted; it must be the first plugin registered, callback gets `(app, argv, cwd)` ([page](https://v2.tauri.app/plugin/single-instance/)). **[V]** |
| Trap | A second launch of the Electron app today opens a second window and a second SQLite writer. Adding single instance is a behaviour change, and a good one; decide deliberately. `tauri-plugin-deep-link` 2.6.3 would be needed only if `enjoy://` URLs from the OS must open the app. The name collision with the in-app `enjoy` custom protocol is harmless (different mechanisms) but confusing. |

### 9.7 Proxy (`session.setProxy`)

| | |
|---|---|
| Used at | `window.ts:204-226` `system-proxy-refresh`: reads `settings.proxy {enabled, url}`; enabled -> `proxyRules = http=host;https=host`, else `mode: 'system'`; then `closeAllConnections()`. Called at startup and on settings change. |
| Tauri | `WebviewBuilder::proxy_url(Url)` (also on `WebviewWindowBuilder`), "Must be either a `http://` or a `socks5://` URL", **macOS: requires the `macos-proxy` Cargo feature and macOS 14+** (docs.rs). wry sets it as `WKWebsiteDataStore.proxyConfigurations` at webview creation (`wry` `src/wkwebview/mod.rs:391-411`). **[V]** |
| Traps | (1) **Set at creation only.** No runtime setter in 2.13. Changing the proxy needs destroying and recreating the webview (or an app restart prompt). The Electron flow is live. (2) With the proxy off, WKWebView follows the **system** proxy automatically, same as `mode: 'system'`. (3) Authenticated proxies (`user:pass@`) are not handled by `nw_proxy_config` in wry's code path **[I]**. (4) This only affects webview traffic. All Rust HTTP (`reqwest`) needs `Proxy::all(url)` built from the same setting, plus system-proxy detection (`reqwest` reads `HTTP(S)_PROXY` env only; on macOS system proxy needs `system-configuration` crate or `reqwest`'s `macos-system-configuration` feature). Today Node code goes through the same `settings.proxy`; keep one Rust `HttpClient` factory. (5) `macos-proxy` raises the deployment target to 14. |

### 9.8 App paths

| Electron | Value (macOS) | Tauri |
|---|---|---|
| `app.getPath('userData')` | `~/Library/Application Support/Enjoy` (exists on this machine; holds `settings.json`, `local-browser-v1`, backups) | `app.path().app_data_dir()` = `data_dir()/${bundle_identifier}` ([PathResolver](https://docs.rs/tauri/2.13.0/tauri/path/struct.PathResolver.html)). The folder name would be the identifier (for example `com.enjoy.app`), **not** `Enjoy`. Fix: set the `app > appDirectoriesOverride` config, or compute `dirs::data_dir().join("Enjoy")` explicitly. Pick the same path so `settings.json` and the SQLite db found next to it keep working. |
| `app.getPath('documents')` | `~/Documents` (default library parent, `settings.ts:32`) | `app.path().document_dir()` -> `$HOME/Documents` **[V]** |
| `app.getPath('downloads')` | `~/Downloads` (`youtubedr.ts:126`) | `download_dir()` -> `$HOME/Downloads` **[V]** |
| `app.getPath('sessionData')` set to `<userData>/local-browser-v1` (`main.ts:20`) | Chromium store (cookies, localStorage, IndexedDB) | No equivalent path control: WKWebView data lives under `~/Library/WebKit/<bundle id>` and `~/Library/Caches/<bundle id>`; `data_directory` is unsupported on macOS (docs: "not available in WKWebView"; use `data_store_identifier`/`profile_identifier`, macOS 14+). |
| `app.isPackaged` | | `cfg!(debug_assertions)` or `tauri::is_dev()` |

Traps: (1) **Renderer-side storage does not migrate.** Chromium's `localStorage`/IndexedDB/cookies are not readable by WebKit. 4 renderer files reference `localStorage` or IndexedDB (`grep` over `src/renderer`, `src/lib`). Audit them; anything that must survive (language choice, UI prefs, tokens) needs a one-time import: have the Electron build's last release write those keys into `settings.json`, or the Tauri build reads them from the old LevelDB (not practical). **[I]** (2) The media and library tree is under the user-chosen `library` path, with per-user folders keyed by `user.id` (`settings.ts:68-75`); it is path-independent and survives. (3) Changing `bundle.identifier` later changes the WebKit data dir and the TCC grants. Fix it before the first public build. (4) Changing `use_https_scheme` flips the storage origin on Windows/Android; irrelevant on macOS.

### 9.9 `electron-settings` (`settings.json`)

| | |
|---|---|
| Used at | `src/main/settings.ts` plus ~20 `getSync`/`setSync` sites over keys `library`, `user`, `user.id`, `proxy`, `openai` |
| Format (v4.0.4, `node_modules/electron-settings/dist/settings.js:56-62`) | `<userData>/settings.json` (override `SETTINGS_PATH` env: `configure({dir, prettify: true})`); defaults `fileName: 'settings.json'`, `numSpaces: 2`, `prettify: false`, `atomicSave: true` through `write-file-atomic`; dotted key paths (`user.id` reads `obj.user.id`). **[V]** |
| Tauri | Do not use `tauri-plugin-store` 2.5.1 (own file name, own layout, autosave debounce). Read and write the same file with `serde_json::Value` and a dotted-path helper. Write atomically: temp file in the same dir, `fsync`, `rename` (`tempfile::NamedTempFile::persist`). Keep `prettify` semantics irrelevant: JSON parse is whitespace-agnostic. |
| Traps | (1) `userData` must be the same directory as Electron (section 9.8). (2) The code calls `setSync` while reading (`libraryPath()` normalises the stored path on every call, `settings.ts:21-42`); in Rust do it once at load, under a mutex, to avoid concurrent rewrite races from multiple commands. (3) Preserve unknown keys: parse into `serde_json::Map`, never into a closed struct. (4) The profile code creates timestamped backups `settings.json.local-profile.<ts>.bak` (`src/main/local-profile.ts`); this machine has 30+. That logic is in `src/main` and moves with the port. |

## 10. Calling Rust from the renderer

**Seam.** `src/preload.ts` (818 lines) exposes `window.__ENJOY_APP__` with 41 namespaces, all `ipcRenderer.invoke(channel, ...)` wrappers plus 13 `ipcRenderer.on` listeners. The 202 `ipcMain` registrations (187 distinct channels) therefore have one choke point. **[V]**

**Request/response: `invoke`.**

- `import { invoke } from '@tauri-apps/api/core'` (`@tauri-apps/api` 2.13.0). Rust: `#[tauri::command] async fn name(args..., state: State<'_, T>) -> Result<R, E>` with `E: Serialize`. Register all in one `generate_handler![...]`.
- Argument keys are camelCase on the JS side and snake_case in Rust unless `#[tauri::command(rename_all = "snake_case")]` ([calling Rust](https://v2.tauri.app/develop/calling-rust/)). Electron channels are positional (`invoke(channel, a, b, c)`); Tauri takes a single object. The shim in `preload.ts` becomes `invoke("channel_name", {a, b, c})`. Generate the shim and the Rust handlers from one table (build the lever: a codegen from `preload.ts`) so 202 sites do not drift.
- `Result::Err` rejects the JS promise with the serialized error; Electron's `ipcRenderer.invoke` rejects with a wrapped `Error`. The renderer code calls `err.message` in places (`media-shadow-provider.tsx:553`); make Rust errors serialize as `{ message }` or have the shim wrap them in `Error`.
- Binary payloads: `invoke` accepts `Vec<u8>` and `tauri::ipc::Request` with raw body (`InvokeBody::Raw`) and returns `tauri::ipc::Response::new(Vec<u8>)` as an `ArrayBuffer`. Use these for recordings and waveforms; `Vec<u8>` through JSON is a number array and slow. **[V]** (calling-rust page; **[I]** exact types, check in the spike).
- Capabilities: every command needs an entry in `src-tauri/capabilities/*.json` (or app-defined commands default allowed unless a `build.rs` `AppManifest` restricts them). Remote and scraper windows get none.

**Push events (`webContents.send`).** Ten channels, 66 send sites. Mapping:

| Channel | Pattern | Tauri |
|---|---|---|
| `on-notification` (22, with DB models), `db-on-transaction` (15) | small JSON, global | `app.emit("on-notification", payload)` / `emit_to("main", ...)`; JS `listen` from `@tauri-apps/api/event`. Events are JSON strings; docs: "not designed for low latency or high throughput" and listener order can break if an async listener awaits ([calling frontend](https://v2.tauri.app/develop/calling-frontend/)). `db-on-transaction` can burst (bulk import): batch in Rust (coalesce within 16-50 ms) or move to a Channel. |
| `view-on-state`, `download-on-state`, `decompress-task-*`, `app-on-updater`, `acp-update` | progress or stream tied to one call | `tauri::ipc::Channel<T>`: create in JS (`new Channel()`), pass as a command argument, `on_event.send(...)` in Rust. Docs: "Channels are designed to be fast and deliver ordered data ... used internally for download progress, child process output". Per-call lifetime replaces the global channel plus id-filtering currently done in the renderer. |
| `window-on-change`, `app-on-cmd-output` | app-global stream | `WindowEvent::Resized/Focused` via `on_window_event` -> `emit`. `app-on-cmd-output` forwards every `process.stdout/stderr` write (`window.ts:770-790`); in Rust forward `tracing` records through a custom layer into a throttled Channel, never `println!` interception. |

Traps: (1) **`Emitter::emit` is evaluated as JS in the webview** ("Under the hood it directly evaluates JavaScript code" for events); large payloads (`db-on-transaction` carrying whole rows) stall the main thread. (2) Events emitted before the renderer registers `listen` are lost; Electron has the same issue but `ipcRenderer.on` registration happens in the preload (before React). Register listeners in the shim at module load, buffer until first subscriber. (3) `listen` returns an unlisten promise; React `useEffect` cleanup must await it (docs show the pattern). (4) `emit_to("main", ...)` events are not seen by `listen` unless the target matches, and `listen_any`/`{target:{kind:'Any'}}` is needed for catch-all (docs). (5) The `app-on-updater` listener is registered by sending `app-on-updater` on `ipcMain.on` first (`window.ts:507`); that handshake becomes the Channel argument.

## 11. Summary table

| Electron feature | Tauri replacement | Risk | Blocks which features |
|---|---|---|---|
| `enjoy://` protocol with Range/206 (`library-file-response.ts`) | `register_asynchronous_uri_scheme_protocol` (stable), URL `enjoy://localhost/...`; or `asset` protocol (`protocol-asset`); capped 206 slices, body fully in memory (wry) | **high** (macOS `<video>` seek over custom scheme unproven, whole-body response, WKURLSchemeHandler Range bug 203302) | Local audio/video playback, waveform, shadowing, learning-asset previews, every media screen |
| `session.webRequest` retired-host block | Content rule list via `with_webview` + `on_navigation` + CSP + Rust `guarded_fetch` | **high** (no per-request hook, no counters, e2e cannot run on macOS) | `no-enjoy-network` guarantee, network-policy diagnostics, fork privacy claim |
| `WebContentsView` embedded visible browser (`view-load/resize/show/hide`) | `unstable` `Window::add_child` or separate window | **high** (`unstable` feature) | Embedded TED/Audible/YouTube browsing UI, in-app article/browse flows |
| `WebContentsView` hidden scrape (`view-scrape`, 3 providers) | Hidden `WebviewWindow` + `eval_with_callback` + `on_page_load` + timeout | medium (no load-failure event, WebKit render differences) | YouTube channel import, TED talks, Audible books listing |
| Hidden YAMNet window (LiteRT WASM) | Hidden `WebviewWindow` + second custom protocol; or native Rust model | medium | Learning ASR music/speech gap classification, packaged ASR fallback |
| `safeStorage` | Read `Enjoy Safe Storage` via `security-framework` 3.7.0 + `pbkdf2` 0.13.0/`cbc` 0.2.1/`aes` 0.9.4, migrate to `keyring` 4.2.0 | medium (format verified; Keychain ACL prompt) | Azure Speech keys, Azure provider keys, Cloudflare transcription token (existing users) |
| MediaRecorder | WKWebView MediaRecorder; explicit mime probing; WAV via AudioWorklet fallback; accept `audio/mp4` | medium (macOS < 15.4 mp4 only; default mime unverified) | Shadow recordings, pronunciation assessment, chat voice input, learning practice recorder |
| Microphone permission | `NSMicrophoneUsageDescription` in `Info.plist` + `audio-input` entitlement + `objc2-av-foundation` 0.3.2 or implicit prompt | medium (silent failure in dev and unsigned builds) | All recording features |
| SharedArrayBuffer / COOP-COEP | Not needed; `app.security.headers` if ever | low | None |
| `dialog` | `tauri-plugin-dialog` 2.8.4 | low | Import files, export, choose library path |
| `shell.openExternal/openPath` | `tauri-plugin-opener` 2.7.3 (invoked from Rust after policy check) | low | Issue reporting, download page, reveal files |
| `Menu` | core `tauri::menu` | low | App menu, Edit shortcuts, check-for-updates item |
| `electron-context-menu` | Renderer `contextmenu` event + `@tauri-apps/api/menu` popup | medium (WKWebView default items cannot be trimmed) | Word lookup and AI translate from selection |
| `autoUpdater` (Squirrel JSON) | `tauri-plugin-updater` 2.14.1 + `tauri-plugin-process` 2.4.0, new signed feed | medium (no Electron to Tauri auto-hop) | Automatic updates, quit-and-install |
| Single instance | Not used today; `tauri-plugin-single-instance` 2.5.5 optional | low | None |
| `session.setProxy` | `proxy_url` (`macos-proxy` feature, macOS 14+) at webview creation; `reqwest` proxy for Rust | medium (no runtime change, no proxy auth) | Proxy setting UI, users behind proxies |
| `app.getPath` userData/documents/downloads | `app_data_dir` with `appDirectoriesOverride`, `document_dir`, `download_dir` | low-medium (identifier-named dir by default; Chromium storage not portable) | Finding `settings.json`, library default path, renderer-held UI state |
| `electron-settings` `settings.json` | `serde_json::Value` + dotted path + atomic write, same file | low | Library path, profile id, proxy, every DB path |
| `ipcMain.handle` x202 / `webContents.send` x66 | `invoke` + `Channel` + `emit` via a generated shim | medium (volume, error shape, positional to object args, `db-on-transaction` bursts) | The whole renderer (409 call sites) |
| Chromium renderer assumptions (devtools, `window.open`, `crossOrigin` media) | WKWebView | medium | Visual parity, `setWindowOpenHandler` allow (`window.ts:765`) needs `on_new_window` or an `opener` call |

## 12. Open items for spikes (ordered by blocking power)

1. 500 MB mp4 over `enjoy://localhost` on macOS 15 and 26: play, seek 20 times, confirm 206 and `Range` arrive, memory flat. Same file through the `asset` protocol.
2. Decrypt one real Electron `encryptedKey` with the Rust reader from a packaged Enjoy build and record the Keychain prompt behaviour.
3. Content rule list attached through `with_webview`, verified against a scraper window fetching `https://api.getenjoyapp.com/`.
4. `new MediaRecorder(stream).mimeType` and `isTypeSupported` matrix on the oldest supported macOS.
5. Public Tauri API name for the permission-request handler on `WebviewWindowBuilder`; confirm default grant behaviour.
6. Hidden `WebviewWindow` running `eval_with_callback` on a YouTube channel page; compare HTML to the stored parser fixtures.

## Sources (primary)

- [tauri 2.13.0 `Builder`](https://docs.rs/tauri/2.13.0/tauri/struct.Builder.html), [`WebviewBuilder`](https://docs.rs/tauri/2.13.0/tauri/webview/struct.WebviewBuilder.html), [`WebviewWindowBuilder`](https://docs.rs/tauri/2.13.0/tauri/webview/struct.WebviewWindowBuilder.html), [`Webview`](https://docs.rs/tauri/2.13.0/tauri/webview/struct.Webview.html), [`PathResolver`](https://docs.rs/tauri/2.13.0/tauri/path/struct.PathResolver.html)
- Tauri GitHub at tag `tauri-v2.13.0`: `crates/tauri/src/protocol/asset.rs`, `crates/tauri-runtime-wry/src/lib.rs`, `crates/tauri/Cargo.toml` (features `unstable`, `macos-proxy`, `protocol-asset`)
- wry GitHub at tag `wry-v0.58.2`: `src/wkwebview/class/url_scheme_handler.rs`, `src/wkwebview/class/wry_web_view_ui_delegate.rs`, `src/wkwebview/mod.rs`, `examples/streaming.rs`
- Tauri docs: [HTTP headers](https://v2.tauri.app/security/http-headers/), [macOS bundle (Info.plist, entitlements)](https://v2.tauri.app/distribute/macos-application-bundle/), [updater](https://v2.tauri.app/plugin/updater/), [opener](https://v2.tauri.app/plugin/opener/), [dialog](https://v2.tauri.app/plugin/dialog/), [single-instance](https://v2.tauri.app/plugin/single-instance/), [stronghold](https://v2.tauri.app/plugin/stronghold/), [window menu](https://v2.tauri.app/learn/window-menu/), [calling Rust](https://v2.tauri.app/develop/calling-rust/), [calling the frontend](https://v2.tauri.app/develop/calling-frontend/)
- Electron v34.3.3 source: `shell/browser/electron_browser_main_parts.cc`, `shell/browser/api/electron_api_safe_storage.cc`; [Electron safeStorage docs](https://electronjs.org/docs/latest/api/safe-storage)
- Chromium tag 134.0.6998.0: `components/os_crypt/sync/os_crypt_mac.mm`, `components/os_crypt/sync/keychain_password_mac.mm`
- WebKit: [Safari 18.4 release notes](https://developer.apple.com/documentation/safari-release-notes/safari-18_4-release-notes.md), [content blockers](https://webkit.org/blog/3476/content-blockers-first-look/), [bug 203302](https://bugs.webkit.org/show_bug.cgi?id=203302)
- crates.io API (versions as of 2026-11-29)
