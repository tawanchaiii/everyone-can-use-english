//! The retired-host part of `src/lib/network-policy.ts`: the app never contacts
//! the retired Enjoy cloud, whatever a stored URL or the renderer asks for.

use serde_json::{Map, Value, json};
use std::sync::{LazyLock, Mutex};
use tauri::Url;

const RETIRED_ENJOY_ROOT: &str = "enjoy.bot";
const RETIRED_ENJOY_ALIASES: [&str; 2] = ["api.getenjoyapp.com", "enjoy-storage.baizhiheizi.com"];

pub fn normalize_hostname(hostname: &str) -> String {
    hostname
        .trim()
        .to_lowercase()
        .trim_end_matches('.')
        .to_string()
}

pub fn is_retired_enjoy_hostname(hostname: &str) -> bool {
    let normalized = normalize_hostname(hostname);
    normalized == RETIRED_ENJOY_ROOT
        || normalized.ends_with(&format!(".{RETIRED_ENJOY_ROOT}"))
        || RETIRED_ENJOY_ALIASES.contains(&normalized.as_str())
}

/// One counter family of `getNetworkPolicyDiagnostics`: a total and a count per key.
#[derive(Default)]
struct Tally {
    total: u64,
    by_key: Map<String, Value>,
}

impl Tally {
    fn add(&mut self, key: String) {
        self.total += 1;
        let count = self.by_key.get(&key).and_then(Value::as_u64).unwrap_or(0);
        self.by_key.insert(key, json!(count + 1));
    }
}

/// `safeDimension`: the first token of a label, reduced to `[a-zA-Z0-9._:/-]`, at most 80 long.
fn safe_dimension(value: &str, fallback: &str) -> String {
    let token = value
        .trim()
        .split(|c: char| c == '?' || c == '#' || c.is_whitespace())
        .next()
        .unwrap_or_default();
    let mut safe = String::new();
    let mut in_run = false;
    for c in token.chars() {
        if c.is_ascii_alphanumeric() || "._:/-".contains(c) {
            safe.push(c);
            in_run = false;
        } else if !in_run {
            safe.push('_');
            in_run = true;
        }
    }
    safe.truncate(80);
    if safe.is_empty() {
        fallback.to_string()
    } else {
        safe
    }
}

fn host_or_unknown(hostname: &str) -> String {
    let normalized = normalize_hostname(hostname);
    if normalized.is_empty() {
        "unknown-host".to_string()
    } else {
        normalized
    }
}

/// The counters behind `app-network-policy-diagnostics`. The legacy-backend family stays
/// empty: no Rust code talks to the retired backend.
#[derive(Default)]
struct Diagnostics {
    blocked: Tally,
    observed: Tally,
}

impl Diagnostics {
    fn record_blocked(&mut self, transport: &str, operation: &str, hostname: &str) {
        self.blocked.add(format!(
            "{}|{}|{}",
            safe_dimension(transport, "unknown-transport"),
            safe_dimension(operation, "unknown-operation"),
            host_or_unknown(hostname)
        ));
    }

    fn record_observed(&mut self, transport: &str, hostname: &str) {
        if normalize_hostname(hostname).is_empty() {
            return;
        }
        self.observed.add(format!(
            "{}|{}",
            safe_dimension(transport, "unknown-transport"),
            host_or_unknown(hostname)
        ));
    }

    fn snapshot(&self) -> Value {
        json!({
            "blockedAttemptCount": self.blocked.total,
            "legacyBackendOperationCount": 0,
            "observedRequestCount": self.observed.total,
            "blockedAttempts": self.blocked.by_key,
            "legacyBackendOperations": {},
            "observedRequests": self.observed.by_key,
        })
    }
}

static DIAGNOSTICS: LazyLock<Mutex<Diagnostics>> = LazyLock::new(Default::default);

fn with_diagnostics(change: impl FnOnce(&mut Diagnostics)) {
    if let Ok(mut diagnostics) = DIAGNOSTICS.lock() {
        change(&mut diagnostics);
    }
}

/// `noteObservedNetworkRequest`.
pub fn note_observed_request(transport: &str, hostname: &str) {
    with_diagnostics(|diagnostics| diagnostics.record_observed(transport, hostname));
}

/// `getNetworkPolicyDiagnostics`.
pub fn diagnostics() -> Value {
    DIAGNOSTICS
        .lock()
        .map_or(Value::Null, |diagnostics| diagnostics.snapshot())
}

/// `assertAllowedNetworkUrl`: the parsed URL, or the NetworkPolicyError message. A blocked
/// host is counted under `transport|operation|host`.
pub fn assert_allowed_network_url(
    value: &str,
    transport: &str,
    operation: &str,
) -> Result<Url, String> {
    let parsed =
        Url::parse(value).map_err(|_| "The network request URL is invalid.".to_string())?;
    let hostname = normalize_hostname(parsed.host_str().unwrap_or_default());
    if is_retired_enjoy_hostname(&hostname) {
        with_diagnostics(|diagnostics| diagnostics.record_blocked(transport, operation, &hostname));
        return Err(format!(
            "Blocked retired Enjoy host {}.",
            if hostname.is_empty() {
                "unknown-host"
            } else {
                &hostname
            }
        ));
    }
    Ok(parsed)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod tests {
    use super::*;

    fn allowed(url: &str) -> Result<Url, String> {
        assert_allowed_network_url(url, "test", "request")
    }

    #[test]
    fn counts_blocked_and_observed_requests_with_sanitized_keys() {
        let mut diagnostics = Diagnostics::default();
        diagnostics.record_blocked("external-browser", "open", "ENJOY.bot.");
        diagnostics.record_blocked("external-browser", "open", "enjoy.bot");
        diagnostics.record_blocked(" ", "scrape?x=1 y", "");
        diagnostics.record_observed("undici", "Api.Example.com");
        diagnostics.record_observed("undici", " ");
        assert_eq!(
            diagnostics.snapshot(),
            json!({
                "blockedAttemptCount": 3,
                "legacyBackendOperationCount": 0,
                "observedRequestCount": 1,
                "blockedAttempts": {
                    "external-browser|open|enjoy.bot": 2,
                    "unknown-transport|scrape|unknown-host": 1,
                },
                "legacyBackendOperations": {},
                "observedRequests": { "undici|api.example.com": 1 },
            })
        );
        assert_eq!(safe_dimension("a b/c:d", "x"), "a");
        assert_eq!(safe_dimension("é!ñ-ok", "x"), "_-ok");
        assert_eq!(safe_dimension(&"a".repeat(100), "x").len(), 80);
    }

    #[test]
    fn blocks_only_retired_hosts() {
        assert!(allowed("https://www.ted.com/talks").is_ok());
        assert_eq!(
            allowed("https://ENJOY.bot./x").unwrap_err(),
            "Blocked retired Enjoy host enjoy.bot."
        );
        assert_eq!(
            allowed("https://cdn.enjoy.bot").unwrap_err(),
            "Blocked retired Enjoy host cdn.enjoy.bot."
        );
        assert!(allowed("https://api.getenjoyapp.com").is_err());
        assert!(allowed("https://notenjoy.bot").is_ok());
        assert_eq!(
            allowed("not a url").unwrap_err(),
            "The network request URL is invalid."
        );
    }
}
