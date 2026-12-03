//! `merge` (DESIGN §5): base selection, fast-forward, per-file three-way rules,
//! MERGE_STATE, `--continue`, `--abort`.

use crate::checkout::{switch_tree_recorded, write_worktree_file, SwitchReport};
use crate::commit::FileMap;
use crate::error::{Error, Result};
use crate::graph::Graph;
use crate::index::IndexEntry;
use crate::line_merge::{is_binary, merge_labeled};
use crate::lock::RepoLock;
use crate::oid::ObjectId;
use crate::oplog::Journal;
use crate::paths::{to_fs_path, validate_repo_path};
use crate::refs::Head;
use crate::repo::Repository;
use crate::status::status_with_index;
use crate::worktree::{lstat_regular, worktree_hash};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// `.fullrepo/MERGE_STATE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeState {
    pub ours: String,
    pub theirs: String,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub theirs_label: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub orig_head: Option<String>,
}

impl MergeState {
    /// Load MERGE_STATE if a merge is in progress.
    pub fn load(repo: &Repository) -> Result<Option<Self>> {
        let p = repo.merge_state_path();
        match crate::fsutil::read_optional(&p)? {
            None => Ok(None),
            Some(d) => {
                let s: MergeState = serde_json::from_slice(&d)
                    .map_err(|e| Error::corrupt(format!("cannot parse MERGE_STATE: {e}")))?;
                for c in &s.conflicts {
                    validate_repo_path(c)?;
                }
                Ok(Some(s))
            }
        }
    }

    pub fn save(&self, repo: &Repository) -> Result<()> {
        let data = serde_json::to_vec_pretty(self).expect("serialize merge state");
        crate::fsutil::atomic_write(&repo.merge_state_path(), &data)
    }

    pub fn delete(repo: &Repository) -> Result<()> {
        let p = repo.merge_state_path();
        match std::fs::remove_file(&p) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io(&p, e)),
        }
    }
}

/// Kind of a per-file conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    /// Both modified, line merge failed (markers in the file).
    Content,
    /// Both added different content (markers in the file).
    AddAdd,
    /// We deleted, they modified (their version is in the work tree).
    DeletedByUs,
    /// They deleted, we modified (our version stays).
    DeletedByThem,
    /// Binary: ours kept, theirs written to `<path>~theirs`.
    Binary,
}

#[derive(Debug, Clone)]
pub struct Conflict {
    pub path: String,
    pub kind: ConflictKind,
}

/// Result of [`merge`].
#[derive(Debug, Clone)]
pub enum MergeOutcome {
    UpToDate,
    FastForward {
        from: Option<String>,
        to: String,
        report: SwitchReport,
    },
    Merged {
        commit: String,
        base: String,
        changed: usize,
        warnings: Vec<String>,
    },
    Conflicts {
        conflicts: Vec<Conflict>,
        base: String,
        warnings: Vec<String>,
    },
}

/// Message used when histories are unrelated.
pub fn unrelated_message(ours: &str, theirs: &str) -> String {
    let short = |s: &str| s.chars().take(12).collect::<String>();
    format!(
        "Ortaq əcdad yoxdur: lokal ({}) və uzaq ({}) tarixçələr ayrıdır. Birləşdirmə işlək ağacı \
pozardı. Təmiz nüsxə üçün `fullrepo clone`, uzaq başlıqdan davam etmək üçün \
`fullrepo reset --hard origin/<branch>` işlədin.",
        short(ours),
        short(theirs)
    )
}

enum Resolved {
    /// Clean result: blob (or deletion).
    Clean(Option<ObjectId>),
    /// Clean content merge result that must be stored.
    CleanContent(Vec<u8>),
    Conflict {
        kind: ConflictKind,
        /// What to put in the work tree (None = leave as is).
        worktree: Option<Vec<u8>>,
        /// For binary conflicts: theirs blob → `<path>~theirs`.
        theirs_copy: Option<ObjectId>,
    },
}

