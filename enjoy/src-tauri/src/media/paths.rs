//! `enjoyUrlToPath`, `pathToEnjoyUrl` (`src/main/utils.ts`) and
//! `assertLocalSubprocessMediaPath` (`src/lib/network-policy.ts`).

use crate::backend::Backend;
use std::fs;
use std::path::PathBuf;

const NON_LOCAL: &str = "The subprocess only accepts a local filesystem media path.";
const PROFILE_FOLDERS: [&str; 5] = ["audios", "videos", "recordings", "speeches", "segments"];
const LIBRARY_URL: &str = "enjoy://library/";

/// The two folders the `enjoy://` URLs map onto.
#[derive(Clone, Debug)]
pub struct MediaPaths {
    /// `settings.userDataPath()`: the profile folder, absent before a profile exists.
    pub user_data: Option<PathBuf>,
    /// `settings.libraryPath()`.
    pub library: PathBuf,
}

impl MediaPaths {
    pub fn from_backend(backend: &Backend) -> Result<Self, String> {
        Ok(Self {
            user_data: backend.user_data_path()?,
            library: backend.library_path()?,
        })
    }

    /// `settings.cachePath()`, created on demand.
    pub fn cache(&self) -> Result<PathBuf, String> {
        let cache = self.library.join("cache");
        fs::create_dir_all(&cache).map_err(|error| error.to_string())?;
        Ok(cache)
    }

    /// `localMediaPath`: map an `enjoy://` URL to a file path and refuse anything that is not local.
    pub fn local_media_path(&self, value: &str) -> Result<String, String> {
        let path = self.enjoy_url_to_path(value)?;
        assert_local_media_path(&path)?;
        Ok(path)
    }

    pub fn enjoy_url_to_path(&self, url: &str) -> Result<String, String> {
        if is_learning_asset_reference(url) {
            return Err("Learning assets require scoped media access".into());
        }
        let relative = url.replacen(LIBRARY_URL, "", 1);
        if PROFILE_FOLDERS
            .iter()
            .any(|folder| url.contains(&format!("{LIBRARY_URL}{folder}")))
        {
            let user_data = self
                .user_data
                .as_ref()
                .ok_or("The user data path is not set")?;
            return Ok(posix_join(&user_data.to_string_lossy(), &relative));
        }
        if url.starts_with(LIBRARY_URL) {
            return Ok(posix_join(&self.library.to_string_lossy(), &relative));
        }
        Ok(url.to_string())
    }

    pub fn path_to_enjoy_url(&self, file_path: &str) -> String {
        let under = |base: &str| {
            file_path
                .strip_prefix(base)
                .map(|rest| format!("{LIBRARY_URL}{}", rest.strip_prefix('/').unwrap_or(rest)))
        };
        self.user_data
            .as_ref()
            .and_then(|dir| under(&dir.to_string_lossy()))
            .or_else(|| under(&self.library.to_string_lossy()))
            .unwrap_or_else(|| file_path.to_string())
    }
}

/// `assertLocalSubprocessMediaPath`. shortcut: a retired-host URL gets the generic
/// non-local message, not the host-specific one; no caller reads the difference.
fn assert_local_media_path(value: &str) -> Result<(), String> {
    let inspected = value.trim();
    if inspected.is_empty() || value.contains('\0') {
        return Err(NON_LOCAL.into());
    }
    let bytes = inspected.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        return Ok(());
    }
    if inspected.starts_with("//")
        || inspected.starts_with("\\\\")
        || inspected.starts_with("/\\")
        || inspected.starts_with("\\/")
    {
        return Err(NON_LOCAL.into());
    }
    let scheme_len = inspected
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
        .unwrap_or(inspected.len());
    let has_scheme = scheme_len > 0
        && bytes[0].is_ascii_alphabetic()
        && inspected[scheme_len..].starts_with(':');
    if has_scheme {
        return Err(NON_LOCAL.into());
    }
    Ok(())
}

