//! Path access shared by server enforcement and the CLI's cached policy.

use crate::{fsutil, Error, Repository, Result};
use serde::{Deserialize, Serialize};

const FILE: &str = "access.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PathAccess {
    Read,
    #[default]
    Write,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PathRule {
    pub path: String,
    pub access: PathAccess,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct EffectiveAccess {
    pub default: PathAccess,
    pub rules: Vec<PathRule>,
}

impl EffectiveAccess {
    pub fn load(repo: &Repository) -> Result<Self> {
        let path = repo.vcs_dir().join(FILE);
        let Some(bytes) = fsutil::read_optional(&path)? else {
            return Ok(Self::default());
        };
        serde_json::from_slice(&bytes)
            .map_err(|error| Error::refused(format!("Cannot read .fullrepo/{FILE}: {error}")))
    }

    pub fn save(&self, repo: &Repository) -> Result<()> {
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|error| Error::corrupt(error.to_string()))?;
        fsutil::atomic_write(&repo.vcs_dir().join(FILE), &bytes)
    }

    pub fn clear(repo: &Repository) -> Result<()> {
        let path = repo.vcs_dir().join(FILE);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(Error::io(path, error)),
        }
    }

    pub fn access(&self, path: &str) -> PathAccess {
        let rule = self
            .rules
            .iter()
            .filter(|rule| {
                rule.path == "/"
                    || rule.path == path
                    || (rule.path.ends_with('/') && path.starts_with(&rule.path))
            })
            .max_by_key(|rule| if rule.path == "/" { 0 } else { rule.path.len() });
        rule.map_or(self.default, |rule| rule.access)
    }
}

/// Validate a rule pattern or the path passed to `fr access`.
pub fn validate_pattern(path: &str) -> Result<()> {
    if path == "/" {
        return Ok(());
    }
    crate::validate_repo_path(path.strip_suffix('/').unwrap_or(path))
}