/// Merge commit `theirs` (already resolved to a commit id) into HEAD. `label` names it in
/// messages and conflict markers (e.g. the branch name or `origin/main`).
pub fn merge(
    repo: &Repository,
    lock: &RepoLock,
    theirs: &str,
    label: &str,
) -> Result<MergeOutcome> {
    recorded_merge(repo, lock, theirs, label, "merge")
}

/// Apply the local merge part of a pull.
pub fn merge_for_pull(
    repo: &Repository,
    lock: &RepoLock,
    theirs: &str,
    label: &str,
) -> Result<MergeOutcome> {
    recorded_merge(repo, lock, theirs, label, "pull")
}

fn recorded_merge(
    repo: &Repository,
    lock: &RepoLock,
    theirs: &str,
    label: &str,
    kind: &'static str,
) -> Result<MergeOutcome> {
    let mut journal = Journal::begin(repo, lock, kind, format!("merge {label}"))?;
    let outcome = merge_inner(repo, lock, theirs, label, &mut journal)?;
    if !matches!(outcome, MergeOutcome::UpToDate) {
        journal.finish()?;
    }
    Ok(outcome)
}

fn merge_inner(
    repo: &Repository,
    lock: &RepoLock,
    theirs: &str,
    label: &str,
    journal: &mut Journal<'_>,
) -> Result<MergeOutcome> {
    if MergeState::load(repo)?.is_some() {
        return Err(Error::refused(
            "a merge is already in progress; use 'merge --continue' or 'merge --abort'",
        ));
    }
    let theirs_commit = repo.read_commit(theirs)?;
    let head = repo.head()?;
    let ours = repo.head_commit_id()?;
    let mut index = repo.load_index()?;

    // Local changes the merge does not touch stay as they are (like git). Fast-forwards are
    // checked per path by `switch_tree`; the three-way path below refuses staged changes
    // (they would leak into the merge commit) and work-tree edits on paths it writes.
    let (st, _) = status_with_index(repo, &index, false)?;
    let mut dirty: BTreeSet<String> = st
        .staged
        .iter()
        .chain(st.unstaged.iter())
        .map(|(p, _)| p.clone())
        .collect();
    let refuse_dirty = |paths: &BTreeSet<String>| {
        Error::refused(format!(
            "your local changes would be overwritten by merge; commit or restore them first:\n  {}",
            paths.iter().cloned().collect::<Vec<_>>().join("\n  ")
        ))
    };

    let Some(ours) = ours else {
        // Unborn branch: adopt theirs.
        let report = switch_tree_recorded(
            repo,
            &mut index,
            &FileMap::new(),
            &theirs_commit.files,
            false,
            Some(journal),
        )?;
        repo.advance_head(lock, theirs, "merge", &format!("{label}: Fast-forward"))?;
        return Ok(MergeOutcome::FastForward {
            from: None,
            to: theirs.to_string(),
            report,
        });
    };

    let mut g = Graph::new(repo);
    if ours == theirs || g.is_ancestor(theirs, &ours)? {
        return Ok(MergeOutcome::UpToDate);
    }
    if g.is_ancestor(&ours, theirs)? {
        let from = repo.read_commit(&ours)?.files;
        let report = switch_tree_recorded(
            repo,
            &mut index,
            &from,
            &theirs_commit.files,
            false,
            Some(journal),
        )?;
        repo.advance_head(lock, theirs, "merge", &format!("{label}: Fast-forward"))?;
        return Ok(MergeOutcome::FastForward {
            from: Some(ours),
            to: theirs.to_string(),
            report,
        });
    }
    let bases = g.merge_bases(&ours, theirs)?;
    let Some(base) = bases.first().cloned() else {
        return Err(Error::refused(unrelated_message(&ours, theirs)));
    };
    let mut warnings = Vec::new();
    if bases.len() > 1 {
        warnings.push(format!(
            "warning: {} merge bases found (criss-cross merge); using the newest, {}",
            bases.len(),
            base.chars().take(12).collect::<String>()
        ));
    }

    if !st.staged.is_empty() {
        return Err(refuse_dirty(&dirty));
    }

    let base_files = repo.read_commit(&base)?.files;
    let ours_files = repo.read_commit(&ours)?.files;
    let theirs_files = &theirs_commit.files;
    for p in theirs_files.keys() {
        validate_repo_path(p)?;
    }

    let mut all: BTreeSet<&String> = BTreeSet::new();
    all.extend(base_files.keys());
    all.extend(ours_files.keys());
    all.extend(theirs_files.keys());

    let mut results: Vec<(String, Resolved)> = Vec::new();
    for p in all {
        let b = base_files.get(p);
        let o = ours_files.get(p);
        let t = theirs_files.get(p);
        let r = resolve_file(repo, b, o, t, label)?;
        results.push((p.clone(), r));
    }

    // ---- Safety pre-check (nothing has been modified yet) ----
    // A conflicted merge can only be undone by `merge --abort`, which resets every tracked
    // file: with local edits around it would destroy them, so such a merge is refused.
    let conflicted = results
        .iter()
        .any(|(_, r)| matches!(r, Resolved::Conflict { .. }));
    let touched: BTreeSet<String> = results
        .iter()
        .filter(|(p, r)| match r {
            Resolved::Clean(Some(h)) => ours_files.get(p) != Some(h),
            Resolved::Clean(None) => ours_files.contains_key(p),
            Resolved::CleanContent(_) | Resolved::Conflict { .. } => true,
        })
        .map(|(p, _)| p.clone())
        .collect();
    if !conflicted {
        dirty.retain(|p| touched.contains(p));
    }
    if !dirty.is_empty() {
        return Err(refuse_dirty(&dirty));
    }
    let root = repo.root();
    let mut problems = Vec::new();
    for (p, r) in &results {
        let ours_has = ours_files.contains_key(p);
        let writes = match r {
            Resolved::Clean(Some(h)) => (ours_files.get(p) != Some(h)).then_some(Some(*h)),
            Resolved::CleanContent(_) => Some(None),
            Resolved::Conflict { worktree, .. } => worktree.as_ref().map(|_| None),
            Resolved::Clean(None) => None,
        };
        if writes.is_some() {
            if let Err(e) = crate::paths::check_no_symlink_ancestors(root, p) {
                problems.push(e.to_string());
            }
            if !ours_has {
                if let Some(w) = worktree_hash(root, p)? {
                    if writes != Some(Some(w)) {
                        problems.push(format!(
                            "untracked working tree file '{p}' would be overwritten by merge"
                        ));
                    }
                } else if to_fs_path(root, p).is_dir() {
                    problems.push(format!("directory '{p}' is in the way of a merged file"));
                }
            }
        }
        if let Resolved::Conflict {
            theirs_copy: Some(_),
            ..
        } = r
        {
            let side = format!("{p}~theirs");
            validate_repo_path(&side)?;
            if std::fs::symlink_metadata(to_fs_path(root, &side)).is_ok() {
                problems.push(format!(
                    "'{side}' exists; it is needed for the binary conflict copy"
                ));
            }
        }
    }
    if !problems.is_empty() {
        return Err(Error::refused(format!(
            "merge aborted before changing anything:\n  {}",
            problems.join("\n  ")
        )));
    }
    for (_, r) in &results {
        if let Resolved::Clean(Some(h)) = r {
            if !repo.objects().has(h) {
                return Err(Error::corrupt(format!("missing object {h}")));
            }
        }
    }

    journal.capture(touched.iter().map(String::as_str))?;
    for (path, result) in &results {
        if matches!(
            result,
            Resolved::Conflict {
                theirs_copy: Some(_),
                ..
            }
        ) {
            journal.capture([format!("{path}~theirs").as_str()])?;
        }
    }

    // ---- Apply ----
    let mut merged_files: FileMap = FileMap::new();
    let mut conflicts: Vec<Conflict> = Vec::new();
    let mut changed = 0usize;
    for (p, r) in results {
        match r {
            Resolved::Clean(None) => {
                if ours_files.contains_key(&p) {
                    let fp = to_fs_path(root, &p);
                    if lstat_regular(root, &p)?.is_some() {
                        std::fs::remove_file(&fp).map_err(|e| Error::io(&fp, e))?;
                    }
                    if let Some(parent) = fp.parent() {
                        crate::fsutil::prune_empty_dirs(parent, root);
                    }
                    index.entries.remove(&p);
                    changed += 1;
                }
            }
            Resolved::Clean(Some(h)) => {
                if ours_files.get(&p) != Some(&h) {
                    let st = crate::checkout::write_blob_to_worktree(repo, &p, &h)?;
                    index
                        .entries
                        .insert(p.clone(), IndexEntry::with_stat(h, &st));
                    changed += 1;
                }
                merged_files.insert(p, h);
            }
            Resolved::CleanContent(data) => {
                let h = repo.objects().store_bytes(&data)?;
                let st = write_worktree_file(repo, &p, &data)?;
                index
                    .entries
                    .insert(p.clone(), IndexEntry::with_stat(h, &st));
                merged_files.insert(p, h);
                changed += 1;
            }
            Resolved::Conflict {
                kind,
                worktree,
                theirs_copy,
            } => {
                if let Some(data) = worktree {
                    write_worktree_file(repo, &p, &data)?;
                }
                if let Some(h) = theirs_copy {
                    let data = repo.objects().read(&h)?;
                    write_worktree_file(repo, &format!("{p}~theirs"), &data)?;
                }
                // index keeps ours for conflicted paths
                if let Some(h) = ours_files.get(&p) {
                    merged_files.insert(p.clone(), *h);
                }
                conflicts.push(Conflict { path: p, kind });
            }
        }
    }
    index.save()?;

    let current = match &head {
        Head::Branch(b) => b.clone(),
        Head::Detached(_) => "HEAD".to_string(),
    };
    let message = format!("Merge branch '{label}' into {current}");
    if conflicts.is_empty() {
        let c = crate::commit::Commit::new(
            Some(ours.clone()),
            Some(theirs.to_string()),
            message,
            crate::commit::now_timestamp(),
            repo.current_branch()?,
            merged_files,
        );
        repo.write_commit(&c)?;
        repo.advance_head(
            lock,
            &c.id,
            "merge",
            &format!("{label}: Merge made by the 'three-way' strategy."),
        )?;
        Ok(MergeOutcome::Merged {
            commit: c.id,
            base,
            changed,
            warnings,
        })
    } else {
        let state = MergeState {
            ours: ours.clone(),
            theirs: theirs.to_string(),
            base: Some(base.clone()),
            theirs_label: label.to_string(),
            message,
            conflicts: conflicts.iter().map(|c| c.path.clone()).collect(),
            orig_head: Some(ours),
        };
        state.save(repo)?;
        Ok(MergeOutcome::Conflicts {
            conflicts,
            base,
            warnings,
        })
    }
}

