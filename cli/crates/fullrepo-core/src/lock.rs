//! `.fullrepo/index.lock` — exclusive repository lock (DESIGN §2.6).

use crate::error::{Error, Result};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Held while a mutating command runs; removed on drop (also on error paths / panics that
/// unwind). Functions that mutate the repository take `&RepoLock` as proof.
#[derive(Debug)]
pub struct RepoLock {
    path: PathBuf,
}

impl RepoLock {
    /// Acquire the lock (fail fast if it exists).
    pub fn acquire(vcs_dir: &Path) -> Result<Self> {
        let path = vcs_dir.join("index.lock");
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                Ok(RepoLock { path })
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(Error::Locked),
            Err(e) => Err(Error::io(&path, e)),
        }
    }

    /// Try to acquire; `Ok(None)` if another process holds it.
    pub fn try_acquire(vcs_dir: &Path) -> Result<Option<Self>> {
        match Self::acquire(vcs_dir) {
            Ok(l) => Ok(Some(l)),
            Err(Error::Locked) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl Drop for RepoLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_and_released_on_drop() {
        let t = tempfile::tempdir().unwrap();
        let l = RepoLock::acquire(t.path()).unwrap();
        assert!(matches!(RepoLock::acquire(t.path()), Err(Error::Locked)));
        assert!(RepoLock::try_acquire(t.path()).unwrap().is_none());
        drop(l);
        assert!(!t.path().join("index.lock").exists());
        assert!(RepoLock::acquire(t.path()).is_ok());
    }
}
