//! Porcelain operations: add, rm, restore, commit, reset, branch management.

use crate::checkout::{switch_tree_recorded, write_blob_to_worktree};
use crate::commit::{now_timestamp, Commit, FileMap};
use crate::error::{Error, Result};
use crate::fsutil::prune_empty_dirs;
use crate::graph::Graph;
use crate::index::{Index, IndexEntry};
use crate::lock::RepoLock;
use crate::merge::{mark_resolved, MergeState};
use crate::oplog::Journal;
use crate::path_access::{EffectiveAccess, PathAccess};
use crate::paths::{path_in, to_fs_path, validate_branch_name};
use crate::refs::Head;
use crate::repo::Repository;
use crate::worktree::{check_entry, lstat_regular, scan, IgnoreMatcher, WtState};
use rayon::prelude::*;
use std::collections::BTreeSet;

// ---------------------------------------------------------------------------------------
// add
// ---------------------------------------------------------------------------------------

/// What `add` changed.
#[derive(Debug, Default, Clone)]
pub struct AddReport {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub removed: Vec<String>,
    /// Merge conflicts marked as resolved.
    pub resolved: Vec<String>,
    /// Non-regular files that were skipped.
    pub skipped: Vec<String>,
}

/// Stage `pathspecs` (repo-relative; `""` = whole work tree). Directories are staged
/// recursively including deletions of tracked files below them. Ignored untracked files
/// are skipped; naming an ignored file explicitly is an error unless `force`.
pub fn add(
    repo: &Repository,
    lock: &RepoLock,
    pathspecs: &[String],
    force: bool,
) -> Result<AddReport> {
    let mut journal = Journal::begin(repo, lock, "add", "stage paths")?;
    let report = add_inner(repo, pathspecs, force, &mut journal)?;
    journal.finish()?;
    Ok(report)
}

fn add_inner(
    repo: &Repository,
    pathspecs: &[String],
    force: bool,
    journal: &mut Journal<'_>,
) -> Result<AddReport> {
    let root = repo.root();
    let mut index = repo.load_index()?;
    let matcher = IgnoreMatcher::new(root);
    let mut cands: BTreeSet<String> = BTreeSet::new();
    let mut report = AddReport::default();
    let conflicts: Vec<String> = MergeState::load(repo)?
        .map(|s| s.conflicts)
        .unwrap_or_default();

    for spec in pathspecs {
        let fp = if spec.is_empty() {
            root.to_path_buf()
        } else {
            to_fs_path(root, spec)
        };
        let meta = std::fs::symlink_metadata(&fp).ok();
        let tracked_under: Vec<String> = index
            .entries
            .keys()
            .filter(|p| path_in(p, spec))
            .cloned()
            .collect();
        match meta {
            Some(m) if m.is_dir() => {
                if !spec.is_empty() {
                    crate::paths::check_no_symlink_ancestors(root, &format!("{spec}/x"))?;
                }
                let sc = if force {
                    scan_all(root, spec)?
                } else {
                    scan(root, spec, false)?
                };
                cands.extend(sc.files.into_iter().map(|f| f.rel));
                report.skipped.extend(sc.special);
                cands.extend(tracked_under);
            }
            Some(m) if m.is_file() => {
                crate::paths::check_no_symlink_ancestors(root, spec)?;
                let tracked = index.entries.contains_key(spec);
                if !tracked && !force && matcher.is_ignored(spec, false) {
                    return Err(Error::refused(format!(
                        "the path '{spec}' is ignored by .fullrepoignore; use -f to add it anyway"
                    )));
                }
                cands.insert(spec.clone());
            }
            Some(_) => {
                if index.entries.contains_key(spec) {
                    cands.insert(spec.clone()); // replaced by a symlink etc. → stage removal
                } else {
                    return Err(Error::refused(format!(
                        "'{spec}' is not a regular file (symlinks are not tracked)"
                    )));
                }
            }
            None => {
                if tracked_under.is_empty() {
                    if conflicts.contains(spec) {
                        // conflicted path deleted by the user → resolution "deleted"
                        cands.insert(spec.clone());
                        continue;
                    }
                    return Err(Error::refused(format!(
                        "pathspec '{spec}' did not match any files"
                    )));
                }
                cands.extend(tracked_under);
            }
        }
    }

    let cands: Vec<String> = cands.into_iter().collect();
    enum Res {
        Unchanged(crate::ObjectId),
        Removed,
        Stored(IndexEntry),
    }
    let objects = repo.objects();
    let results: Vec<(String, Res)> = cands
        .par_iter()
        .map(|p| -> Result<(String, Res)> {
            let Some(st) = lstat_regular(root, p)? else {
                return Ok((p.clone(), Res::Removed));
            };
            if let Some(e) = index.entries.get(p) {
                if index.is_clean_by_stat(e, &st) {
                    return Ok((p.clone(), Res::Unchanged(e.hash)));
                }
            }
            let (h, _) = match objects.store_file(&to_fs_path(root, p)) {
                Ok(v) => v,
                Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                    return Ok((p.clone(), Res::Removed));
                }
                Err(e) => return Err(e),
            };
            Ok((p.clone(), Res::Stored(IndexEntry::with_stat(h, &st))))
        })
        .collect::<Result<_>>()?;

    for (p, r) in results {
        match r {
            Res::Unchanged(hash) => journal.observe_file(&p, hash),
            Res::Removed => {
                if index.entries.remove(&p).is_some() {
                    report.removed.push(p);
                }
            }
            Res::Stored(e) => {
                journal.observe_file(&p, e.hash);
                match index.entries.insert(p.clone(), e) {
                    None => report.added.push(p),
                    Some(old) if old.hash != e.hash => report.updated.push(p),
                    Some(_) => {}
                }
            }
        }
    }
    index.save()?;
    report.resolved = mark_resolved(repo, &cands)?;
    Ok(report)
}

