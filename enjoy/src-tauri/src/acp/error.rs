//! The error the renderer sees is only a stable code (`acp_*`, `native_*`, `profile_*`),
//! never a message that could carry a path or a token.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpError {
    pub code: String,
}

impl AcpError {
    pub fn new(code: impl Into<String>) -> Self {
        Self { code: code.into() }
    }

    pub fn cancelled() -> Self {
        Self::new("native_cancelled")
    }

    /// `safeError` of `acp-ipc.ts`: a code of the allowed shape passes, anything else is generic.
    pub fn safe_code(&self) -> &str {
        let ok = ["acp_", "native_", "profile_", "learning_"]
            .iter()
            .any(|prefix| {
                self.code.strip_prefix(prefix).is_some_and(|rest| {
                    (1..=60).contains(&rest.len())
                        && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                })
            });
        if ok { &self.code } else { "acp_request_failed" }
    }
}

impl fmt::Display for AcpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for AcpError {}
