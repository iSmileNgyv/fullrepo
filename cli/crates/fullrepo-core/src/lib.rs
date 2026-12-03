//! `fullrepo-core`: the local (non-network) part of FullRepo — repository format, index,
//! status, commit, branch, checkout, merge, reset, log, diff, reflog, fsck and ignore rules.
//!
//! See `README.md` in this crate for the API used by the network crate and
//! `DESIGN.md` at the workspace root for the binding format/semantics contract.

pub mod checkout;
pub mod commit;
pub mod diff;
pub mod error;
pub mod fsck;
pub mod fsutil;
pub mod graph;
pub mod index;
pub mod line_merge;
pub mod lock;
pub mod log;
pub mod merge;
pub mod objects;
pub mod oid;
pub mod oplog;
pub mod ops;
pub mod path_access;
pub mod paths;
pub mod reflog;
pub mod refs;
pub mod repo;
pub mod report;
pub mod revision;
pub mod stash;
pub mod status;
pub mod worktree;

pub use commit::{Commit, FileMap};
pub use error::{Error, Result};
pub use graph::Graph;
pub use index::{Index, IndexEntry};
pub use lock::RepoLock;
pub use objects::ObjectStore;
pub use oid::ObjectId;
pub use paths::validate_repo_path;
pub use refs::Head;
pub use repo::{RemoteConfig, Repository};