/// Scan without ignore rules (for `add -f <dir>`), still skipping `.fullrepo`/`.git`.
fn scan_all(root: &std::path::Path, prefix: &str) -> Result<crate::worktree::Scan> {
    let start = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        to_fs_path(root, prefix)
    };
    let mut out = crate::worktree::Scan::default();
    let mut stack = vec![start];
    while let Some(d) = stack.pop() {
        let rd = std::fs::read_dir(&d).map_err(|e| Error::io(&d, e))?;
        for e in rd {
            let e = e.map_err(|er| Error::io(&d, er))?;
            let name = e.file_name();
            if name.eq_ignore_ascii_case(".fullrepo") || name.eq_ignore_ascii_case(".git") {
                continue;
            }
            let ft = e.file_type().map_err(|er| Error::io(e.path(), er))?;
            let path = e.path();
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let Some(rel) = rel
                .to_str()
                .map(|s| s.replace(std::path::MAIN_SEPARATOR, "/"))
            else {
                out.non_utf8.push(path.clone());
                continue;
            };
            if ft.is_dir() {
                if path.join(".fullrepo").is_dir() {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file() {
                out.files
                    .push(crate::worktree::WalkedFile { rel, stat: None });
            } else {
                out.special.push(rel);
            }
        }
    }
    out.files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// rm
// ---------------------------------------------------------------------------------------

/// `rm [--cached] [-r] [-f] <paths…>`. Returns removed paths.
pub fn rm(
    repo: &Repository,
    lock: &RepoLock,
    pathspecs: &[String],
    cached: bool,
    recursive: bool,
    force: bool,
) -> Result<Vec<String>> {
    let root = repo.root();
    let mut index = repo.load_index()?;
    let head = repo.head_files()?;
    let mut targets: BTreeSet<String> = BTreeSet::new();
    let conflicts: Vec<String> = MergeState::load(repo)?
        .map(|s| s.conflicts)
        .unwrap_or_default();
    let mut untracked_conflicts: Vec<String> = Vec::new();
    for spec in pathspecs {
        let m: Vec<String> = index
            .entries
            .keys()
            .filter(|p| path_in(p, spec))
            .cloned()
            .collect();
        if m.is_empty() && conflicts.contains(spec) {
            // e.g. deleted-by-us conflict: the file exists only in the work tree
            untracked_conflicts.push(spec.clone());
            continue;
        }
        if m.is_empty() {
            return Err(Error::refused(format!(
                "pathspec '{spec}' did not match any tracked files"
            )));
        }
        if !recursive && !(m.len() == 1 && m[0] == *spec) {
            return Err(Error::refused(format!(
                "not removing '{spec}' recursively without -r"
            )));
        }
        targets.extend(m);
    }
    if !force {
        let mut problems = Vec::new();
        for p in &targets {
            let e = index.entries[p];
            let staged = head.get(p) != Some(&e.hash);
            let wt = check_entry(root, &index, p, &e)?;
            let wt_dirty = matches!(wt, WtState::Modified { .. });
            if cached {
                if staged && wt_dirty {
                    problems.push(format!(
                        "'{p}' has staged content different from both the file and HEAD"
                    ));
                }
            } else if staged || wt_dirty {
                problems.push(format!("'{p}' has local modifications"));
            }
        }
        if !problems.is_empty() {
            return Err(Error::refused(format!(
                "refusing to remove (use -f to force, or --cached to keep the file):\n  {}",
                problems.join("\n  ")
            )));
        }
    }
    let mut journal = Journal::begin(repo, lock, "rm", "remove paths")?;
    if !cached {
        for p in targets.iter().chain(&untracked_conflicts) {
            if lstat_regular(root, p)?.is_some() {
                journal.capture([p.as_str()])?;
            }
        }
    }
    for p in &targets {
        index.entries.remove(p);
        if !cached {
            let fp = to_fs_path(root, p);
            if lstat_regular(root, p)?.is_some() {
                std::fs::remove_file(&fp).map_err(|e| Error::io(&fp, e))?;
            }
            if let Some(parent) = fp.parent() {
                prune_empty_dirs(parent, root);
            }
        }
    }
    for p in &untracked_conflicts {
        if !cached && lstat_regular(root, p)?.is_some() {
            let fp = to_fs_path(root, p);
            std::fs::remove_file(&fp).map_err(|e| Error::io(&fp, e))?;
            if let Some(parent) = fp.parent() {
                prune_empty_dirs(parent, root);
            }
        }
    }
    index.save()?;
    let mut v: Vec<String> = targets.into_iter().collect();
    v.extend(untracked_conflicts);
    mark_resolved(repo, &v)?;
    journal.finish()?;
    Ok(v)
}

// ---------------------------------------------------------------------------------------
// restore
// ---------------------------------------------------------------------------------------

/// `restore [--staged] <paths…>`. Returns the paths that were restored.
pub fn restore(
    repo: &Repository,
    lock: &RepoLock,
    pathspecs: &[String],
    staged: bool,
) -> Result<Vec<String>> {
    let journal = staged
        .then(|| Journal::begin(repo, lock, "restore", "unstage paths"))
        .transpose()?;
    let root = repo.root();
    let mut index = repo.load_index()?;
    let mut out = Vec::new();
    if staged {
        let head = repo.head_files()?;
        for spec in pathspecs {
            let mut paths: BTreeSet<String> = BTreeSet::new();
            paths.extend(head.keys().filter(|p| path_in(p, spec)).cloned());
            paths.extend(index.entries.keys().filter(|p| path_in(p, spec)).cloned());
            if paths.is_empty() {
                return Err(Error::refused(format!(
                    "pathspec '{spec}' did not match any file known to fullrepo"
                )));
            }
            for p in paths {
                let cur = index.entries.get(&p).map(|e| e.hash);
                match head.get(&p) {
                    Some(h) if cur != Some(*h) => {
                        index
                            .entries
                            .insert(p.clone(), IndexEntry::without_stat(*h));
                        out.push(p);
                    }
                    None if cur.is_some() => {
                        index.entries.remove(&p);
                        out.push(p);
                    }
                    _ => {}
                }
            }
        }
    } else {
        for spec in pathspecs {
            let paths: Vec<String> = index
                .entries
                .keys()
                .filter(|p| path_in(p, spec))
                .cloned()
                .collect();
            if paths.is_empty() {
                return Err(Error::refused(format!(
                    "pathspec '{spec}' did not match any file known to fullrepo"
                )));
            }
            for p in paths {
                let e = index.entries[&p];
                if !matches!(check_entry(root, &index, &p, &e)?, WtState::Clean { .. }) {
                    let st = write_blob_to_worktree(repo, &p, &e.hash)?;
                    index
                        .entries
                        .insert(p.clone(), IndexEntry::with_stat(e.hash, &st));
                    out.push(p);
                }
            }
        }
    }
    index.save()?;
    out.sort();
    out.dedup();
    if let Some(journal) = journal {
        journal.finish()?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// commit
// ---------------------------------------------------------------------------------------

/// Result of a commit.
#[derive(Debug, Clone)]
pub struct CommitOutcome {
    pub commit: Commit,
    pub branch: Option<String>,
    pub root_commit: bool,
    pub changes: usize,
}

/// Commit the index. Uses ONLY index content. Handles a resolved MERGE_STATE (creates a
/// merge commit) and detached HEAD (moves HEAD itself).
pub fn commit(
    repo: &Repository,
    lock: &RepoLock,
    message: Option<&str>,
    allow_empty: bool,
) -> Result<CommitOutcome> {
    recorded_commit(
        repo,
        lock,
        message,
        allow_empty,
        "commit",
        "record staged changes",
    )
}

pub fn commit_merge(repo: &Repository, lock: &RepoLock) -> Result<CommitOutcome> {
    recorded_commit(repo, lock, None, false, "merge", "continue merge")
}

fn recorded_commit(
    repo: &Repository,
    lock: &RepoLock,
    message: Option<&str>,
    allow_empty: bool,
    kind: &'static str,
    description: &str,
) -> Result<CommitOutcome> {
    let journal = Journal::begin(repo, lock, kind, description)?;
    let outcome = commit_inner(repo, lock, message, allow_empty, false)?
        .ok_or_else(|| Error::refused("nothing to commit"))?;
    journal.finish()?;
    Ok(outcome)
}

fn ensure_resolved(state: Option<&MergeState>) -> Result<()> {
    if let Some(s) = state {
        if !s.conflicts.is_empty() {
            return Err(Error::refused(format!(
                "cannot commit: unresolved merge conflicts in:\n  {}\nfix them and run 'fullrepo add <path>'",
                s.conflicts.join("\n  ")
            )));
        }
    }
    Ok(())
}

/// Stage paths and commit them as one journaled operation. An empty path list stages all.
pub fn save(
    repo: &Repository,
    lock: &RepoLock,
    message: &str,
    paths: &[String],
) -> Result<Option<CommitOutcome>> {
    if message.trim().is_empty() {
        return Err(Error::refused(
            "aborting commit due to empty commit message",
        ));
    }
    ensure_resolved(MergeState::load(repo)?.as_ref())?;
    let mut journal = Journal::begin(repo, lock, "save", "stage and commit changes")?;
    let head = repo.head_commit_id()?;
    let all = [String::new()];
    let result = add_inner(
        repo,
        if paths.is_empty() { &all } else { paths },
        false,
        &mut journal,
    )
    .and_then(|_| commit_inner(repo, lock, Some(message), false, true));
    match result {
        Ok(Some(outcome)) => {
            journal.finish()?;
            Ok(Some(outcome))
        }
        Ok(None) => Ok(None),
        Err(error) => {
            if repo.head_commit_id()? == head {
                journal.restore_index()?;
            }
            Err(error)
        }
    }
}

fn commit_inner(
    repo: &Repository,
    lock: &RepoLock,
    message: Option<&str>,
    allow_empty: bool,
    unchanged_ok: bool,
) -> Result<Option<CommitOutcome>> {
    let state = MergeState::load(repo)?;
    ensure_resolved(state.as_ref())?;
    let message = match (message, &state) {
        (Some(m), _) => m.to_string(),
        (None, Some(s)) => s.message.clone(),
        (None, None) => return Err(Error::refused("commit message required (-m)")),
    };
    if message.trim().is_empty() {
        return Err(Error::refused(
            "aborting commit due to empty commit message",
        ));
    }
    let parent = repo.head_commit_id()?;
    if let (Some(s), Some(p)) = (&state, &parent) {
        if s.ours != *p {
            return Err(Error::refused(
                "HEAD moved since the merge started; run 'merge --abort'",
            ));
        }
    }
    let index = repo.load_index()?;
    let files = index.file_map();
    let head_files = match &parent {
        Some(p) => repo.read_commit(p)?.files,
        None => FileMap::new(),
    };
    let staged = crate::status::diff_maps(&head_files, &files);
    let changes = staged.len();
    let access = EffectiveAccess::load(repo)?;
    let denied: Vec<_> = staged
        .iter()
        .filter(|(path, _)| access.access(path) == PathAccess::Read)
        .map(|(path, _)| path.as_str())
        .collect();
    if !denied.is_empty() {
        return Err(Error::refused(format!(
            "cannot commit changes to read-only paths:\n  {}",
            denied.join("\n  ")
        )));
    }
    if changes == 0 && state.is_none() && !allow_empty {
        if unchanged_ok {
            return Ok(None);
        }
        return Err(Error::refused(
            "nothing to commit (use 'fullrepo add' to stage changes, or --allow-empty)",
        ));
    }
    for (p, h) in &files {
        if head_files.get(p) != Some(h) && !repo.objects().has(h) {
            return Err(Error::corrupt(format!(
                "index refers to missing object {h} for '{p}'"
            )));
        }
    }
    let branch = repo.current_branch()?;
    let c = Commit::new(
        parent.clone(),
        state.as_ref().map(|s| s.theirs.clone()),
        message.clone(),
        now_timestamp(),
        branch.clone(),
        files,
    );
    repo.write_commit(&c)?;
    let first_line = message.lines().next().unwrap_or("").to_string();
    let (action, msg) = match (&state, &parent) {
        (Some(_), _) => ("commit", format!("(merge) {first_line}")),
        (None, None) => ("commit", format!("(initial) {first_line}")),
        (None, Some(_)) => ("commit", first_line),
    };
    repo.advance_head(lock, &c.id, action, &msg)?;
    if state.is_some() {
        MergeState::delete(repo)?;
    }
    Ok(Some(CommitOutcome {
        commit: c,
        branch,
        root_commit: parent.is_none(),
        changes,
    }))
}

// ---------------------------------------------------------------------------------------
// reset
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

/// `reset [--soft|--mixed|--hard] <rev>`. Returns the new HEAD commit id.
pub fn reset(repo: &Repository, lock: &RepoLock, rev: &str, mode: ResetMode) -> Result<String> {
    let target = crate::revision::resolve(repo, rev)?;
    let to = repo.read_commit(&target)?.files;
    let merging = MergeState::load(repo)?.is_some();
    if merging && mode == ResetMode::Soft {
        return Err(Error::refused(
            "cannot do a soft reset in the middle of a merge; use --mixed, --hard or 'merge --abort'",
        ));
    }
    let mut index = repo.load_index()?;
    let mut journal = Journal::begin(repo, lock, "reset", format!("{mode:?} reset to {rev}"))?;
    match mode {
        ResetMode::Soft => {}
        ResetMode::Mixed => {
            index.set_from_files(&to);
            index.save()?;
        }
        ResetMode::Hard => {
            let from = repo.head_files()?;
            switch_tree_recorded(repo, &mut index, &from, &to, true, Some(&mut journal))?;
        }
    }
    repo.advance_head(lock, &target, "reset", &format!("moving to {rev}"))?;
    if merging {
        MergeState::delete(repo)?;
    }
    journal.finish()?;
    Ok(target)
}

// ---------------------------------------------------------------------------------------
// branch
// ---------------------------------------------------------------------------------------

/// One branch in a listing.
#[derive(Debug, Clone)]
pub struct BranchInfo {
    pub name: String,
    pub tip: Option<String>,
    pub current: bool,
    pub remote: bool,
}

/// List local (and/or remote-tracking) branches.
pub fn list_branches(repo: &Repository, local: bool, remote: bool) -> Result<Vec<BranchInfo>> {
    let cur = repo.current_branch()?;
    let mut out = Vec::new();
    if local {
        for (name, tip) in repo.refs().list_branches()? {
            let current = cur.as_deref() == Some(name.as_str());
            if tip.is_none() && !current {
                continue;
            }
            out.push(BranchInfo {
                current,
                name,
                tip,
                remote: false,
            });
        }
    }
    if remote {
        for (name, tip) in repo.refs().list_remote_tracking()? {
            out.push(BranchInfo {
                name: format!("origin/{name}"),
                tip: Some(tip),
                current: false,
                remote: true,
            });
        }
    }
    Ok(out)
}

/// `branch <name> [<start>]`. Returns the start commit id.
pub fn create_branch(
    repo: &Repository,
    lock: &RepoLock,
    name: &str,
    start: Option<&str>,
) -> Result<String> {
    validate_branch_name(name)?;
    if repo.refs().branch_tip(name)?.is_some() {
        return Err(Error::refused(format!(
            "a branch named '{name}' already exists"
        )));
    }
    let id = crate::revision::resolve(repo, start.unwrap_or("HEAD"))?;
    repo.read_commit(&id)?;
    let journal = Journal::begin(repo, lock, "branch", format!("create {name}"))?;
    repo.refs().set_branch(name, Some(&id))?;
    repo.reflog().record_branch_only(
        name,
        None,
        &id,
        "branch",
        &format!("Created from {}", start.unwrap_or("HEAD")),
    )?;
    journal.finish()?;
    Ok(id)
}

/// `branch -d|-D <name>`. Returns the deleted tip.
pub fn delete_branch(
    repo: &Repository,
    lock: &RepoLock,
    name: &str,
    force: bool,
) -> Result<Option<String>> {
    let tip = repo
        .refs()
        .branch_tip(name)?
        .ok_or_else(|| Error::refused(format!("branch '{name}' not found")))?;
    if repo.current_branch()?.as_deref() == Some(name) {
        return Err(Error::refused(format!(
            "cannot delete branch '{name}': it is the current branch"
        )));
    }
    if !force {
        if let Some(t) = &tip {
            let merged = match repo.head_commit_id()? {
                Some(h) => Graph::new(repo).is_ancestor(t, &h)?,
                None => false,
            };
            if !merged {
                return Err(Error::refused(format!(
                    "the branch '{name}' is not fully merged into HEAD; use -D to delete it anyway"
                )));
            }
        }
    }
    let journal = Journal::begin(repo, lock, "branch", format!("delete {name}"))?;
    repo.refs().delete_branch(name)?;
    repo.reflog().delete_branch(name)?;
    journal.finish()?;
    Ok(tip)
}

/// `branch -m <old> <new>`.
pub fn rename_branch(repo: &Repository, lock: &RepoLock, old: &str, new: &str) -> Result<()> {
    validate_branch_name(new)?;
    let tip = repo
        .refs()
        .branch_tip(old)?
        .ok_or_else(|| Error::refused(format!("branch '{old}' not found")))?;
    if repo.refs().branch_tip(new)?.is_some() {
        return Err(Error::refused(format!(
            "a branch named '{new}' already exists"
        )));
    }
    let is_current = repo.current_branch()?.as_deref() == Some(old);
    let journal = Journal::begin(repo, lock, "branch", format!("rename {old} to {new}"))?;
    // Write the new ref first so a failure never loses the tip.
    repo.refs().set_branch(new, tip.as_deref())?;
    if is_current {
        repo.refs().set_head_branch(new)?;
    }
    repo.refs().delete_branch(old)?;
    repo.reflog().rename_branch(old, new)?;
    if let Some(t) = &tip {
        repo.reflog().record_branch_only(
            new,
            Some(t),
            t,
            "branch",
            &format!("renamed {old} to {new}"),
        )?;
    }
    journal.finish()?;
    Ok(())
}

/// Human description of HEAD for status headers.
pub fn head_description(repo: &Repository) -> Result<String> {
    Ok(match repo.head()? {
        Head::Branch(b) => format!("On branch {b}"),
        Head::Detached(id) => format!(
            "HEAD detached at {}",
            id.chars().take(12).collect::<String>()
        ),
    })
}

/// Helper for callers that need a fresh index (re-export for the network crate).
pub fn load_index(repo: &Repository) -> Result<Index> {
    repo.load_index()
}