fn resolve_file(
    repo: &Repository,
    b: Option<&ObjectId>,
    o: Option<&ObjectId>,
    t: Option<&ObjectId>,
    label: &str,
) -> Result<Resolved> {
    if o == t {
        return Ok(Resolved::Clean(o.copied()));
    }
    if b == o {
        return Ok(Resolved::Clean(t.copied())); // only theirs changed (incl. delete/add)
    }
    if b == t {
        return Ok(Resolved::Clean(o.copied())); // only ours changed
    }
    // Both changed differently.
    match (o, t) {
        (None, Some(t)) => Ok(Resolved::Conflict {
            kind: ConflictKind::DeletedByUs,
            worktree: Some(repo.objects().read(t)?),
            theirs_copy: None,
        }),
        (Some(_), None) => Ok(Resolved::Conflict {
            kind: ConflictKind::DeletedByThem,
            worktree: None,
            theirs_copy: None,
        }),
        (Some(o), Some(t)) => {
            let base_bytes = match b {
                Some(b) => repo.objects().read(b)?,
                None => Vec::new(),
            };
            let ob = repo.objects().read(o)?;
            let tb = repo.objects().read(t)?;
            if is_binary(&base_bytes) || is_binary(&ob) || is_binary(&tb) {
                return Ok(Resolved::Conflict {
                    kind: ConflictKind::Binary,
                    worktree: None,
                    theirs_copy: Some(*t),
                });
            }
            let r = merge_labeled(&base_bytes, &ob, &tb, "HEAD", label);
            match (r.has_conflict, r.content) {
                (false, Some(c)) => Ok(Resolved::CleanContent(c)),
                (true, Some(c)) => Ok(Resolved::Conflict {
                    kind: if b.is_none() {
                        ConflictKind::AddAdd
                    } else {
                        ConflictKind::Content
                    },
                    worktree: Some(c),
                    theirs_copy: None,
                }),
                (_, None) => Ok(Resolved::Conflict {
                    kind: ConflictKind::Binary,
                    worktree: None,
                    theirs_copy: Some(*t),
                }),
            }
        }
        (None, None) => Ok(Resolved::Clean(None)),
    }
}

