//! Switching the work tree between snapshots (checkout, fast-forward, reset --hard, merge
//! abort). The safety check runs completely before anything is modified (DESIGN §3).

use crate::commit::FileMap;
use crate::error::{Error, IoContext, Result};
use crate::fsutil::{atomic_write_nosync, prune_empty_dirs, StatData};
use crate::index::{Index, IndexEntry};
use crate::lock::RepoLock;
use crate::merge::MergeState;
use crate::oid::ObjectId;
use crate::oplog::Journal;
use crate::paths::{check_no_symlink_ancestors, path_in, to_fs_path, validate_repo_path};
use crate::refs::Head;
use crate::repo::Repository;
use crate::status::states_for;
use crate::worktree::{lstat_regular, worktree_hash, WtState};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Outcome of a tree switch.
#[derive(Debug, Default, Clone)]
pub struct SwitchReport {
    /// Files written to the work tree.
    pub written: Vec<String>,
    /// Files removed from the work tree.
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Write(ObjectId),
    Remove,
    /// Index entry is set to the target, work tree already matches.
    SetIndex(ObjectId),
}

/// Move work tree + index from snapshot `from` (the current HEAD) to `to`.
///
/// Without `force`: tracked files that differ between `from` and `to` must be clean
/// (index == from, work tree == index); untracked files must not be overwritten; other
/// local modifications are carried over. With `force`: the result is exactly `to` for every
/// tracked path (untracked files are only overwritten when `to` contains them, never
/// deleted).
pub fn switch_tree(
    repo: &Repository,
    _lock: &RepoLock,
    index: &mut Index,
    from: &FileMap,
    to: &FileMap,
    force: bool,
) -> Result<SwitchReport> {
    switch_tree_recorded(repo, index, from, to, force, None)
}

pub(crate) fn switch_tree_recorded(
    repo: &Repository,
    index: &mut Index,
    from: &FileMap,
    to: &FileMap,
    force: bool,
    journal: Option<&mut Journal<'_>>,
) -> Result<SwitchReport> {
    for p in to.keys() {
        validate_repo_path(p)?;
    }
    check_snapshot_shape(to)?;

    // Candidate paths.
    let mut cand: BTreeSet<String> = BTreeSet::new();
    for (p, h) in to {
        if from.get(p) != Some(h) {
            cand.insert(p.clone());
        }
    }
    for p in from.keys() {
        if !to.contains_key(p) {
            cand.insert(p.clone());
        }
    }
    if force {
        cand.extend(index.entries.keys().cloned());
        cand.extend(to.keys().cloned());
    }
    let cand: Vec<String> = cand.into_iter().collect();
    let states = states_for(repo, index, &cand)?;

    let mut actions: BTreeMap<String, Action> = BTreeMap::new();
    let mut problems: Vec<String> = Vec::new();
    let root = repo.root();

    for p in &cand {
        let h = from.get(p);
        let t = to.get(p);
        let i = index.entries.get(p).map(|e| e.hash);
        let wt_clean = match (i, states.get(p)) {
            (Some(_), Some(WtState::Clean { .. })) => true,
            (Some(_), _) => false,
            (None, _) => lstat_regular(root, p)?.is_none(),
        };
        if i.is_none() && t.is_none() && !(force && h.is_some()) {
            // Not tracked in the index nor in the target: whatever file has this name is
            // untracked and stays.
            continue;
        }
        if i.is_some() && i.as_ref() == t && wt_clean {
            continue; // index and work tree already in the target state
        }
        if force {
            match t {
                Some(t) => {
                    let wt_matches_t = match states.get(p) {
                        Some(WtState::Clean { .. }) => i == Some(*t),
                        Some(WtState::Modified { hash }) => hash == t,
                        _ => worktree_hash(root, p)?.as_ref() == Some(t),
                    };
                    actions.insert(
                        p.clone(),
                        if wt_matches_t {
                            Action::SetIndex(*t)
                        } else {
                            Action::Write(*t)
                        },
                    );
                }
                None => {
                    actions.insert(p.clone(), Action::Remove);
                }
            }
            continue;
        }
        let index_clean = i.as_ref() == h;
        if i.is_none() && h.is_none() {
            // Untracked in the current state; target adds it.
            let t = t.expect("candidate differs from target");
            match worktree_hash(root, p)? {
                None => {
                    actions.insert(p.clone(), Action::Write(*t));
                }
                Some(w) if w == *t => {
                    actions.insert(p.clone(), Action::SetIndex(*t));
                }
                Some(_) => problems.push(format!(
                    "untracked working tree file '{p}' would be overwritten"
                )),
            }
            continue;
        }
        if index_clean && wt_clean {
            match t {
                Some(t) => actions.insert(p.clone(), Action::Write(*t)),
                None => actions.insert(p.clone(), Action::Remove),
            };
        } else {
            problems.push(format!("your local changes to '{p}' would be overwritten"));
        }
    }

    // Directory / file collisions for files we are going to write.
    let removed: BTreeSet<&str> = actions
        .iter()
        .filter(|(_, a)| matches!(a, Action::Remove))
        .map(|(p, _)| p.as_str())
        .collect();
    let removal_paths = removed.iter().map(|p| to_fs_path(root, p)).collect();
    for (p, a) in &actions {
        if !matches!(a, Action::Write(_)) {
            continue;
        }
        if let Err(e) = check_ancestors(repo, index, p, &removed) {
            problems.push(e);
        }
        let fs_path = to_fs_path(root, p);
        if let Ok(m) = std::fs::symlink_metadata(&fs_path) {
            if m.is_dir() {
                if let Err(error) = check_directory(&fs_path, &removal_paths) {
                    problems.push(error.to_string());
                }
            } else if m.file_type().is_symlink() && !force {
                problems.push(format!("'{p}' is a symlink in the work tree; refusing"));
            }
        }
    }

    if !problems.is_empty() {
        problems.sort();
        problems.dedup();
        return Err(Error::refused(format!(
            "checkout would lose data:\n  {}\nCommit, stash away (copy) or discard these changes, or use --force.",
            problems.join("\n  ")
        )));
    }

    // Every blob to write must exist before we touch anything.
    for a in actions.values() {
        if let Action::Write(h) = a {
            if !repo.objects().has(h) {
                return Err(Error::corrupt(format!("missing object {h}")));
            }
        }
    }

    if let Some(journal) = journal {
        journal.capture(actions.iter().filter_map(|(path, action)| {
            (!matches!(action, Action::SetIndex(_))).then_some(path.as_str())
        }))?;
    }
    apply_actions(repo, index, &actions)?;
    let mut report = SwitchReport::default();
    for (p, a) in &actions {
        match a {
            Action::Write(_) => report.written.push(p.clone()),
            Action::Remove => report.removed.push(p.clone()),
            Action::SetIndex(_) => {}
        }
    }
    index.save()?;
    Ok(report)
}

