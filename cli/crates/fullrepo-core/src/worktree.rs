//! Work-tree access: ignore rules (§2.9), parallel scanning, stat-cached change detection.

use crate::error::{Error, Result};
use crate::fsutil::StatData;
use crate::index::{Index, IndexEntry};
use crate::objects::hash_file;
use crate::oid::ObjectId;
use crate::paths::to_fs_path;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{WalkBuilder, WalkState};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const IGNORE_FILE: &str = ".fullrepoignore";

fn is_reserved_name(n: &OsStr) -> bool {
    n.eq_ignore_ascii_case(".fullrepo") || n.eq_ignore_ascii_case(".git")
}

/// Answers "is this repo-relative path ignored?" with full gitignore semantics, including
/// nested `.fullrepoignore` files and ignored parent directories.
pub struct IgnoreMatcher {
    root: PathBuf,
    cache: Mutex<HashMap<String, Option<std::sync::Arc<Gitignore>>>>,
}

impl IgnoreMatcher {
    pub fn new(root: &Path) -> Self {
        IgnoreMatcher {
            root: root.to_path_buf(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn matcher_for(&self, dir_rel: &str) -> Option<std::sync::Arc<Gitignore>> {
        if let Some(m) = self.cache.lock().ok()?.get(dir_rel) {
            return m.clone();
        }
        let dir = if dir_rel.is_empty() {
            self.root.clone()
        } else {
            to_fs_path(&self.root, dir_rel)
        };
        let file = dir.join(IGNORE_FILE);
        let m = if file.is_file() {
            let mut b = GitignoreBuilder::new(&dir);
            let _ = b.add(&file);
            b.build().ok().map(std::sync::Arc::new)
        } else {
            None
        };
        if let Ok(mut c) = self.cache.lock() {
            c.insert(dir_rel.to_string(), m.clone());
        }
        m
    }

    /// Decide for one path, ignoring the state of its parents.
    fn matches_self(&self, rel: &str, is_dir: bool) -> bool {
        let abs = to_fs_path(&self.root, rel);
        // Deepest .fullrepoignore first; first decisive match wins.
        let comps: Vec<&str> = rel.split('/').collect();
        for depth in (0..comps.len()).rev() {
            let dir_rel = comps[..depth].join("/");
            if let Some(m) = self.matcher_for(&dir_rel) {
                let r = m.matched(&abs, is_dir);
                if r.is_ignore() {
                    return true;
                }
                if r.is_whitelist() {
                    return false;
                }
            }
        }
        false
    }

    /// Is `rel` ignored (itself or because an ancestor directory is ignored)?
    pub fn is_ignored(&self, rel: &str, is_dir: bool) -> bool {
        let comps: Vec<&str> = rel.split('/').collect();
        if comps.iter().any(|c| is_reserved_name(OsStr::new(c))) {
            return true;
        }
        for i in 1..comps.len() {
            if self.matches_self(&comps[..i].join("/"), true) {
                return true;
            }
        }
        self.matches_self(rel, is_dir)
    }
}

/// One regular file found by the scanner.
#[derive(Debug, Clone)]
pub struct WalkedFile {
    pub rel: String,
    pub stat: Option<StatData>,
}

/// Result of a work-tree scan.
#[derive(Debug, Default)]
pub struct Scan {
    /// Regular, non-ignored files, sorted by path.
    pub files: Vec<WalkedFile>,
    /// Non-regular entries (symlinks, sockets, …) that are not ignored.
    pub special: Vec<String>,
    /// Names that are not valid UTF-8 (skipped).
    pub non_utf8: Vec<PathBuf>,
}

/// Walk `root/<prefix>` in parallel, pruning ignored directories, `.fullrepo`, `.git` and nested
/// repositories. If `with_stat`, collect lstat data for every file.
pub fn scan(root: &Path, prefix: &str, with_stat: bool) -> Result<Scan> {
    let start = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        to_fs_path(root, prefix)
    };
    let out = Mutex::new(Scan::default());
    let first_err: Mutex<Option<Error>> = Mutex::new(None);
    if !start.is_dir() {
        return Ok(Scan::default());
    }
    // When starting below the root, parent .fullrepoignore files still apply: if the start
    // directory itself is ignored, nothing below is reported.
    if !prefix.is_empty() && IgnoreMatcher::new(root).is_ignored(prefix, true) {
        return Ok(Scan::default());
    }
    let mut b = WalkBuilder::new(&start);
    b.hidden(false)
        .parents(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .follow_links(false)
        .add_custom_ignore_filename(IGNORE_FILE)
        .threads(
            std::thread::available_parallelism()
                .map(|n| n.get().min(12))
                .unwrap_or(4),
        );
    b.filter_entry(move |e| {
        if is_reserved_name(e.file_name()) {
            return false;
        }
        if e.depth() > 0
            && e.file_type().is_some_and(|ft| ft.is_dir())
            && e.path().join(".fullrepo").is_dir()
        {
            return false; // nested repository
        }
        true
    });
    // Rules from .fullrepoignore files *above* the start directory.
    let outer = if prefix.is_empty() {
        None
    } else {
        Some(IgnoreMatcher::new(root))
    };
    b.build_parallel().run(|| {
        let out = &out;
        let first_err = &first_err;
        let outer = &outer;
        Box::new(move |res| {
            let entry = match res {
                Ok(e) => e,
                Err(err) => {
                    // Unreadable directory etc.: surface it, never silently skip.
                    if let Ok(mut g) = first_err.lock() {
                        if g.is_none() {
                            *g = Some(Error::refused(format!("cannot scan work tree: {err}")));
                        }
                    }
                    return WalkState::Quit;
                }
            };
            let Some(ft) = entry.file_type() else {
                return WalkState::Continue;
            };
            if ft.is_dir() {
                return WalkState::Continue;
            }
            let path = entry.path();
            let rel_path = match path.strip_prefix(root) {
                Ok(r) => r,
                Err(_) => return WalkState::Continue,
            };
            let Some(rel) = rel_to_string(rel_path) else {
                if let Ok(mut o) = out.lock() {
                    o.non_utf8.push(path.to_path_buf());
                }
                return WalkState::Continue;
            };
            if let Some(m) = outer {
                if m.is_ignored(&rel, false) {
                    return WalkState::Continue;
                }
            }
            if !ft.is_file() {
                if let Ok(mut o) = out.lock() {
                    o.special.push(rel);
                }
                return WalkState::Continue;
            }
            let stat = if with_stat {
                match std::fs::symlink_metadata(path) {
                    Ok(m) if m.is_file() => Some(StatData::from_metadata(&m)),
                    Ok(_) => return WalkState::Continue,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return WalkState::Continue
                    }
                    Err(e) => {
                        if let Ok(mut g) = first_err.lock() {
                            if g.is_none() {
                                *g = Some(Error::io(path, e));
                            }
                        }
                        return WalkState::Quit;
                    }
                }
            } else {
                None
            };
            if let Ok(mut o) = out.lock() {
                o.files.push(WalkedFile { rel, stat });
            }
            WalkState::Continue
        })
    });
    if let Some(e) = first_err.into_inner().unwrap_or(None) {
        return Err(e);
    }
    let mut s = out
        .into_inner()
        .map_err(|_| Error::refused("scanner thread panicked"))?;
    s.files.sort_unstable_by(|a, b| a.rel.cmp(&b.rel));
    s.special.sort();
    Ok(s)
}

fn rel_to_string(p: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            std::path::Component::Normal(s) => parts.push(s.to_str()?),
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

/// State of a tracked file in the work tree relative to its index entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WtState {
    /// Same content as the index entry. `refreshed` holds new stat data if the content had
    /// to be re-hashed (so the index can be updated).
    Clean { refreshed: Option<StatData> },
    /// Content differs; `hash` is the work-tree content id.
    Modified { hash: ObjectId },
    /// Missing or not a regular file anymore.
    Deleted,
}

/// lstat a work-tree path; `None` if missing or not a regular file.
pub fn lstat_regular(root: &Path, rel: &str) -> Result<Option<StatData>> {
    let p = to_fs_path(root, rel);
    match std::fs::symlink_metadata(&p) {
        Ok(m) if m.is_file() => Ok(Some(StatData::from_metadata(&m))),
        Ok(_) => Ok(None),
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || e.raw_os_error() == Some(20) /* ENOTDIR */ =>
        {
            Ok(None)
        }
        Err(e) => Err(Error::io(&p, e)),
    }
}

/// Compare one tracked file with its index entry (stat cache + racy-git rule).
pub fn check_entry(root: &Path, index: &Index, rel: &str, e: &IndexEntry) -> Result<WtState> {
    let Some(st) = lstat_regular(root, rel)? else {
        return Ok(WtState::Deleted);
    };
    if index.is_clean_by_stat(e, &st) {
        return Ok(WtState::Clean { refreshed: None });
    }
    let p = to_fs_path(root, rel);
    let h = match hash_file(&p) {
        Ok(h) => h,
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WtState::Deleted)
        }
        Err(e) => return Err(e),
    };
    if h == e.hash {
        Ok(WtState::Clean {
            refreshed: Some(st),
        })
    } else {
        Ok(WtState::Modified { hash: h })
    }
}