/// `merge --abort`: restore work tree and index to `ours` exactly, delete MERGE_STATE.
pub fn abort(repo: &Repository, lock: &RepoLock) -> Result<String> {
    let state = MergeState::load(repo)?
        .ok_or_else(|| Error::refused("there is no merge to abort (MERGE_STATE missing)"))?;
    let ours = repo.read_commit(&state.ours)?.files;
    let root = repo.root();
    let mut journal = Journal::begin(repo, lock, "merge", "abort merge")?;
    for c in &state.conflicts {
        let side = format!("{c}~theirs");
        if validate_repo_path(&side).is_ok() && lstat_regular(root, &side)?.is_some() {
            journal.capture([side.as_str()])?;
        }
        if !ours.contains_key(c) && lstat_regular(root, c)?.is_some() {
            journal.capture([c.as_str()])?;
        }
    }
    // Files the merge wrote outside the index: conflict copies and their-side versions.
    for c in &state.conflicts {
        let side = format!("{c}~theirs");
        if validate_repo_path(&side).is_ok() && lstat_regular(root, &side)?.is_some() {
            let fp = to_fs_path(root, &side);
            std::fs::remove_file(&fp).map_err(|e| Error::io(&fp, e))?;
        }
        if !ours.contains_key(c) && lstat_regular(root, c)?.is_some() {
            let fp = to_fs_path(root, c);
            std::fs::remove_file(&fp).map_err(|e| Error::io(&fp, e))?;
            if let Some(parent) = fp.parent() {
                crate::fsutil::prune_empty_dirs(parent, root);
            }
        }
    }
    let mut index = repo.load_index()?;
    switch_tree_recorded(repo, &mut index, &ours, &ours, true, Some(&mut journal))?;
    MergeState::delete(repo)?;
    journal.finish()?;
    Ok(state.ours)
}

/// Mark paths as resolved (called by `add` / `rm`).
pub fn mark_resolved(repo: &Repository, paths: &[String]) -> Result<Vec<String>> {
    let Some(mut st) = MergeState::load(repo)? else {
        return Ok(Vec::new());
    };
    let before = st.conflicts.clone();
    st.conflicts.retain(|c| !paths.contains(c));
    let resolved: Vec<String> = before
        .into_iter()
        .filter(|c| !st.conflicts.contains(c))
        .collect();
    if !resolved.is_empty() {
        st.save(repo)?;
    }
    Ok(resolved)
}
