//! FullRepo network client: sync protocol types, pack codec, HTTP client, credentials and
//! the fetch/push/clone/release flows (DESIGN.md §6).

pub mod client;
pub mod commit;
pub mod core_repo;
pub mod credentials;
pub mod device_login;
pub mod error;
pub mod flows;
pub mod id;
pub mod pack;
pub mod protocol;
pub mod release;
pub mod remote_config;
pub mod task_file;

pub use client::{BasicAuth, ClientConfig, RemoteClient};
pub use commit::{validate_commit, RemoteCommit};
pub use core_repo::{CoreRepo, LockedRepo};
pub use credentials::{Credential, CredentialStore, Secret};
pub use error::{LocalError, RemoteError};
pub use flows::{
    clone_repository, download_history, fetch, fetch_release_snapshot, push, LocalObjects,
};
pub use fullrepo_core::validate_repo_path;
pub use id::{CommitId, IdError, ObjectId};
pub use remote_config::RemoteConfig;