/// Content id of a work-tree file, `None` if missing / not regular.
pub fn worktree_hash(root: &Path, rel: &str) -> Result<Option<ObjectId>> {
    if lstat_regular(root, rel)?.is_none() {
        return Ok(None);
    }
    Ok(Some(hash_file(&to_fs_path(root, rel))?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_semantics() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::write(
            r.join(IGNORE_FILE),
            "*.log\n!keep.log\n/anchored\nbuild/\nsub/**/deep\n",
        )
        .unwrap();
        std::fs::create_dir_all(r.join("sub/x")).unwrap();
        std::fs::write(r.join("sub").join(IGNORE_FILE), "local.txt\n!*.log\n").unwrap();
        let m = IgnoreMatcher::new(r);
        assert!(m.is_ignored("a.log", false));
        assert!(!m.is_ignored("keep.log", false));
        assert!(m.is_ignored("anchored", false));
        assert!(!m.is_ignored("x/anchored", false));
        assert!(m.is_ignored("build/out.o", false));
        assert!(m.is_ignored("x/build/out.o", false));
        assert!(m.is_ignored("sub/local.txt", false));
        assert!(!m.is_ignored("local.txt", false));
        assert!(!m.is_ignored("sub/a.log", false), "nested negation wins");
        assert!(m.is_ignored("sub/x/deep", false));
        assert!(m.is_ignored(".fullrepo/HEAD", false));
    }

    #[test]
    fn scan_prunes() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join(".fullrepo")).unwrap();
        std::fs::create_dir_all(r.join("build/deep")).unwrap();
        std::fs::create_dir_all(r.join("src")).unwrap();
        std::fs::write(r.join(IGNORE_FILE), "build/\n*.tmp\n").unwrap();
        std::fs::write(r.join("build/deep/x"), "x").unwrap();
        std::fs::write(r.join("src/a.rs"), "a").unwrap();
        std::fs::write(r.join("src/b.tmp"), "b").unwrap();
        std::fs::write(r.join(".fullrepo/HEAD"), "h").unwrap();
        let s = scan(r, "", true).unwrap();
        let names: Vec<_> = s.files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(names, vec![IGNORE_FILE, "src/a.rs"]);
        let s = scan(r, "src", false).unwrap();
        assert_eq!(s.files.len(), 1);
        assert!(scan(r, "build", false).unwrap().files.is_empty());
    }
}
