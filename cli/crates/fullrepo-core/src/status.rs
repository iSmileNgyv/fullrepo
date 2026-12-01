//! `status`: staged (index vs HEAD), unstaged (work tree vs index), untracked.

use crate::commit::FileMap;
use crate::error::Result;
use crate::index::{Index, IndexEntry};
use crate::lock::RepoLock;
use crate::merge::MergeState;
use crate::repo::Repository;
use crate::worktree::{check_entry, scan, WtState};
use rayon::prelude::*;
use std::collections::BTreeMap;

/// Kind of change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    Added,
    Modified,
    Deleted,
}

/// Full status.
#[derive(Debug, Default, Clone)]
pub struct Status {
    pub staged: Vec<(String, Change)>,
    pub unstaged: Vec<(String, Change)>,
    pub untracked: Vec<String>,
    /// Non-regular files (symlinks…) that are skipped.
    pub special: Vec<String>,
    /// Paths still unresolved in an in-progress merge.
    pub conflicts: Vec<String>,
    pub merge_in_progress: bool,
}

impl Status {
    /// No staged or unstaged change (untracked files don't count).
    pub fn is_clean(&self) -> bool {
        self.staged.is_empty() && self.unstaged.is_empty()
    }
}

/// Diff two snapshots: changes needed to go from `from` to `to`.
pub fn diff_maps(from: &FileMap, to: &FileMap) -> Vec<(String, Change)> {
    let mut out = Vec::new();
    for (p, h) in to {
        match from.get(p) {
            None => out.push((p.clone(), Change::Added)),
            Some(o) if o != h => out.push((p.clone(), Change::Modified)),
            _ => {}
        }
    }
    for p in from.keys() {
        if !to.contains_key(p) {
            out.push((p.clone(), Change::Deleted));
        }
    }
    out.sort();
    out
}

/// Compare every index entry with the work tree in parallel. Returns per-path states.
pub fn worktree_states(repo: &Repository, index: &Index) -> Result<Vec<(String, WtState)>> {
    let root = repo.root();
    let entries: Vec<(&String, &IndexEntry)> = index.entries.iter().collect();
    entries
        .par_iter()
        .map(|(p, e)| Ok(((*p).clone(), check_entry(root, index, p, e)?)))
        .collect()
}

/// Apply refreshed stat data from `states` to the index. Returns true if anything changed.
pub fn apply_refresh(index: &mut Index, states: &[(String, WtState)]) -> bool {
    let mut changed = false;
    for (p, s) in states {
        if let WtState::Clean {
            refreshed: Some(st),
        } = s
        {
            if let Some(e) = index.entries.get_mut(p) {
                *e = IndexEntry::with_stat(e.hash, st);
                changed = true;
            }
        }
    }
    changed
}

/// Options for [`status`].
#[derive(Debug, Clone, Copy)]
pub struct StatusOptions {
    pub untracked: bool,
    /// Refresh the stat cache when possible (takes the lock non-blocking).
    pub refresh: bool,
}

impl Default for StatusOptions {
    fn default() -> Self {
        StatusOptions {
            untracked: true,
            refresh: true,
        }
    }
}

/// Compute the status. If `opts.refresh`, tries the lock without blocking and rewrites the
/// index when re-hashing proved files unchanged.
pub fn status(repo: &Repository, opts: StatusOptions) -> Result<Status> {
    let lock = if opts.refresh {
        RepoLock::try_acquire(repo.vcs_dir())?
    } else {
        None
    };
    // The index and the HEAD snapshot are independent JSON files: parse them in parallel.
    let (index, head) = rayon::join(|| repo.load_index(), || repo.head_files());
    let mut index = index?;
    let st = status_inner(repo, &index, &head?, opts.untracked)?;
    if let Some(_l) = &lock {
        if apply_refresh(&mut index, &st.1) {
            index.save()?;
        }
    }
    Ok(st.0)
}

/// Status against an already loaded index (does not write anything). Also returns the raw
/// work-tree states so callers can refresh the index.
pub fn status_with_index(
    repo: &Repository,
    index: &Index,
    untracked: bool,
) -> Result<(Status, Vec<(String, WtState)>)> {
    let head = repo.head_files()?;
    status_inner(repo, index, &head, untracked)
}

fn status_inner(
    repo: &Repository,
    index: &Index,
    head: &FileMap,
    untracked: bool,
) -> Result<(Status, Vec<(String, WtState)>)> {
    let idx_map = index.file_map();
    let mut s = Status {
        staged: diff_maps(head, &idx_map),
        ..Status::default()
    };

    let (states, scan_res) = if untracked {
        let (a, b) = rayon::join(
            || worktree_states(repo, index),
            || scan(repo.root(), "", false),
        );
        (a?, Some(b?))
    } else {
        (worktree_states(repo, index)?, None)
    };
    for (p, st) in &states {
        match st {
            WtState::Clean { .. } => {}
            WtState::Modified { .. } => s.unstaged.push((p.clone(), Change::Modified)),
            WtState::Deleted => s.unstaged.push((p.clone(), Change::Deleted)),
        }
    }
    if let Some(sc) = scan_res {
        s.untracked = sc
            .files
            .into_iter()
            .filter(|f| !index.entries.contains_key(&f.rel))
            .map(|f| f.rel)
            .collect();
        s.special = sc.special;
    }
    if let Some(ms) = MergeState::load(repo)? {
        s.merge_in_progress = true;
        s.conflicts = ms.conflicts;
    }
    Ok((s, states))
}

/// Map of path → work-tree state restricted to the given paths (used by checkout/merge
/// safety checks; only the touched paths are examined).
pub fn states_for(
    repo: &Repository,
    index: &Index,
    paths: &[String],
) -> Result<BTreeMap<String, WtState>> {
    let root = repo.root();
    let v: Vec<(String, WtState)> = paths
        .par_iter()
        .filter_map(|p| index.entries.get(p).map(|e| (p, e)))
        .map(|(p, e)| Ok((p.clone(), check_entry(root, index, p, e)?)))
        .collect::<Result<_>>()?;
    Ok(v.into_iter().collect())
}
