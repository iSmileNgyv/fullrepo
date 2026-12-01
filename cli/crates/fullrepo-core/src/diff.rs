//! Unified diffs (3 lines of context) between index/HEAD/work tree.

use crate::error::Result;
use crate::line_merge::is_binary;
use crate::paths::{path_in, to_fs_path};
use crate::repo::Repository;
use crate::status::worktree_states;
use crate::worktree::WtState;
use similar::TextDiff;

/// Render a unified diff between two byte strings for `path`. `None` side = absent file.
pub fn unified(path: &str, old: Option<&[u8]>, new: Option<&[u8]>) -> String {
    let mut out = format!("diff --fullrepo a/{path} b/{path}\n");
    match (old, new) {
        (None, Some(_)) => out.push_str("new file\n"),
        (Some(_), None) => out.push_str("deleted file\n"),
        _ => {}
    }
    let o = old.unwrap_or(&[]);
    let n = new.unwrap_or(&[]);
    if is_binary(o) || is_binary(n) {
        out.push_str(&format!("Binary files differ: {path}\n"));
        return out;
    }
    let os = String::from_utf8_lossy(o);
    let ns = String::from_utf8_lossy(n);
    let a = if old.is_some() {
        format!("a/{path}")
    } else {
        "/dev/null".to_string()
    };
    let b = if new.is_some() {
        format!("b/{path}")
    } else {
        "/dev/null".to_string()
    };
    let d = TextDiff::from_lines(os.as_ref(), ns.as_ref());
    let body = d
        .unified_diff()
        .context_radius(3)
        .missing_newline_hint(true)
        .header(&a, &b)
        .to_string();
    out.push_str(&body);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn matches(path: &str, specs: &[String]) -> bool {
    specs.is_empty() || specs.iter().any(|s| path_in(path, s))
}

/// Work tree vs index.
pub fn diff_worktree(repo: &Repository, specs: &[String]) -> Result<Vec<String>> {
    let index = repo.load_index()?;
    let states = worktree_states(repo, &index)?;
    let mut out = Vec::new();
    for (p, st) in states {
        if !matches(&p, specs) {
            continue;
        }
        let e = index.entries[&p];
        match st {
            WtState::Clean { .. } => {}
            WtState::Modified { .. } => {
                let old = repo.objects().read(&e.hash)?;
                let fp = to_fs_path(repo.root(), &p);
                let new = std::fs::read(&fp).map_err(|er| crate::Error::io(&fp, er))?;
                out.push(unified(&p, Some(&old), Some(&new)));
            }
            WtState::Deleted => {
                let old = repo.objects().read(&e.hash)?;
                out.push(unified(&p, Some(&old), None));
            }
        }
    }
    Ok(out)
}

/// Index vs HEAD (`--staged`).
pub fn diff_staged(repo: &Repository, specs: &[String]) -> Result<Vec<String>> {
    let index = repo.load_index()?;
    let head = repo.head_files()?;
    let idx = index.file_map();
    let mut out = Vec::new();
    for (p, _) in crate::status::diff_maps(&head, &idx) {
        if !matches(&p, specs) {
            continue;
        }
        let old = head.get(&p).map(|h| repo.objects().read(h)).transpose()?;
        let new = idx.get(&p).map(|h| repo.objects().read(h)).transpose()?;
        out.push(unified(&p, old.as_deref(), new.as_deref()));
    }
    Ok(out)
}

/// Commit vs commit (used by `log -p`-like callers).
pub fn diff_commits(repo: &Repository, a: &str, b: &str) -> Result<Vec<String>> {
    let fa = repo.read_commit(a)?.files;
    let fb = repo.read_commit(b)?.files;
    let mut out = Vec::new();
    for (p, _) in crate::status::diff_maps(&fa, &fb) {
        let old = fa.get(&p).map(|h| repo.objects().read(h)).transpose()?;
        let new = fb.get(&p).map(|h| repo.objects().read(h)).transpose()?;
        out.push(unified(&p, old.as_deref(), new.as_deref()));
    }
    Ok(out)
}

/// Per-file change of a commit (for `log --stat`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    pub path: String,
    pub change: crate::status::Change,
    /// `Some((old_len, new_len))` for binary files (no line counts).
    pub binary: Option<(u64, u64)>,
    pub insertions: usize,
    pub deletions: usize,
}

/// Count inserted/deleted lines between two texts.
pub fn line_counts(old: &[u8], new: &[u8]) -> (usize, usize) {
    let os = String::from_utf8_lossy(old);
    let ns = String::from_utf8_lossy(new);
    let d = TextDiff::from_lines(os.as_ref(), ns.as_ref());
    let (mut ins, mut del) = (0, 0);
    for c in d.iter_all_changes() {
        match c.tag() {
            similar::ChangeTag::Insert => ins += 1,
            similar::ChangeTag::Delete => del += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    (ins, del)
}

/// Files changed by `c` relative to its first parent (root commit: relative to empty),
/// sorted by path. With `path`, only files under it.
pub fn commit_stat(
    repo: &Repository,
    c: &crate::commit::Commit,
    path: Option<&str>,
) -> Result<Vec<FileStat>> {
    let parent = match &c.parent {
        Some(p) => repo.read_commit(p)?.files,
        None => Default::default(),
    };
    let mut changes = crate::status::diff_maps(&parent, &c.files);
    changes.retain(|(p, _)| path.is_none_or(|f| path_in(p, f)));
    changes.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Vec::with_capacity(changes.len());
    for (p, change) in changes {
        let old = parent.get(&p).map(|h| repo.objects().read(h)).transpose()?;
        let new = c
            .files
            .get(&p)
            .map(|h| repo.objects().read(h))
            .transpose()?;
        let o = old.as_deref().unwrap_or(&[]);
        let n = new.as_deref().unwrap_or(&[]);
        let (binary, insertions, deletions) = if is_binary(o) || is_binary(n) {
            (Some((o.len() as u64, n.len() as u64)), 0, 0)
        } else {
            let (i, d) = line_counts(o, n);
            (None, i, d)
        };
        out.push(FileStat {
            path: p,
            change,
            binary,
            insertions,
            deletions,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders() {
        let d = unified("f.txt", Some(b"a\nb\nc\n"), Some(b"a\nB\nc\n"));
        assert!(d.contains("--- a/f.txt"), "{d}");
        assert!(d.contains("+++ b/f.txt"));
        assert!(d.contains("-b\n+B\n"));
        let d = unified("x.bin", Some(b"\0a"), Some(b"\0b"));
        assert!(d.contains("Binary files differ"));
        let d = unified("n", None, Some(b"x\n"));
        assert!(d.contains("--- /dev/null"));
    }

    #[test]
    fn counts_lines() {
        assert_eq!(line_counts(b"a\nb\nc\n", b"a\nB\nc\nd\n"), (2, 1));
        assert_eq!(line_counts(b"", b"x\ny\n"), (2, 0));
        assert_eq!(line_counts(b"x\n", b""), (0, 1));
        assert_eq!(line_counts(b"same", b"same"), (0, 0));
    }
}
