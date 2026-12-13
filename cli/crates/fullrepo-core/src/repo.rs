//! Repository handle: discovery, init, access to stores.

use crate::commit::{Commit, CommitStore, FileMap};
use crate::error::{Error, IoContext, Result};
use crate::index::Index;
use crate::lock::RepoLock;
use crate::objects::ObjectStore;
use crate::reflog::Reflog;
use crate::refs::{Head, Refs};
use std::path::{Path, PathBuf};

pub const VCS_DIR: &str = ".fullrepo";
pub const DEFAULT_BRANCH: &str = "main";

/// An opened repository.
#[derive(Debug, Clone)]
pub struct Repository {
    root: PathBuf,
    vcs: PathBuf,
    objects: ObjectStore,
    commits: CommitStore,
    refs: Refs,
    reflog: Reflog,
}

/// Parsed `.fullrepo/config` (INI-ish format).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub default_branch: Option<String>,
    /// All `section.key` → value pairs.
    pub values: Vec<(String, String)>,
}

/// `.fullrepo/remote.json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConfig {
    pub base_url: String,
    pub repo_key: String,
}

impl Repository {
    /// Walk up from `start` to find a directory containing a `.fullrepo` directory. A `.fullrepo`
    /// directory with no repository content is skipped: `~/.fullrepo` holds only the CLI's own
    /// settings (`credentials.json`, `update.json`) and is not a repository.
    pub fn discover(start: &Path) -> Result<Self> {
        let start = std::fs::canonicalize(start).at(start)?;
        let mut cur: Option<&Path> = Some(&start);
        while let Some(d) = cur {
            let vcs = d.join(VCS_DIR);
            if vcs.is_dir()
                && ["HEAD", "objects", "commits", "refs", "index"]
                    .iter()
                    .any(|entry| vcs.join(entry).exists())
            {
                return Self::open(d);
            }
            cur = d.parent();
        }
        Err(Error::NotARepository)
    }

    /// Open the repository whose work-tree root is `root`.
    pub fn open(root: &Path) -> Result<Self> {
        let root = std::fs::canonicalize(root).at(root)?;
        let vcs = root.join(VCS_DIR);
        if !vcs.is_dir() {
            return Err(Error::NotARepository);
        }
        Ok(Repository {
            objects: ObjectStore::new(vcs.join("objects")),
            commits: CommitStore::new(vcs.join("commits")),
            refs: Refs::new(vcs.clone()),
            reflog: Reflog::new(&vcs),
            root,
            vcs,
        })
    }

    /// Create a new repository in `dir` (created if missing). Fails if `.fullrepo` exists.
    pub fn init(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).at(dir)?;
        let vcs = dir.join(VCS_DIR);
        if std::fs::symlink_metadata(&vcs).is_ok() {
            return Err(Error::refused(format!(
                "a FullRepo repository already exists in {}",
                dir.display()
            )));
        }
        std::fs::create_dir(&vcs).at(&vcs)?;
        for d in ["objects", "commits", "refs/heads"] {
            let p = vcs.join(d);
            std::fs::create_dir_all(&p).at(&p)?;
        }
        crate::fsutil::atomic_write(&vcs.join("refs/heads").join(DEFAULT_BRANCH), b"")?;
        crate::fsutil::atomic_write(
            &vcs.join("config"),
            format!("[repository]\ndefault_branch={DEFAULT_BRANCH}\n").as_bytes(),
        )?;
        crate::fsutil::atomic_write(
            &vcs.join("HEAD"),
            format!("ref: refs/heads/{DEFAULT_BRANCH}").as_bytes(),
        )?;
        Self::open(dir)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn vcs_dir(&self) -> &Path {
        &self.vcs
    }
    pub fn objects(&self) -> &ObjectStore {
        &self.objects
    }
    pub fn commits(&self) -> &CommitStore {
        &self.commits
    }
    pub fn refs(&self) -> &Refs {
        &self.refs
    }
    pub fn reflog(&self) -> &Reflog {
        &self.reflog
    }

    /// Take the exclusive repository lock.
    pub fn lock(&self) -> Result<RepoLock> {
        RepoLock::acquire(&self.vcs)
    }

    pub fn index_path(&self) -> PathBuf {
        self.vcs.join("index.json")
    }

    /// Load the index.
    pub fn load_index(&self) -> Result<Index> {
        Index::load(&self.index_path())
    }

    pub fn merge_state_path(&self) -> PathBuf {
        self.vcs.join("MERGE_STATE")
    }

    /// Read a commit by exact id.
    pub fn read_commit(&self, id: &str) -> Result<Commit> {
        self.commits.read(id)
    }

    /// Store a commit verbatim (used by fetch: keeps the server's id).
    pub fn write_commit(&self, c: &Commit) -> Result<()> {
        self.commits.write(c)
    }

