//! History walking for `log`.

use crate::commit::Commit;
use crate::error::Result;
use crate::paths::path_in;
use crate::repo::Repository;
use std::collections::{BinaryHeap, HashSet};

/// Options for [`walk`].
#[derive(Debug, Clone, Default)]
pub struct LogOptions {
    pub max: Option<usize>,
    /// Only commits where some file under this path differs from the first parent.
    pub path: Option<String>,
}

/// Walk history from `starts` over both parents, newest first by timestamp, each commit
/// once. A commit is only emitted after all of its already-seen children (parents enter
/// the queue when a child is popped).
pub fn walk(repo: &Repository, starts: &[String], opts: &LogOptions) -> Result<Vec<Commit>> {
    let mut heap: BinaryHeap<(i64, String)> = BinaryHeap::new();
    let mut seen: HashSet<String> = HashSet::new();
    for s in starts {
        if seen.insert(s.clone()) {
            let c = repo.read_commit(s)?;
            heap.push((c.time_millis(), s.clone()));
        }
    }
    let mut out = Vec::new();
    while let Some((_, id)) = heap.pop() {
        let c = repo.read_commit(&id)?;
        for p in c.parents() {
            if seen.insert(p.to_string()) {
                let pc = repo.read_commit(p)?;
                heap.push((pc.time_millis(), p.to_string()));
            }
        }
        let include = match &opts.path {
            None => true,
            Some(path) => touches(repo, &c, path)?,
        };
        if include {
            out.push(c);
            if opts.max.is_some_and(|m| out.len() >= m) {
                break;
            }
        }
    }
    Ok(out)
}

fn touches(repo: &Repository, c: &Commit, path: &str) -> Result<bool> {
    let parent_files = match &c.parent {
        Some(p) => repo.read_commit(p)?.files,
        None => Default::default(),
    };
    let mine = c.files.iter().filter(|(p, _)| path_in(p, path));
    for (p, h) in mine {
        if parent_files.get(p) != Some(h) {
            return Ok(true);
        }
    }
    Ok(parent_files
        .keys()
        .any(|p| path_in(p, path) && !c.files.contains_key(p)))
}