/// `path.posix.join(base, relative)`: join with `/` and resolve `.`, `..` and empty segments.
fn posix_join(base: &str, relative: &str) -> String {
    let joined = format!("{base}/{relative}");
    let absolute = joined.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            other => parts.push(other),
        }
    }
    let body = parts.join("/");
    match (absolute, joined.ends_with('/') && !body.is_empty()) {
        (true, true) => format!("/{body}/"),
        (true, false) => format!("/{body}"),
        (false, true) => format!("{body}/"),
        (false, false) if body.is_empty() => ".".into(),
        (false, false) => body,
    }
}

/// `isLearningAssetReference` (`src/main/learning/active-runtime.ts`): a `learning-assets`
/// path segment, also after up to three rounds of percent-decoding.
fn is_learning_asset_reference(value: &str) -> bool {
    let mut decoded = value.to_string();
    for _ in 0..4 {
        let lower = decoded.to_lowercase();
        let bytes = lower.as_bytes();
        let mut from = 0;
        while let Some(found) = lower[from..].find("learning-assets") {
            let start = from + found;
            let end = start + "learning-assets".len();
            let before = start == 0 || matches!(bytes[start - 1], b'/' | b'\\');
            let after = end == bytes.len() || matches!(bytes[end], b'/' | b'\\' | b'?' | b'#');
            if before && after {
                return true;
            }
            from = start + 1;
        }
        match percent_decode(&decoded) {
            Some(next) if next != decoded => decoded = next,
            _ => return false,
        }
    }
    false
}

/// `decodeURIComponent`; `None` where it would throw.
fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = value.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> MediaPaths {
        MediaPaths {
            user_data: Some("/lib/EnjoyLibrary/local".into()),
            library: "/lib/EnjoyLibrary".into(),
        }
    }

    #[test]
    fn maps_enjoy_urls_both_ways() {
        let paths = paths();
        let cases = [
            (
                "enjoy://library/audios/a.wav",
                "/lib/EnjoyLibrary/local/audios/a.wav",
            ),
            (
                "enjoy://library/segments/s.mp3",
                "/lib/EnjoyLibrary/local/segments/s.mp3",
            ),
            (
                "enjoy://library/cache/x.wav",
                "/lib/EnjoyLibrary/cache/x.wav",
            ),
            (
                "enjoy://library/documents/d.pdf",
                "/lib/EnjoyLibrary/documents/d.pdf",
            ),
            ("/tmp/plain.wav", "/tmp/plain.wav"),
        ];
        for (url, path) in cases {
            assert_eq!(paths.enjoy_url_to_path(url).as_deref(), Ok(path), "{url}");
        }
        assert_eq!(
            paths.path_to_enjoy_url("/lib/EnjoyLibrary/local/audios/a.wav"),
            "enjoy://library/audios/a.wav"
        );
        assert_eq!(
            paths.path_to_enjoy_url("/lib/EnjoyLibrary/cache/x.wav"),
            "enjoy://library/cache/x.wav"
        );
        assert_eq!(
            paths.path_to_enjoy_url("/elsewhere/x.wav"),
            "/elsewhere/x.wav"
        );
    }

    #[test]
    fn dot_dot_cannot_leave_through_a_join() {
        assert_eq!(posix_join("/a/b", "../../../c"), "/c");
        assert_eq!(posix_join("/a/b", "x/./y//z"), "/a/b/x/y/z");
    }

    #[test]
    fn refuses_what_is_not_a_local_file() {
        let paths = paths();
        for bad in [
            "https://example.com/a.wav",
            "//host/share/a.wav",
            "file:///etc/passwd",
            "",
            "a\0b",
        ] {
            assert_eq!(
                paths.local_media_path(bad),
                Err(NON_LOCAL.to_string()),
                "{bad:?}"
            );
        }
        assert!(paths.local_media_path("C:\\media\\a.wav").is_ok());
        assert!(paths.local_media_path("relative/a.wav").is_ok());
        for bad in [
            "enjoy://library/learning-assets/x.png",
            "enjoy://library/learning%2dassets/x",
            "/a/%252e/learning-assets",
        ] {
            assert!(
                paths
                    .local_media_path(bad)
                    .is_err_and(|e| e.contains("Learning assets")),
                "{bad}"
            );
        }
    }
}
