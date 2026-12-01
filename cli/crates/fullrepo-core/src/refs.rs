//! HEAD, branches and remote-tracking refs. All writes are atomic (temp + rename).

use crate::error::{Error, IoContext, Result};
use crate::fsutil::{atomic_write, prune_empty_dirs, read_optional};
use crate::paths::validate_branch_name;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What HEAD points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    /// `ref: refs/heads/<name>`
    Branch(String),
    /// Detached at a commit id.
    Detached(String),
}

/// Ref storage rooted at `.fullrepo`.
#[derive(Debug, Clone)]
pub struct Refs {
    vcs: PathBuf,
}

/// Name of the only supported remote.
pub const REMOTE: &str = "origin";

impl Refs {
    pub fn new(vcs: PathBuf) -> Self {
        Refs { vcs }
    }

    fn head_path(&self) -> PathBuf {
        self.vcs.join("HEAD")
    }

    fn heads_dir(&self) -> PathBuf {
        self.vcs.join("refs").join("heads")
    }

    fn remotes_dir(&self) -> PathBuf {
        self.vcs.join("refs").join("remotes").join(REMOTE)
    }

    fn branch_path(&self, name: &str) -> PathBuf {
        let mut p = self.heads_dir();
        for c in name.split('/') {
            p.push(c);
        }
        p
    }

    fn remote_path(&self, name: &str) -> PathBuf {
        let mut p = self.remotes_dir();
        for c in name.split('/') {
            p.push(c);
        }
        p
    }

    /// Read HEAD.
    pub fn head(&self) -> Result<Head> {
        let p = self.head_path();
        let data = std::fs::read(&p).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::corrupt(".fullrepo/HEAD is missing")
            } else {
                Error::io(&p, e)
            }
        })?;
        let s = String::from_utf8(data).map_err(|_| Error::corrupt("HEAD is not UTF-8"))?;
        let s = s.trim();
        if let Some(r) = s.strip_prefix("ref:") {
            let r = r.trim();
            let name = r
                .strip_prefix("refs/heads/")
                .ok_or_else(|| Error::corrupt(format!("HEAD points to unsupported ref '{r}'")))?;
            validate_branch_name(name)
                .map_err(|_| Error::corrupt(format!("HEAD points to invalid branch '{name}'")))?;
            Ok(Head::Branch(name.to_string()))
        } else if s.is_empty() {
            Err(Error::corrupt("HEAD is empty"))
        } else if crate::commit::valid_commit_id_syntax(s) {
            Ok(Head::Detached(s.to_string()))
        } else {
            Err(Error::corrupt(format!("HEAD contains garbage '{s}'")))
        }
    }

    /// Point HEAD at a branch.
    pub fn set_head_branch(&self, name: &str) -> Result<()> {
        validate_branch_name(name)?;
        atomic_write(
            &self.head_path(),
            format!("ref: refs/heads/{name}").as_bytes(),
        )
    }

    /// Detach HEAD at a commit.
    pub fn set_head_detached(&self, id: &str) -> Result<()> {
        atomic_write(&self.head_path(), id.as_bytes())
    }

    /// `None` = branch does not exist; `Some(None)` = exists but unborn (empty file).
    pub fn branch_tip(&self, name: &str) -> Result<Option<Option<String>>> {
        if validate_branch_name(name).is_err() {
            return Ok(None);
        }
        read_ref_file(&self.branch_path(name))
    }

    /// Remote-tracking tip `refs/remotes/origin/<name>`.
    pub fn remote_tip(&self, name: &str) -> Result<Option<String>> {
        if validate_branch_name(name).is_err() {
            return Ok(None);
        }
        Ok(read_ref_file(&self.remote_path(name))?.flatten())
    }

    pub fn branch_exists(&self, name: &str) -> bool {
        validate_branch_name(name).is_ok() && self.branch_path(name).is_file()
    }

    /// Write a branch tip (`None` = unborn/empty).
    pub fn set_branch(&self, name: &str, id: Option<&str>) -> Result<()> {
        validate_branch_name(name)?;
        let p = self.branch_path(name);
        check_dir_file_conflict(&self.heads_dir(), &p, name)?;
        atomic_write(&p, id.unwrap_or("").as_bytes())
    }

    /// Update `refs/remotes/origin/<name>`.
    pub fn set_remote_tip(&self, name: &str, id: &str) -> Result<()> {
        validate_branch_name(name)?;
        let p = self.remote_path(name);
        check_dir_file_conflict(&self.remotes_dir(), &p, name)?;
        atomic_write(&p, id.as_bytes())
    }

    /// Remove a remote-tracking ref (if present).
    pub fn delete_remote_tip(&self, name: &str) -> Result<()> {
        validate_branch_name(name)?;
        let p = self.remote_path(name);
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(&p, e)),
        }
        if let Some(parent) = p.parent() {
            prune_empty_dirs(parent, &self.remotes_dir());
        }
        Ok(())
    }

    pub fn delete_branch(&self, name: &str) -> Result<()> {
        validate_branch_name(name)?;
        let p = self.branch_path(name);
        std::fs::remove_file(&p).at(&p)?;
        if let Some(parent) = p.parent() {
            prune_empty_dirs(parent, &self.heads_dir());
        }
        Ok(())
    }

    /// All local branches → tip (`None` = unborn).
    pub fn list_branches(&self) -> Result<BTreeMap<String, Option<String>>> {
        list_dir_refs(&self.heads_dir())
    }

    /// All remote-tracking branches of `origin` → tip.
    pub fn list_remote_tracking(&self) -> Result<BTreeMap<String, String>> {
        Ok(list_dir_refs(&self.remotes_dir())?
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect())
    }
}

