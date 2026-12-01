//! Error type shared by every module of `fullrepo-core`.

use std::path::{Path, PathBuf};

/// Every fallible operation in the library returns this error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No `.fullrepo` directory found in the start directory or any parent.
    #[error("not a fullrepo repository (or any parent): .fullrepo")]
    NotARepository,

    /// The repository on disk is damaged (unparsable file, missing object, …).
    #[error("corrupted repository: {0}")]
    Corrupt(String),

    /// I/O failure with the path it happened on.
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A path (from user input, the index or a commit) failed validation (§2.5).
    #[error("invalid path '{path}': {reason}")]
    InvalidPath { path: String, reason: &'static str },

    /// `.fullrepo/index.lock` already exists.
    #[error("another fullrepo process is running (.fullrepo/index.lock exists)")]
    Locked,

    /// A revision / branch could not be resolved.
    #[error("{0}")]
    BadRevision(String),

    /// Any other refusal of a user request (dirty tree, nothing to commit, …).
    #[error("{0}")]
    Refused(String),
}

/// Convenience alias.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Build an [`Error::Io`] for `path`.
    pub fn io(path: impl AsRef<Path>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.as_ref().to_path_buf(),
            source,
        }
    }

    /// Exit code mandated by DESIGN §1 for this error.
    pub fn exit_code(&self) -> i32 {
        match self {
            Error::NotARepository | Error::Corrupt(_) => 128,
            _ => 1,
        }
    }

    pub(crate) fn refused(msg: impl Into<String>) -> Self {
        Error::Refused(msg.into())
    }

    pub(crate) fn corrupt(msg: impl Into<String>) -> Self {
        Error::Corrupt(msg.into())
    }
}

/// Extension to attach a path to `std::io::Result`.
pub(crate) trait IoContext<T> {
    fn at(self, path: impl AsRef<Path>) -> Result<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn at(self, path: impl AsRef<Path>) -> Result<T> {
        self.map_err(|e| Error::io(path, e))
    }
}
