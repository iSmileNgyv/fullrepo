//! `.fullrepo/task.json` (Phase I3): the active task of this work tree and its task token.
//!
//! The token secret lives in this file (mode 0600) and nowhere else; it is never written to
//! `remote.json`. While the file exists, remote commands of the repository authenticate with
//! the task token instead of the user's normal credentials.

use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::credentials::{normalize_server_url, Credential, CredentialSource, Secret};
use crate::remote_config::RemoteConfig;

pub const TASK_FILE: &str = "task.json";

#[derive(Debug, thiserror::Error)]
pub enum TaskFileError {
    #[error("invalid .fullrepo/task.json: {0}")]
    Invalid(String),
    #[error("cannot access {path}: {source}")]
    Io {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFile {
    pub task_ref: String,
    pub token_id: i64,
    pub branch: String,
    pub expires_at: String,
    /// Branch checked out before `fr task start` (`None` if HEAD was detached).
    pub previous_branch: Option<String>,
    pub server: String,
    pub repository: String,
    /// Account e-mail the token authenticates as (Basic auth user name).
    pub email: String,
    pub token: String,
}

impl std::fmt::Debug for TaskFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskFile")
            .field("task_ref", &self.task_ref)
            .field("branch", &self.branch)
            .finish_non_exhaustive()
    }
}

impl TaskFile {
    /// `Ok(None)` when no task is active.
    pub fn load(vcs_dir: &Path) -> Result<Option<Self>, TaskFileError> {
        let p = vcs_dir.join(TASK_FILE);
        let bytes = match fs::read(&p) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(TaskFileError::Io { path: p, source }),
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| TaskFileError::Invalid(e.to_string()))
    }

    /// Atomic write with mode 0600.
    pub fn save(&self, vcs_dir: &Path) -> Result<(), TaskFileError> {
        let p = vcs_dir.join(TASK_FILE);
        let io = |source| TaskFileError::Io {
            path: p.clone(),
            source,
        };
        let mut json =
            serde_json::to_vec_pretty(self).map_err(|e| TaskFileError::Invalid(e.to_string()))?;
        json.push(b'\n');
        let mut tmp = tempfile::Builder::new()
            .prefix(".task-")
            .tempfile_in(vcs_dir)
            .map_err(io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600)).map_err(io)?;
        }
        tmp.write_all(&json).map_err(io)?;
        tmp.as_file().sync_all().map_err(io)?;
        tmp.persist(&p).map_err(|e| io(e.error))?;
        Ok(())
    }

    /// Delete the file; `Ok(false)` if it did not exist.
    pub fn remove(vcs_dir: &Path) -> Result<bool, TaskFileError> {
        let p = vcs_dir.join(TASK_FILE);
        match fs::remove_file(&p) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(TaskFileError::Io { path: p, source }),
        }
    }

    /// Does this task belong to the remote `cfg` points at?
    pub fn matches(&self, cfg: &RemoteConfig) -> bool {
        let same_server = match (
            normalize_server_url(&self.server),
            normalize_server_url(&cfg.base_url),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => self.server == cfg.base_url,
        };
        same_server && self.repository == cfg.repo_key
    }

    pub fn credential(&self) -> Credential {
        Credential {
            server: normalize_server_url(&self.server).unwrap_or_else(|_| self.server.clone()),
            email: self.email.clone(),
            user_uid: None,
            token: Secret::new(self.token.clone()),
            source: CredentialSource::Task,
        }
    }
}

/// Task credential to use for the remote of this repository, if a task is active and was
/// started against the same server and repository.
pub fn active_task_credential(
    vcs_dir: &Path,
    cfg: &RemoteConfig,
) -> Result<Option<Credential>, TaskFileError> {
    Ok(TaskFile::load(vcs_dir)?
        .filter(|t| t.matches(cfg))
        .map(|t| t.credential()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> TaskFile {
        TaskFile {
            task_ref: "T-1".into(),
            token_id: 7,
            branch: "ai/T-1".into(),
            expires_at: "2030-01-01T00:00:00.000Z".into(),
            previous_branch: Some("main".into()),
            server: "http://localhost:8081/".into(),
            repository: "demo".into(),
            email: "a@b.c".into(),
            token: "fr_secret".into(),
        }
    }

    #[test]
    fn roundtrip_mode_and_match() {
        let d = tempfile::tempdir().unwrap();
        assert!(TaskFile::load(d.path()).unwrap().is_none());
        sample().save(d.path()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = fs::metadata(d.path().join(TASK_FILE))
                .unwrap()
                .permissions();
            assert_eq!(m.mode() & 0o777, 0o600);
        }
        let t = TaskFile::load(d.path()).unwrap().unwrap();
        assert_eq!(t.task_ref, "T-1");
        assert!(!format!("{t:?}").contains("fr_secret"));
        assert!(t.matches(&RemoteConfig::new("http://localhost:8081", "demo")));
        assert!(!t.matches(&RemoteConfig::new("http://localhost:8081", "other")));
        let c = active_task_credential(
            d.path(),
            &RemoteConfig::new("http://localhost:8081", "demo"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(c.source, CredentialSource::Task);
        assert!(TaskFile::remove(d.path()).unwrap());
        assert!(!TaskFile::remove(d.path()).unwrap());
    }
}