/// A snapshot must not contain both `a` and `a/b`.
fn check_snapshot_shape(files: &FileMap) -> Result<()> {
    let mut prev: Option<&String> = None;
    for p in files.keys() {
        if let Some(q) = prev {
            if p.len() > q.len() && p.starts_with(q.as_str()) && p.as_bytes()[q.len()] == b'/' {
                return Err(Error::corrupt(format!(
                    "snapshot contains both file '{q}' and '{p}'"
                )));
            }
        }
        prev = Some(p);
    }
    // keys sorted: "a" < "a-b" < "a/b" — check every file against its ancestors as well
    for p in files.keys() {
        let mut i = 0;
        while let Some(off) = p[i..].find('/') {
            let anc = &p[..i + off];
            if files.contains_key(anc) {
                return Err(Error::corrupt(format!(
                    "snapshot contains both file '{anc}' and '{p}'"
                )));
            }
            i += off + 1;
        }
    }
    Ok(())
}

fn check_ancestors(
    repo: &Repository,
    index: &Index,
    p: &str,
    removed: &BTreeSet<&str>,
) -> std::result::Result<(), String> {
    let root = repo.root();
    let mut i = 0;
    while let Some(off) = p[i..].find('/') {
        let anc = &p[..i + off];
        let fp = to_fs_path(root, anc);
        match std::fs::symlink_metadata(&fp) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "'{anc}' is a symlink; refusing to write '{p}' through it"
                ))
            }
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                if !(removed.contains(anc) && index.entries.contains_key(anc)) {
                    return Err(format!(
                        "untracked working tree file '{anc}' would be overwritten (needed as a directory)"
                    ));
                }
                return Ok(());
            }
            Err(_) => return Ok(()),
        }
        i += off + 1;
    }
    Ok(())
}

/// Validate file/directory transitions before any mutation. Only directories emptied
/// by the listed removals can be replaced. Inspect ignored files as well.
pub(crate) fn check_directory(dir: &Path, removals: &BTreeSet<PathBuf>) -> Result<()> {
    for child in std::fs::read_dir(dir).at(dir)? {
        let child = child.at(dir)?;
        let path = child.path();
        if child.file_type().at(&path)?.is_dir() && removals.iter().any(|p| p.starts_with(&path)) {
            check_directory(&path, removals)?;
        } else if !removals.contains(&path) {
            return Err(Error::refused(format!(
                "directory '{}' contains a file or directory in the way",
                dir.display()
            )));
        }
    }
    Ok(())
}

