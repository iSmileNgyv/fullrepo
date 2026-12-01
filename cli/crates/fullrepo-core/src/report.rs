//! Machine-readable views (`--json`) of status, log, show and branch listings.
//!
//! The shapes are part of the CLI contract (DESIGN §3.1): field names are camelCase,
//! paths are always repository-root relative, kinds are `added | modified | deleted`.
//! New fields may be added later; existing ones are never renamed or removed.

use crate::commit::Commit;
use crate::diff::FileStat;
use crate::error::Result;
use crate::graph::Graph;
use crate::merge::MergeState;
use crate::ops;
use crate::refs::Head;
use crate::repo::Repository;
use crate::status::{self, Change, StatusOptions};
use serde::Serialize;
use std::collections::HashSet;

/// `added | modified | deleted`.
pub fn kind(c: Change) -> &'static str {
    match c {
        Change::Added => "added",
        Change::Modified => "modified",
        Change::Deleted => "deleted",
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct PathChange {
    pub path: String,
    pub kind: &'static str,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamInfo {
    /// `origin/<branch>`
    pub name: String,
    pub commit: String,
    /// Commits only in the local branch.
    pub ahead: usize,
    /// Commits only in the upstream.
    pub behind: usize,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MergeInfo {
    /// What is being merged in (branch name or `origin/<branch>`).
    pub theirs: String,
    pub theirs_commit: String,
    pub ours_commit: String,
    pub message: String,
    /// Still-unresolved paths.
    pub conflicts: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct StatusReport {
    /// Absolute path of the work-tree root (so a caller started anywhere inside can find it).
    pub root: String,
    /// `null` when HEAD is detached.
    pub branch: Option<String>,
    /// HEAD commit id, `null` on an unborn branch.
    pub head: Option<String>,
    pub upstream: Option<UpstreamInfo>,
    pub merge: Option<MergeInfo>,
    /// Index vs HEAD (conflicted paths excluded).
    pub staged: Vec<PathChange>,
    /// Work tree vs index (conflicted paths excluded).
    pub unstaged: Vec<PathChange>,
    /// Not tracked and not ignored (conflicted paths excluded).
    pub untracked: Vec<String>,
}

/// Ahead/behind of `head` against the remote-tracking tip of `branch`.
pub fn upstream_info(
    repo: &Repository,
    branch: &str,
    head: Option<&str>,
) -> Result<Option<UpstreamInfo>> {
    let Some(tip) = repo.refs().remote_tip(branch)? else {
        return Ok(None);
    };
    if !repo.has_commit(&tip) {
        return Ok(None);
    }
    let mut g = Graph::new(repo);
    let tips = std::slice::from_ref(&tip);
    let (ahead, behind) = match head {
        Some(h) => {
            let h = [h.to_string()];
            (
                g.reachable_not(&h, tips)?.len(),
                g.reachable_not(tips, &h)?.len(),
            )
        }
        None => (0, g.reachable_not(tips, &[])?.len()),
    };
    Ok(Some(UpstreamInfo {
        name: format!("origin/{branch}"),
        commit: tip,
        ahead,
        behind,
    }))
}

pub fn status_report(repo: &Repository) -> Result<StatusReport> {
    let st = status::status(repo, StatusOptions::default())?;
    let head = repo.head_commit_id()?;
    let branch = repo.current_branch()?;
    let upstream = match &branch {
        Some(b) => upstream_info(repo, b, head.as_deref())?,
        None => None,
    };
    let merge = MergeState::load(repo)?.map(|m| MergeInfo {
        theirs: m.theirs_label,
        theirs_commit: m.theirs,
        ours_commit: m.ours,
        message: m.message,
        conflicts: m.conflicts,
    });
    let conflicted: HashSet<&str> = st.conflicts.iter().map(String::as_str).collect();
    let conv = |v: &[(String, Change)]| -> Vec<PathChange> {
        v.iter()
            .filter(|(p, _)| !conflicted.contains(p.as_str()))
            .map(|(p, c)| PathChange {
                path: p.clone(),
                kind: kind(*c),
            })
            .collect()
    };
    Ok(StatusReport {
        root: repo.root().to_string_lossy().into_owned(),
        branch,
        head,
        upstream,
        merge,
        staged: conv(&st.staged),
        unstaged: conv(&st.unstaged),
        untracked: st
            .untracked
            .iter()
            .filter(|p| !conflicted.contains(p.as_str()))
            .cloned()
            .collect(),
    })
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    pub kind: &'static str,
    pub binary: bool,
    pub insertions: usize,
    pub deletions: usize,
}

impl From<&FileStat> for FileChange {
    fn from(s: &FileStat) -> Self {
        FileChange {
            path: s.path.clone(),
            kind: kind(s.change),
            binary: s.binary.is_some(),
            insertions: s.insertions,
            deletions: s.deletions,
        }
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommitReport {
    pub id: String,
    /// First parent, then merge parent.
    pub parents: Vec<String>,
    pub message: String,
    /// As stored (RFC 3339 UTC).
    pub timestamp: String,
    pub author: Option<String>,
    pub branch: Option<String>,
    /// Present only when requested (`log --stat`, `show`): changes vs the first parent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<FileChange>>,
}

pub fn commit_report(
    repo: &Repository,
    c: &Commit,
    with_files: bool,
    path: Option<&str>,
) -> Result<CommitReport> {
    let files = if with_files {
        let stats = crate::diff::commit_stat(repo, c, path)?;
        Some(stats.iter().map(FileChange::from).collect())
    } else {
        None
    };
    Ok(CommitReport {
        id: c.id.clone(),
        parents: c.parents().map(str::to_string).collect(),
        message: c.message.clone(),
        timestamp: c.timestamp.clone(),
        author: c.author_uid.clone(),
        branch: c.branch.clone(),
        files,
    })
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct BranchEntry {
    /// Local name, or `origin/<name>` for remote-tracking branches.
    pub name: String,
    /// Tip commit id, `null` for an unborn branch.
    pub commit: Option<String>,
    pub current: bool,
    pub remote: bool,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct BranchReport {
    /// Current branch, `null` when detached.
    pub current: Option<String>,
    /// HEAD commit id (also set when detached).
    pub head: Option<String>,
    pub branches: Vec<BranchEntry>,
}

pub fn branch_report(repo: &Repository, local: bool, remote: bool) -> Result<BranchReport> {
    let branches = ops::list_branches(repo, local, remote)?
        .into_iter()
        .map(|b| BranchEntry {
            name: b.name,
            commit: b.tip,
            current: b.current,
            remote: b.remote,
        })
        .collect();
    let current = match repo.head()? {
        Head::Branch(b) => Some(b),
        Head::Detached(_) => None,
    };
    Ok(BranchReport {
        current,
        head: repo.head_commit_id()?,
        branches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops;

    fn repo_with_commit() -> (tempfile::TempDir, Repository) {
        let t = tempfile::tempdir().unwrap();
        let repo = Repository::init(t.path()).unwrap();
        std::fs::write(t.path().join("a.txt"), "a\n").unwrap();
        let lock = repo.lock().unwrap();
        ops::add(&repo, &lock, &[String::new()], false).unwrap();
        ops::commit(&repo, &lock, Some("first"), false).unwrap();
        drop(lock);
        (t, repo)
    }

    #[test]
    fn status_shape() {
        let (t, repo) = repo_with_commit();
        std::fs::write(t.path().join("a.txt"), "changed\n").unwrap();
        std::fs::write(t.path().join("new.txt"), "n").unwrap();
        let r = status_report(&repo).unwrap();
        assert_eq!(r.branch.as_deref(), Some("main"));
        assert_eq!(
            std::fs::canonicalize(&r.root).unwrap(),
            std::fs::canonicalize(t.path()).unwrap()
        );
        assert!(r.head.is_some() && r.upstream.is_none() && r.merge.is_none());
        assert!(r.staged.is_empty());
        assert_eq!(
            r.unstaged,
            vec![PathChange {
                path: "a.txt".into(),
                kind: "modified"
            }]
        );
        assert_eq!(r.untracked, vec!["new.txt".to_string()]);
        let v = serde_json::to_value(&r).unwrap();
        assert!(v["upstream"].is_null());
        assert_eq!(v["unstaged"][0]["kind"], "modified");
    }

    #[test]
    fn upstream_counts() {
        let (_t, repo) = repo_with_commit();
        let head = repo.head_commit_id().unwrap().unwrap();
        repo.refs().set_remote_tip("main", &head).unwrap();
        let u = upstream_info(&repo, "main", Some(&head)).unwrap().unwrap();
        assert_eq!((u.ahead, u.behind), (0, 0));
        assert_eq!(u.name, "origin/main");
        assert!(upstream_info(&repo, "other", Some(&head))
            .unwrap()
            .is_none());
    }

    #[test]
    fn commit_and_branch_reports() {
        let (_t, repo) = repo_with_commit();
        let id = repo.head_commit_id().unwrap().unwrap();
        let c = repo.read_commit(&id).unwrap();
        let r = commit_report(&repo, &c, true, None).unwrap();
        assert!(r.parents.is_empty());
        let f = r.files.as_ref().unwrap();
        assert_eq!((f[0].path.as_str(), f[0].kind), ("a.txt", "added"));
        let v = serde_json::to_value(commit_report(&repo, &c, false, None).unwrap()).unwrap();
        assert!(v.get("files").is_none());
        let b = branch_report(&repo, true, true).unwrap();
        assert_eq!(b.current.as_deref(), Some("main"));
        assert_eq!(b.branches.len(), 1);
        assert!(b.branches[0].current && !b.branches[0].remote);
    }
}
