//! `.fullrepo/remote.json` (§2.8): `{"baseUrl": "...", "repoKey": "..."}`. Unknown fields
//! are kept when rewriting.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const REMOTE_FILE: &str = "remote.json";

#[derive(Debug, thiserror::Error)]
pub enum RemoteConfigError {
    #[error("Remote config not found: .fullrepo/remote.json")]
    NotFound,
    #[error("Invalid .fullrepo/remote.json: {0}")]
    Invalid(String),
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConfig {
    pub base_url: String,
    pub repo_key: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl RemoteConfig {
    pub fn new(base_url: impl Into<String>, repo_key: impl Into<String>) -> Self {
        RemoteConfig {
            base_url: base_url.into(),
            repo_key: repo_key.into(),
            extra: Default::default(),
        }
    }

    fn validate(&self) -> Result<(), RemoteConfigError> {
        if self.base_url.trim().is_empty() || self.repo_key.trim().is_empty() {
            return Err(RemoteConfigError::Invalid(
                "baseUrl and repoKey are required.".into(),
            ));
        }
        Ok(())
    }

    /// Load `<vcs_dir>/remote.json`.
    pub fn load(vcs_dir: &Path) -> Result<Self, RemoteConfigError> {
        let p = vcs_dir.join(REMOTE_FILE);
        let bytes = match fs::read(&p) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(RemoteConfigError::NotFound)
            }
            Err(source) => return Err(RemoteConfigError::Io { path: p, source }),
        };
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Loose {
            #[serde(default)]
            base_url: Option<String>,
            #[serde(default)]
            repo_key: Option<String>,
            #[serde(flatten)]
            extra: serde_json::Map<String, serde_json::Value>,
        }
        let l: Loose = serde_json::from_slice(&bytes)
            .map_err(|e| RemoteConfigError::Invalid(e.to_string()))?;
        let c = RemoteConfig {
            base_url: l.base_url.unwrap_or_default(),
            repo_key: l.repo_key.unwrap_or_default(),
            extra: l.extra,
        };
        c.validate()?;
        Ok(c)
    }

    /// Write `<vcs_dir>/remote.json` atomically (temp file + rename), pretty-printed.
    pub fn save(&self, vcs_dir: &Path) -> Result<(), RemoteConfigError> {
        self.validate()?;
        let p = vcs_dir.join(REMOTE_FILE);
        let io = |source| RemoteConfigError::Io {
            path: p.clone(),
            source,
        };
        let mut json = serde_json::to_vec_pretty(self)
            .map_err(|e| RemoteConfigError::Invalid(e.to_string()))?;
        json.push(b'\n');
        let mut tmp = tempfile::Builder::new()
            .prefix(".remote-")
            .tempfile_in(vcs_dir)
            .map_err(io)?;
        tmp.write_all(&json).map_err(io)?;
        tmp.as_file().sync_all().map_err(io)?;
        tmp.persist(&p).map_err(|e| io(e.error))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_file_and_keeps_extras() {
        let tmp = tempfile::tempdir().unwrap();
        // Spaced-colon pretty JSON with an unknown field.
        fs::write(
            tmp.path().join(REMOTE_FILE),
            "{\n  \"baseUrl\" : \"http://localhost:8081\",\n  \"repoKey\" : \"demo\",\n  \"future\" : 1\n}",
        )
        .unwrap();
        let c = RemoteConfig::load(tmp.path()).unwrap();
        assert_eq!(c.base_url, "http://localhost:8081");
        assert_eq!(c.repo_key, "demo");
        c.save(tmp.path()).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(tmp.path().join(REMOTE_FILE)).unwrap()).unwrap();
        assert_eq!(v["baseUrl"], "http://localhost:8081");
        assert_eq!(v["repoKey"], "demo");
        assert_eq!(v["future"], 1);
    }

    #[test]
    fn missing_and_invalid() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(matches!(
            RemoteConfig::load(tmp.path()),
            Err(RemoteConfigError::NotFound)
        ));
        fs::write(tmp.path().join(REMOTE_FILE), r#"{"baseUrl":" "}"#).unwrap();
        assert!(matches!(
            RemoteConfig::load(tmp.path()),
            Err(RemoteConfigError::Invalid(_))
        ));
        assert!(RemoteConfig::new("", "x").save(tmp.path()).is_err());
    }
}
