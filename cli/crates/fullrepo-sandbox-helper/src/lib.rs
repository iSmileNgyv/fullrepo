//! The program inside a workspace container (`/opt/fullrepo/bin/fullrepo-helper`).
//!
//! It runs as the workspace's own user and gains nothing over the code in the workspace: its job is
//! to be correct where a shell one-liner would not be. File paths are opened one component at a
//! time relative to the directory before it, never following a symbolic link; commands start in a
//! working directory reached the same way; the egress bridge only carries bytes, every network
//! decision is the runner's.

/// Answered by `fullrepo-helper version`; the runner refuses an image with another one.
pub const VERSION: &str = "fullrepo-helper/1";
/// Where the approved sandbox images install it.
pub const PATH: &str = "/opt/fullrepo/bin/fullrepo-helper";
/// The workspace's files.
pub const ROOT: &str = "/workspace";

pub mod frame;

#[cfg(feature = "helper")]
pub mod exec;
#[cfg(feature = "helper")]
pub mod fsops;
#[cfg(feature = "helper")]
pub mod proxy;
