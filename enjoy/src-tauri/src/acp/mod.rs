//! ACP agents (`src/main/agents`, `src/main/learning/mcp-server.ts`): a text service over
//! agent CLIs installed on the machine (ADR-004).

pub mod agents;
pub mod client;
pub mod error;
pub mod mcp;
pub mod policy;
pub mod process;
pub mod text;

pub use error::AcpError;
pub use text::{AgentStatus, TextRequest, TextResult, TextService};

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod client_tests;
#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod mcp_tests;
#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly")]
mod text_tests;
