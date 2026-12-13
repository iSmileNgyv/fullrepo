//! Execution runner (experimental, S0 of docs/AI-CODING-PLAN.md).
//!
//! `protocol` is the wire format shared with the server. The `agent` feature adds the runner itself:
//! an outbound connection to the server and a container sandbox. A runner knows nothing about AI
//! models, MCP or repositories; it executes signed assignments inside sandboxes.
#[cfg(feature = "agent")]
pub mod agent;
#[cfg(all(feature = "agent", unix))]
pub mod browser;
#[cfg(feature = "agent")]
pub mod egress;
#[cfg(feature = "agent")]
pub mod identity;
#[cfg(all(feature = "agent", unix))]
pub mod native;
pub mod protocol;
#[cfg(feature = "agent")]
pub mod sandbox;