/// A branch `a/b` cannot coexist with a branch `a` (file vs directory).
fn check_dir_file_conflict(base: &Path, p: &Path, name: &str) -> Result<()> {
    if p.is_dir() {
        return Err(Error::refused(format!(
            "cannot create ref '{name}': a ref directory with that name exists"
        )));
    }
    let mut cur = p.parent();
    while let Some(c) = cur {
        if c == base || !c.starts_with(base) {
            break;
        }
        if c.is_file() {
            return Err(Error::refused(format!(
                "cannot create ref '{name}': '{}' already exists",
                c.strip_prefix(base).unwrap_or(c).display()
            )));
        }
        cur = c.parent();
    }
    Ok(())
}

fn read_ref_file(p: &Path) -> Result<Option<Option<String>>> {
    if p.is_dir() {
        return Ok(None);
    }
    match read_optional(p)? {
        None => Ok(None),
        Some(d) => {
            let s = String::from_utf8(d)
                .map_err(|_| Error::corrupt(format!("{} is not UTF-8", p.display())))?;
            let s = s.trim();
            if s.is_empty() {
                Ok(Some(None))
            } else if crate::commit::valid_commit_id_syntax(s) {
                Ok(Some(Some(s.to_string())))
            } else {
                Err(Error::corrupt(format!(
                    "{} contains an invalid commit id",
                    p.display()
                )))
            }
        }
    }
}

fn list_dir_refs(base: &Path) -> Result<BTreeMap<String, Option<String>>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(base.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io(&dir, e)),
        };
        for e in rd {
            let e = e.at(&dir)?;
            let Some(name) = e.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if name.starts_with('.') {
                continue; // temp files
            }
            let full = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let ft = e.file_type().at(e.path())?;
            if ft.is_dir() {
                stack.push((e.path(), full));
            } else if ft.is_file() && validate_branch_name(&full).is_ok() {
                if let Some(tip) = read_ref_file(&e.path())? {
                    out.insert(full, tip);
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches_and_head() {
        let t = tempfile::tempdir().unwrap();
        let r = Refs::new(t.path().to_path_buf());
        r.set_branch("main", None).unwrap();
        r.set_head_branch("main").unwrap();
        assert_eq!(r.head().unwrap(), Head::Branch("main".into()));
        assert_eq!(r.branch_tip("main").unwrap(), Some(None));
        r.set_branch("feature/x", Some("abcd")).unwrap();
        assert!(r.set_branch("feature", Some("abcd")).is_err());
        assert!(r.set_branch("feature/x/y", Some("abcd")).is_err());
        let all = r.list_branches().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all["feature/x"].as_deref(), Some("abcd"));
        r.delete_branch("feature/x").unwrap();
        assert!(!t.path().join("refs/heads/feature").exists());
        r.set_head_detached("abcd").unwrap();
        assert_eq!(r.head().unwrap(), Head::Detached("abcd".into()));
        r.set_remote_tip("main", "ffff").unwrap();
        assert_eq!(r.remote_tip("main").unwrap().as_deref(), Some("ffff"));
    }
}
