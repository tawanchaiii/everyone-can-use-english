//! The retired-host part of `src/lib/network-policy.ts`: the app never contacts
//! the retired Enjoy cloud, whatever a stored URL or the renderer asks for.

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

/// `assertAllowedNetworkUrl`: the parsed URL, or the NetworkPolicyError message.
pub fn assert_allowed_network_url(value: &str) -> Result<Url, String> {
    let parsed =
        Url::parse(value).map_err(|_| "The network request URL is invalid.".to_string())?;
    let hostname = normalize_hostname(parsed.host_str().unwrap_or_default());
    if is_retired_enjoy_hostname(&hostname) {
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

    #[test]
    fn blocks_only_retired_hosts() {
        assert!(assert_allowed_network_url("https://www.ted.com/talks").is_ok());
        assert_eq!(
            assert_allowed_network_url("https://ENJOY.bot./x").unwrap_err(),
            "Blocked retired Enjoy host enjoy.bot."
        );
        assert_eq!(
            assert_allowed_network_url("https://cdn.enjoy.bot").unwrap_err(),
            "Blocked retired Enjoy host cdn.enjoy.bot."
        );
        assert!(assert_allowed_network_url("https://api.getenjoyapp.com").is_err());
        assert!(assert_allowed_network_url("https://notenjoy.bot").is_ok());
        assert_eq!(
            assert_allowed_network_url("not a url").unwrap_err(),
            "The network request URL is invalid."
        );
    }
}