    pub fn has_commit(&self, id: &str) -> bool {
        self.commits.has(id)
    }

    pub fn head(&self) -> Result<Head> {
        self.refs.head()
    }

    /// Current branch name, `None` if detached.
    pub fn current_branch(&self) -> Result<Option<String>> {
        Ok(match self.refs.head()? {
            Head::Branch(b) => Some(b),
            Head::Detached(_) => None,
        })
    }

    /// Commit HEAD points to (`None` on an unborn branch).
    pub fn head_commit_id(&self) -> Result<Option<String>> {
        match self.refs.head()? {
            Head::Detached(id) => Ok(Some(id)),
            Head::Branch(b) => Ok(self.refs.branch_tip(&b)?.flatten()),
        }
    }

    /// Files of the HEAD commit (empty on an unborn branch).
    pub fn head_files(&self) -> Result<FileMap> {
        match self.head_commit_id()? {
            Some(id) => Ok(self.read_commit(&id)?.files),
            None => Ok(FileMap::new()),
        }
    }

    /// Move whatever HEAD points to (branch tip, or HEAD itself when detached) to `new`,
    /// and write the reflog.
    pub fn advance_head(&self, _lock: &RepoLock, new: &str, action: &str, msg: &str) -> Result<()> {
        let old = self.head_commit_id()?;
        match self.refs.head()? {
            Head::Branch(b) => {
                self.refs.set_branch(&b, Some(new))?;
                self.reflog
                    .record(Some(&b), old.as_deref(), new, action, msg)
            }
            Head::Detached(_) => {
                self.refs.set_head_detached(new)?;
                self.reflog.record(None, old.as_deref(), new, action, msg)
            }
        }
    }

    /// Every local branch tip and every remote-tracking tip (deduplicated). Useful as
    /// "haves" for fetch.
    pub fn all_ref_tips(&self) -> Result<Vec<String>> {
        let mut v: Vec<String> = self
            .refs
            .list_branches()?
            .into_values()
            .flatten()
            .chain(self.refs.list_remote_tracking()?.into_values())
            .collect();
        if let Head::Detached(id) = self.refs.head()? {
            v.push(id);
        }
        v.sort();
        v.dedup();
        Ok(v)
    }

    /// Update `refs/remotes/origin/<branch>` (requires the lock).
    pub fn update_remote_tracking(&self, _lock: &RepoLock, branch: &str, id: &str) -> Result<()> {
        if !self.has_commit(id) {
            return Err(Error::corrupt(format!(
                "refusing to point origin/{branch} at missing commit {id}"
            )));
        }
        self.refs.set_remote_tip(branch, id)
    }

    /// Parse `.fullrepo/config`.
    pub fn config(&self) -> Result<Config> {
        let p = self.vcs.join("config");
        let data = crate::fsutil::read_optional(&p)?.unwrap_or_default();
        Ok(parse_config(&String::from_utf8_lossy(&data)))
    }

    /// Read `.fullrepo/remote.json` if present.
    pub fn remote_config(&self) -> Result<Option<RemoteConfig>> {
        let p = self.vcs.join("remote.json");
        match crate::fsutil::read_optional(&p)? {
            None => Ok(None),
            Some(d) => serde_json::from_slice(&d)
                .map(Some)
                .map_err(|e| Error::corrupt(format!("cannot parse .fullrepo/remote.json: {e}"))),
        }
    }

    /// Write `.fullrepo/remote.json` atomically.
    pub fn write_remote_config(&self, cfg: &RemoteConfig) -> Result<()> {
        let data = serde_json::to_vec_pretty(cfg).expect("serialize remote config");
        crate::fsutil::atomic_write(&self.vcs.join("remote.json"), &data)
    }
}

fn parse_config(text: &str) -> Config {
    let mut cfg = Config::default();
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let (k, v) = (k.trim(), v.trim().to_string());
            if section == "repository" && k == "default_branch" {
                cfg.default_branch = Some(v.clone());
            }
            cfg.values.push((format!("{section}.{k}"), v));
        }
    }
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_discover_config() {
        let t = tempfile::tempdir().unwrap();
        let r = Repository::init(t.path()).unwrap();
        assert!(Repository::init(t.path()).is_err());
        let sub = t.path().join("a/b");
        std::fs::create_dir_all(&sub).unwrap();
        let r2 = Repository::discover(&sub).unwrap();
        assert_eq!(r.root(), r2.root());
        assert_eq!(r.config().unwrap().default_branch.as_deref(), Some("main"));
        assert_eq!(r.head().unwrap(), Head::Branch("main".into()));
        assert_eq!(r.head_commit_id().unwrap(), None);
        let other = tempfile::tempdir().unwrap();
        assert!(matches!(
            Repository::discover(other.path()),
            Err(Error::NotARepository)
        ));
    }
}
