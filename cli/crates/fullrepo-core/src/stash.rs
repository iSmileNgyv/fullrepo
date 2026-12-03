//! `stash` (DESIGN §3.2): park the tracked changes (index and work tree) of the current
//! branch in `.fullrepo/stash.json` and restore them later with `pop`.
//!
//! Only tracked files are stashed (like `git stash` without `-u`). File contents live in the
//! normal object store; the stash file records, relative to the commit it was taken on, the
//! staged blob per changed path (`staged`) and the work-tree blob where it differs from the
//! staged one (`worktree`). `None` means "deleted".

use crate::checkout::write_blob_to_worktree;
use crate::commit::{now_timestamp, FileMap};
use crate::error::{Error, IoContext, Result};
use crate::fsutil::{atomic_write, prune_empty_dirs};
use crate::index::IndexEntry;
use crate::lock::RepoLock;
use crate::merge::MergeState;
use crate::oid::ObjectId;
use crate::oplog::Journal;
use crate::paths::to_fs_path;
use crate::repo::Repository;
use crate::status::{diff_maps, worktree_states, Change};
use crate::worktree::{lstat_regular, WtState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

type Delta = BTreeMap<String, Option<ObjectId>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashEntry {
    pub message: String,
    pub branch: Option<String>,
    /// HEAD commit the changes were taken against.
    pub base: Option<String>,
    pub timestamp: String,
    /// Index vs `base`.
    pub staged: Delta,
    /// Work tree vs index, only where they differ.
    pub worktree: Delta,
}

#[derive(Serialize, Deserialize, Default)]
struct StashFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: Vec<StashEntry>,
}

fn file_path(repo: &Repository) -> std::path::PathBuf {
    repo.vcs_dir().join("stash.json")
}

fn load(repo: &Repository) -> Result<StashFile> {
    match crate::fsutil::read_optional(&file_path(repo))? {
        None => Ok(StashFile::default()),
        Some(d) => serde_json::from_slice(&d)
            .map_err(|e| Error::corrupt(format!("cannot parse stash.json: {e}"))),
    }
}

fn save(repo: &Repository, f: &StashFile) -> Result<()> {
    let f = StashFile {
        version: 1,
        entries: f.entries.clone(),
    };
    atomic_write(
        &file_path(repo),
        &serde_json::to_vec(&f).expect("serializing stash cannot fail"),
    )
}

fn ensure_no_merge(repo: &Repository) -> Result<()> {
    if MergeState::load(repo)?.is_some() {
        return Err(Error::refused(
            "a merge is in progress; finish it with 'merge --continue' or 'merge --abort'",
        ));
    }
    Ok(())
}

/// Saved entries, newest first.
pub fn list(repo: &Repository) -> Result<Vec<StashEntry>> {
    Ok(load(repo)?.entries)
}

/// Save index + work-tree changes of tracked files and reset them to HEAD.
pub fn push(repo: &Repository, lock: &RepoLock, message: Option<&str>) -> Result<StashEntry> {
    ensure_no_merge(repo)?;
    let root = repo.root();
    let mut index = repo.load_index()?;
    let base = repo.head_files()?;
    let idx_map = index.file_map();

    let mut staged = Delta::new();
    for (p, c) in diff_maps(&base, &idx_map) {
        staged.insert(
            p.clone(),
            if c == Change::Deleted {
                None
            } else {
                Some(idx_map[&p])
            },
        );
    }
    let mut worktree = Delta::new();
    for (p, st) in worktree_states(repo, &index)? {
        match st {
            WtState::Clean { .. } => {}
            WtState::Deleted => {
                worktree.insert(p, None);
            }
            WtState::Modified { .. } => {
                let (h, _) = repo.objects().store_file(&to_fs_path(root, &p))?;
                worktree.insert(p, Some(h));
            }
        }
    }
    // Staged deletions whose file is gone from disk: bring the file back on reset and
    // remember that it was absent.
    for (p, h) in &staged {
        if h.is_none() && lstat_regular(root, p)?.is_none() {
            worktree.insert(p.clone(), None);
        }
    }
    if staged.is_empty() && worktree.is_empty() {
        return Err(Error::refused("no local changes to save"));
    }

    let branch = repo.current_branch()?;
    let head = repo.head_commit_id()?;
    let message = match message.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => m.to_string(),
        None => format!(
            "WIP on {}",
            branch
                .clone()
                .unwrap_or_else(|| "(detached HEAD)".to_string())
        ),
    };
    let entry = StashEntry {
        message,
        branch,
        base: head,
        timestamp: now_timestamp(),
        staged,
        worktree,
    };
    let mut journal = Journal::begin(repo, lock, "stash", "push")?;
    journal.capture_stash()?;
    let paths: BTreeSet<&String> = entry.staged.keys().chain(entry.worktree.keys()).collect();
    journal.capture(paths.iter().map(|p| p.as_str()))?;
    let mut file = load(repo)?;
    file.entries.insert(0, entry.clone());
    save(repo, &file)?;

    // Reset the touched paths to HEAD.
    for p in paths {
        let had_index = index.entries.contains_key(p.as_str());
        match base.get(p.as_str()) {
            Some(h) => {
                let exists = lstat_regular(root, p)?.is_some();
                if !had_index && exists {
                    // `rm --cached` leftover: keep the user's file, just restage nothing.
                    index
                        .entries
                        .insert(p.clone(), IndexEntry::without_stat(*h));
                } else {
                    let st = write_blob_to_worktree(repo, p, h)?;
                    index
                        .entries
                        .insert(p.clone(), IndexEntry::with_stat(*h, &st));
                }
            }
            None => {
                index.entries.remove(p.as_str());
                remove_worktree_file(repo, p)?;
            }
        }
    }
    index.save()?;
    journal.finish()?;
    Ok(entry)
}

