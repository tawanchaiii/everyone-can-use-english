//! Debug-only smoke run (ADR-011's "one check in the running app"): with
//! `ENJOY_SMOKE_ROUTES="/,/videos,/vocabulary"` the main window visits each route
//! and reports uncaught errors, rejected promises and page text through
//! `smoke-report`, which debug builds print as `[smoke] ...`. Release builds ignore it.

use serde_json::Value;
use std::time::Duration;
use tauri::{AppHandle, Manager};

const HOOKS: &str = r#"
(() => {
  const report = (kind, detail) => window.__TAURI_INTERNALS__.invoke("ipc_invoke", { channel: "smoke-report", args: [kind, String(detail).slice(0, 500)] });
  if (window.__enjoySmoke) return;
  window.__enjoySmoke = report;
  window.addEventListener("error", (e) => report("error", `${e.message} @ ${e.filename}:${e.lineno}`));
  window.addEventListener("unhandledrejection", (e) => report("rejection", e.reason && (e.reason.stack || e.reason.message) || e.reason));
  const original = console.error.bind(console);
  console.error = (...args) => { report("console.error", args.map((a) => (a && a.stack) || a).join(" ")); original(...args); };
})();
"#;

pub fn start(app: &AppHandle) {
    let Some(routes) = std::env::var("ENJOY_SMOKE_ROUTES")
        .ok()
        .filter(|_| cfg!(debug_assertions))
    else {
        return;
    };
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(8));
        let Some(window) = app.get_webview_window("main") else {
            return;
        };
        // Optional JS expression whose value is reported after each route, for diagnosis.
        let probe = std::env::var("ENJOY_SMOKE_PROBE").unwrap_or_default();
        let wait = std::env::var("ENJOY_SMOKE_WAIT_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5u64);
        for route in routes.split(',').map(str::trim).filter(|r| !r.is_empty()) {
            let script = format!(
                "{HOOKS}; location.hash = {route:?}; setTimeout(() => window.__enjoySmoke('page', {route:?} + ' fonts=' + [...new Set([...document.fonts].filter((f) => f.status === 'loaded').map((f) => f.family + ' ' + f.weight))].join('|') + ' text=' + document.body.innerText.replace(/\\s+/g, ' ').slice(0, 120)), 5000);"
            );
            if let Err(error) = window.eval(script) {
                eprintln!("[smoke] eval failed: {error}");
            }
            if !probe.is_empty() {
                let probe_script = format!(
                    "setTimeout(async () => {{ try {{ window.__enjoySmoke('probe', JSON.stringify(await (async () => ({probe}))())); }} catch (e) {{ window.__enjoySmoke('probe', 'threw ' + e); }} }}, {});",
                    wait * 1000
                );
                let _ = window.eval(probe_script);
            }
            std::thread::sleep(Duration::from_secs(wait.max(5) + 2));
        }
        eprintln!("[smoke] done");
    });
}

/// `smoke-report`: print what the page sent.
pub fn report(args: &[Value]) {
    let field = |index: usize| args.get(index).and_then(Value::as_str).unwrap_or_default();
    eprintln!("[smoke] {}: {}", field(0), field(1));
}
