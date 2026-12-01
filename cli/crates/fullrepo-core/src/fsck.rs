//! Repository integrity check.

use crate::error::Result;
use crate::oid::ObjectId;
use crate::paths::validate_repo_path;
use crate::refs::Head;
use crate::repo::Repository;
use rayon::prelude::*;
use std::collections::{BTreeSet, HashSet, VecDeque};

/// Severity of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Default, Clone)]
pub struct FsckReport {
    pub findings: Vec<Finding>,
    pub commits_checked: usize,
    pub blobs_checked: usize,
}

impl FsckReport {
    pub fn has_errors(&self) -> bool {
        self.findings.iter().any(|f| f.severity == Severity::Error)
    }
    fn push(&mut self, severity: Severity, message: String) {
        self.findings.push(Finding { severity, message });
    }
}

/// Run all checks.
pub fn fsck(repo: &Repository) -> Result<FsckReport> {
    let mut r = FsckReport::default();
    let mut roots: Vec<(String, String)> = Vec::new();
    match repo.head() {
        Ok(Head::Detached(id)) => roots.push(("HEAD".into(), id)),
        Ok(Head::Branch(b)) => {
            if repo.refs().branch_tip(&b)?.is_none() {
                r.push(
                    Severity::Warning,
                    format!("HEAD points to branch '{b}' which does not exist"),
                );
            }
        }
        Err(e) => r.push(Severity::Error, format!("HEAD: {e}")),
    }
    match repo.refs().list_branches() {
        Ok(m) => {
            for (b, tip) in m {
                if let Some(t) = tip {
                    roots.push((format!("refs/heads/{b}"), t));
                }
            }
        }
        Err(e) => r.push(Severity::Error, format!("refs/heads: {e}")),
    }
    match repo.refs().list_remote_tracking() {
        Ok(m) => {
            for (b, t) in m {
                roots.push((format!("refs/remotes/origin/{b}"), t));
            }
        }
        Err(e) => r.push(Severity::Error, format!("refs/remotes: {e}")),
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for (name, id) in &roots {
        if !repo.has_commit(id) {
            r.push(
                Severity::Error,
                format!("{name} points to missing commit {id}"),
            );
        } else if seen.insert(id.clone()) {
            queue.push_back(id.clone());
        }
    }
    let mut blobs: BTreeSet<ObjectId> = BTreeSet::new();
    while let Some(id) = queue.pop_front() {
        r.commits_checked += 1;
        let c = match repo.read_commit(&id) {
            Ok(c) => c,
            Err(e) => {
                r.push(Severity::Error, format!("commit {id}: {e}"));
                continue;
            }
        };
        if !c.has_canonical_id() {
            r.push(
                Severity::Info,
                format!("commit {id} has a non-canonical id"),
            );
        }
        for p in c.files.keys() {
            if let Err(e) = validate_repo_path(p) {
                r.push(Severity::Error, format!("commit {id}: {e}"));
            }
        }
        blobs.extend(c.files.values().copied());
        for p in c.parents() {
            if !repo.has_commit(p) {
                r.push(
                    Severity::Error,
                    format!("commit {id} references missing parent {p}"),
                );
            } else if seen.insert(p.to_string()) {
                queue.push_back(p.to_string());
            }
        }
    }

    match repo.load_index() {
        Ok(idx) => blobs.extend(idx.entries.values().map(|e| e.hash)),
        Err(e) => r.push(Severity::Error, format!("index: {e}")),
    }

    let objects = repo.objects();
    let blob_list: Vec<ObjectId> = blobs.into_iter().collect();
    r.blobs_checked = blob_list.len();
    let bad: Vec<String> = blob_list
        .par_iter()
        .filter_map(|h| {
            if !objects.has(h) {
                return Some(format!("missing blob {h}"));
            }
            match objects.verify(h) {
                Ok(true) => None,
                Ok(false) => Some(format!("blob {h} is corrupted (hash mismatch)")),
                Err(e) => Some(format!("blob {h}: {e}")),
            }
        })
        .collect();
    for b in bad {
        r.push(Severity::Error, b);
    }

    // Dangling commits mentioned in the reflog.
    let mut dangling: BTreeSet<String> = BTreeSet::new();
    for e in repo.reflog().all_entries()? {
        for id in std::iter::once(&e.new).chain(e.old.iter()) {
            if !seen.contains(id) && repo.has_commit(id) {
                dangling.insert(id.clone());
            }
        }
    }
    for d in dangling {
        r.push(
            Severity::Info,
            format!("dangling commit {d} (only in reflog)"),
        );
    }
    Ok(r)
}