fn apply_actions(
    repo: &Repository,
    index: &mut Index,
    actions: &BTreeMap<String, Action>,
) -> Result<()> {
    let root = repo.root();
    // 1. removals (so that file→directory transitions work)
    for (p, a) in actions {
        if *a == Action::Remove {
            let fp = to_fs_path(root, p);
            match std::fs::symlink_metadata(&fp) {
                Ok(m) if !m.is_dir() => {
                    std::fs::remove_file(&fp).at(&fp)?;
                }
                _ => {}
            }
            if let Some(parent) = fp.parent() {
                prune_empty_dirs(parent, root);
            }
            index.entries.remove(p);
        }
    }
    // 2. writes, in parallel
    let writes: Vec<(&String, &ObjectId)> = actions
        .iter()
        .filter_map(|(p, a)| match a {
            Action::Write(h) => Some((p, h)),
            _ => None,
        })
        .collect();
    let results: Vec<(String, IndexEntry)> = writes
        .par_iter()
        .map(|(p, h)| {
            let st = write_blob_to_worktree(repo, p, h)?;
            Ok(((*p).clone(), IndexEntry::with_stat(**h, &st)))
        })
        .collect::<Result<_>>()?;
    for (p, e) in results {
        index.entries.insert(p, e);
    }
    // 3. index-only updates
    for (p, a) in actions {
        if let Action::SetIndex(h) = a {
            let e = match lstat_regular(root, p)? {
                Some(st) => IndexEntry::with_stat(*h, &st),
                None => IndexEntry::without_stat(*h),
            };
            index.entries.insert(p.clone(), e);
        }
    }
    Ok(())
}

/// Write blob `h` to work-tree path `p` atomically (refusing symlinked ancestors) and
/// return the new file's stat data.
pub fn write_blob_to_worktree(repo: &Repository, p: &str, h: &ObjectId) -> Result<StatData> {
    validate_repo_path(p)?;
    let root = repo.root();
    check_no_symlink_ancestors(root, p)?;
    let data = repo.objects().read(h)?;
    write_worktree_file(repo, p, &data)
}

/// Write raw bytes to a work-tree path (validated, symlink-safe, atomic).
pub fn write_worktree_file(repo: &Repository, p: &str, data: &[u8]) -> Result<StatData> {
    validate_repo_path(p)?;
    let root = repo.root();
    check_no_symlink_ancestors(root, p)?;
    let fp = to_fs_path(root, p);
    if let Ok(m) = std::fs::symlink_metadata(&fp) {
        if m.is_dir() {
            std::fs::remove_dir(&fp).at(&fp)?;
        }
    }
    atomic_write_nosync(&fp, data)?;
    let m = std::fs::symlink_metadata(&fp).at(&fp)?;
    Ok(StatData::from_metadata(&m))
}

fn ensure_no_merge(repo: &Repository) -> Result<()> {
    if MergeState::load(repo)?.is_some() {
        return Err(Error::refused(
            "a merge is in progress; finish it with 'merge --continue' or 'merge --abort'",
        ));
    }
    Ok(())
}

/// What `checkout` did.
#[derive(Debug, Clone)]
pub struct CheckoutOutcome {
    pub report: SwitchReport,
    pub head: Head,
    pub already_there: bool,
}

/// `checkout <branch>`.
pub fn checkout_branch(
    repo: &Repository,
    lock: &RepoLock,
    name: &str,
    force: bool,
) -> Result<CheckoutOutcome> {
    ensure_no_merge(repo)?;
    let tip = repo
        .refs()
        .branch_tip(name)?
        .ok_or_else(|| Error::BadRevision(format!("branch '{name}' does not exist")))?;
    let cur_head = repo.head()?;
    let from_id = repo.head_commit_id()?;
    let from = repo.head_files()?;
    let to = match &tip {
        Some(id) => repo.read_commit(id)?.files,
        None => FileMap::new(),
    };
    let mut index = repo.load_index()?;
    let mut journal = Journal::begin(repo, lock, "checkout", format!("switch to {name}"))?;
    let report = switch_tree_recorded(repo, &mut index, &from, &to, force, Some(&mut journal))?;
    let already = cur_head == Head::Branch(name.to_string());
    repo.refs().set_head_branch(name)?;
    if let Some(t) = &tip {
        let msg = format!("moving from {} to {name}", describe_head(&cur_head));
        repo.reflog()
            .record(None, from_id.as_deref(), t, "checkout", &msg)?;
    }
    journal.finish()?;
    Ok(CheckoutOutcome {
        report,
        head: Head::Branch(name.to_string()),
        already_there: already,
    })
}