fn remove_worktree_file(repo: &Repository, p: &str) -> Result<()> {
    let fp = to_fs_path(repo.root(), p);
    if lstat_regular(repo.root(), p)?.is_some() {
        std::fs::remove_file(&fp).at(&fp)?;
        if let Some(dir) = fp.parent() {
            prune_empty_dirs(dir, repo.root());
        }
    }
    Ok(())
}

/// Re-apply the newest stash and drop it. Refuses (changing nothing, keeping the stash)
/// when a touched path changed in HEAD since the stash was taken, has local changes, or an
/// untracked file is in the way.
pub fn pop(repo: &Repository, lock: &RepoLock) -> Result<StashEntry> {
    ensure_no_merge(repo)?;
    let mut file = load(repo)?;
    let Some(entry) = file.entries.first().cloned() else {
        return Err(Error::refused("no stash entries found"));
    };
    let root = repo.root();
    let stash_base: FileMap = match &entry.base {
        Some(b) => repo.read_commit(b)?.files,
        None => FileMap::new(),
    };
    let head = repo.head_files()?;
    let mut index = repo.load_index()?;
    let states: BTreeMap<String, WtState> = worktree_states(repo, &index)?.into_iter().collect();

    let paths: BTreeSet<&String> = entry.staged.keys().chain(entry.worktree.keys()).collect();
    let mut conflicts = Vec::new();
    for p in &paths {
        let in_head = head.get(p.as_str());
        let bad = in_head != stash_base.get(p.as_str())
            || match index.entries.get(p.as_str()) {
                Some(e) => {
                    Some(&e.hash) != in_head
                        || !matches!(states.get(p.as_str()), Some(WtState::Clean { .. }))
                }
                None => in_head.is_some() || lstat_regular(root, p)?.is_some(),
            };
        if bad {
            conflicts.push(p.to_string());
        }
    }
    if !conflicts.is_empty() {
        return Err(Error::refused(format!(
            "stash not applied; these paths conflict with the current state: {}",
            conflicts.join(", ")
        )));
    }

    let mut journal = Journal::begin(repo, lock, "stash", "pop")?;
    journal.capture_stash()?;
    journal.capture(paths.iter().map(|p| p.as_str()))?;
    for p in paths {
        let idx_final: Option<ObjectId> = match entry.staged.get(p) {
            Some(v) => *v,
            None => index.entries.get(p.as_str()).map(|e| e.hash),
        };
        let wt_final: Option<Option<ObjectId>> = match entry.worktree.get(p) {
            Some(w) => Some(*w),
            None => match entry.staged.get(p) {
                Some(Some(h)) => Some(Some(*h)),
                _ => None,
            },
        };
        let mut stat_entry = None;
        match wt_final {
            Some(Some(h)) => {
                let st = write_blob_to_worktree(repo, p, &h)?;
                stat_entry = Some((h, st));
            }
            Some(None) => remove_worktree_file(repo, p)?,
            None => {}
        }
        match idx_final {
            Some(h) if entry.staged.contains_key(p.as_str()) => {
                let e = match stat_entry {
                    Some((wh, st)) if wh == h => IndexEntry::with_stat(h, &st),
                    _ => IndexEntry::without_stat(h),
                };
                index.entries.insert(p.clone(), e);
            }
            None if entry.staged.contains_key(p.as_str()) => {
                index.entries.remove(p.as_str());
            }
            _ => {}
        }
    }
    index.save()?;
    file.entries.remove(0);
    save(repo, &file)?;
    journal.finish()?;
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops;

    fn setup() -> (tempfile::TempDir, Repository) {
        let t = tempfile::tempdir().unwrap();
        let repo = Repository::init(t.path()).unwrap();
        std::fs::write(t.path().join("a.txt"), "a\n").unwrap();
        std::fs::write(t.path().join("b.txt"), "b\n").unwrap();
        commit_all(&repo, "first");
        (t, repo)
    }

    fn commit_all(repo: &Repository, msg: &str) {
        let lock = repo.lock().unwrap();
        ops::add(repo, &lock, &[String::new()], false).unwrap();
        ops::commit(repo, &lock, Some(msg), false).unwrap();
    }

    #[test]
    fn push_pop_roundtrip() {
        let (t, repo) = setup();
        let r = t.path();
        std::fs::write(r.join("a.txt"), "a2\n").unwrap(); // unstaged
        std::fs::write(r.join("b.txt"), "b2\n").unwrap(); // staged
        std::fs::write(r.join("c.txt"), "c\n").unwrap(); // staged add
        {
            let lock = repo.lock().unwrap();
            ops::add(&repo, &lock, &["b.txt".into(), "c.txt".into()], false).unwrap();
        }
        let lock = repo.lock().unwrap();
        push(&repo, &lock, Some("wip")).unwrap();
        assert_eq!(std::fs::read_to_string(r.join("a.txt")).unwrap(), "a\n");
        assert_eq!(std::fs::read_to_string(r.join("b.txt")).unwrap(), "b\n");
        assert!(!r.join("c.txt").exists());
        assert_eq!(list(&repo).unwrap().len(), 1);
        pop(&repo, &lock).unwrap();
        assert_eq!(std::fs::read_to_string(r.join("a.txt")).unwrap(), "a2\n");
        assert_eq!(std::fs::read_to_string(r.join("b.txt")).unwrap(), "b2\n");
        assert_eq!(std::fs::read_to_string(r.join("c.txt")).unwrap(), "c\n");
        assert!(list(&repo).unwrap().is_empty());
        drop(lock);
        let st = crate::status::status(&repo, Default::default()).unwrap();
        assert_eq!(st.staged.len(), 2); // b modified, c added
        assert_eq!(st.unstaged, vec![("a.txt".to_string(), Change::Modified)]);
    }

    #[test]
    fn pop_refuses_on_conflict_and_keeps_stash() {
        let (t, repo) = setup();
        let r = t.path();
        std::fs::write(r.join("a.txt"), "mine\n").unwrap();
        let lock = repo.lock().unwrap();
        push(&repo, &lock, None).unwrap();
        drop(lock);
        std::fs::write(r.join("a.txt"), "theirs\n").unwrap();
        commit_all(&repo, "second");
        let lock = repo.lock().unwrap();
        let e = pop(&repo, &lock).unwrap_err();
        assert!(e.to_string().contains("a.txt"), "{e}");
        assert_eq!(list(&repo).unwrap().len(), 1);
        assert_eq!(
            std::fs::read_to_string(r.join("a.txt")).unwrap(),
            "theirs\n"
        );
    }

    #[test]
    fn nothing_to_stash_and_empty_pop() {
        let (_t, repo) = setup();
        let lock = repo.lock().unwrap();
        assert!(push(&repo, &lock, None).is_err());
        assert!(pop(&repo, &lock).is_err());
    }

    #[test]
    fn deleted_file_is_restored_and_redeleted() {
        let (t, repo) = setup();
        let r = t.path();
        std::fs::remove_file(r.join("a.txt")).unwrap();
        let lock = repo.lock().unwrap();
        push(&repo, &lock, None).unwrap();
        assert!(r.join("a.txt").exists());
        pop(&repo, &lock).unwrap();
        assert!(!r.join("a.txt").exists());
    }
}