/// `checkout -b <name> [<start>]`.
pub fn checkout_new_branch(
    repo: &Repository,
    lock: &RepoLock,
    name: &str,
    start: Option<&str>,
    force: bool,
) -> Result<CheckoutOutcome> {
    crate::paths::validate_branch_name(name)?;
    ensure_no_merge(repo)?;
    if repo.refs().branch_tip(name)?.is_some() {
        return Err(Error::refused(format!(
            "a branch named '{name}' already exists"
        )));
    }
    let cur_head = repo.head()?;
    let from_id = repo.head_commit_id()?;
    let start_id = match start {
        Some(s) => Some(crate::revision::resolve(repo, s)?),
        None => from_id.clone(),
    };
    let from = repo.head_files()?;
    let to = match &start_id {
        Some(id) => repo.read_commit(id)?.files,
        None => FileMap::new(),
    };
    let mut index = repo.load_index()?;
    let mut journal = Journal::begin(
        repo,
        lock,
        "checkout",
        format!("create and switch to {name}"),
    )?;
    let report = switch_tree_recorded(repo, &mut index, &from, &to, force, Some(&mut journal))?;
    repo.refs().set_branch(name, start_id.as_deref())?;
    repo.refs().set_head_branch(name)?;
    if let Some(t) = &start_id {
        repo.reflog().record_branch_only(
            name,
            None,
            t,
            "branch",
            &format!("Created from {}", start.unwrap_or("HEAD")),
        )?;
        let msg = format!("moving from {} to {name}", describe_head(&cur_head));
        repo.reflog()
            .record(None, from_id.as_deref(), t, "checkout", &msg)?;
    }
    journal.finish()?;
    Ok(CheckoutOutcome {
        report,
        head: Head::Branch(name.to_string()),
        already_there: false,
    })
}

/// `checkout <commit>` — detach HEAD.
pub fn checkout_detached(
    repo: &Repository,
    lock: &RepoLock,
    id: &str,
    force: bool,
) -> Result<CheckoutOutcome> {
    checkout_detached_recorded(repo, lock, id, force, "checkout")
}

/// Check out a release snapshot as the local part of pull.
pub fn checkout_pull_release(
    repo: &Repository,
    lock: &RepoLock,
    id: &str,
) -> Result<CheckoutOutcome> {
    checkout_detached_recorded(repo, lock, id, false, "pull")
}

fn checkout_detached_recorded(
    repo: &Repository,
    lock: &RepoLock,
    id: &str,
    force: bool,
    kind: &'static str,
) -> Result<CheckoutOutcome> {
    ensure_no_merge(repo)?;
    let cur_head = repo.head()?;
    let from_id = repo.head_commit_id()?;
    let from = repo.head_files()?;
    let to = repo.read_commit(id)?.files;
    let mut index = repo.load_index()?;
    let mut journal = Journal::begin(repo, lock, kind, format!("detach at {id}"))?;
    let report = switch_tree_recorded(repo, &mut index, &from, &to, force, Some(&mut journal))?;
    repo.refs().set_head_detached(id)?;
    let msg = format!("moving from {} to {id}", describe_head(&cur_head));
    repo.reflog()
        .record(None, from_id.as_deref(), id, "checkout", &msg)?;
    journal.finish()?;
    Ok(CheckoutOutcome {
        report,
        head: Head::Detached(id.to_string()),
        already_there: false,
    })
}

/// `checkout [<rev>] -- <paths…>`: overwrite work-tree files from the index (or from
/// `rev`, which also updates the index). Returns the restored paths.
pub fn checkout_paths(
    repo: &Repository,
    lock: &RepoLock,
    rev: Option<&str>,
    pathspecs: &[String],
) -> Result<Vec<String>> {
    let mut journal = Journal::begin(repo, lock, "checkout", "restore paths")?;
    let mut index = repo.load_index()?;
    let source: FileMap = match rev {
        Some(r) => repo.read_commit(&crate::revision::resolve(repo, r)?)?.files,
        None => index.file_map(),
    };
    let mut out = Vec::new();
    for spec in pathspecs {
        let matched: Vec<(String, ObjectId)> = source
            .iter()
            .filter(|(p, _)| path_in(p, spec))
            .map(|(p, h)| (p.clone(), *h))
            .collect();
        if matched.is_empty() {
            return Err(Error::refused(format!(
                "pathspec '{spec}' did not match any file known to fullrepo"
            )));
        }
        journal.capture(matched.iter().map(|(p, _)| p.as_str()))?;
        for (p, h) in matched {
            let st = write_blob_to_worktree(repo, &p, &h)?;
            if rev.is_some() || index.entries.get(&p).map(|e| e.hash) == Some(h) {
                index
                    .entries
                    .insert(p.clone(), IndexEntry::with_stat(h, &st));
            }
            out.push(p);
        }
    }
    index.save()?;
    out.sort();
    out.dedup();
    journal.finish()?;
    Ok(out)
}

/// Human description of HEAD for reflog messages.
pub fn describe_head(h: &Head) -> String {
    match h {
        Head::Branch(b) => b.clone(),
        Head::Detached(id) => id.chars().take(12).collect(),
    }
}
