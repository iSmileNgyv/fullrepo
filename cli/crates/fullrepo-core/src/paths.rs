//! Repo-relative path validation and conversion (DESIGN §2.5).

use crate::error::{Error, Result};
use std::path::{Component, Path, PathBuf};

/// Validate a repo-relative path (`/`-separated). Must be applied to every path coming from
/// the index, a commit or user input before touching the filesystem.
pub fn validate_repo_path(p: &str) -> Result<()> {
    let bad = |reason: &'static str| {
        Err(Error::InvalidPath {
            path: p.to_string(),
            reason,
        })
    };
    if p.is_empty() {
        return bad("empty path");
    }
    if p.contains('\0') {
        return bad("contains NUL");
    }
    if p.contains('\\') {
        return bad("contains backslash");
    }
    if p.starts_with('/') {
        return bad("absolute path");
    }
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return bad("drive prefix");
    }
    for comp in p.split('/') {
        if comp.is_empty() {
            return bad("empty component");
        }
        if comp == "." || comp == ".." {
            return bad("'.' or '..' component");
        }
        if comp.eq_ignore_ascii_case(".fullrepo") || comp.eq_ignore_ascii_case(".git") {
            return bad("reserved component (.fullrepo/.git)");
        }
    }
    Ok(())
}

/// Join a validated repo-relative path onto the work-tree root.
pub fn to_fs_path(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for c in rel.split('/') {
        p.push(c);
    }
    p
}

/// Ensure that no ancestor directory of `rel` (inside the work tree) is a symlink or a
/// non-directory. Missing ancestors are fine (they will be created).
pub fn check_no_symlink_ancestors(root: &Path, rel: &str) -> Result<()> {
    let mut cur = root.to_path_buf();
    let comps: Vec<&str> = rel.split('/').collect();
    for c in &comps[..comps.len().saturating_sub(1)] {
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err(Error::InvalidPath {
                        path: rel.to_string(),
                        reason: "an ancestor directory is a symlink",
                    });
                }
                if !m.is_dir() {
                    return Err(Error::refused(format!(
                        "cannot write '{rel}': '{}' is not a directory",
                        cur.display()
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Error::io(&cur, e)),
        }
    }
    Ok(())
}

/// True if `path` equals `prefix` or lies under directory `prefix` (repo-relative).
/// An empty prefix matches everything.
pub fn path_in(path: &str, prefix: &str) -> bool {
    prefix.is_empty()
        || path == prefix
        || (path.len() > prefix.len()
            && path.starts_with(prefix)
            && path.as_bytes()[prefix.len()] == b'/')
}

/// Lexically normalise `p` (resolving `.` and `..`) without touching the filesystem.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Best-effort canonicalisation: canonicalise the longest existing prefix, append the rest.
fn canonical_lenient(p: &Path) -> PathBuf {
    let p = normalize(p);
    let mut existing = p.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(c) = std::fs::canonicalize(&existing) {
            let mut r = c;
            for t in tail.iter().rev() {
                r.push(t);
            }
            return r;
        }
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            _ => return p,
        }
    }
}

/// Convert a user-supplied path (relative to `cwd`, or absolute) into a repo-relative
/// pathspec. Returns `""` for the work-tree root itself.
pub fn user_path_to_repo(root: &Path, cwd: &Path, user: &str) -> Result<String> {
    let joined = if Path::new(user).is_absolute() {
        PathBuf::from(user)
    } else {
        cwd.join(user)
    };
    // Canonicalise the parent only: the last component must not be resolved, otherwise a
    // symlink would silently be replaced by its target.
    let norm = normalize(&joined);
    let abs = match (norm.parent(), norm.file_name()) {
        (Some(parent), Some(name)) => canonical_lenient(parent).join(name),
        _ => canonical_lenient(&norm),
    };
    let rel = abs.strip_prefix(root).map_err(|_| Error::InvalidPath {
        path: user.to_string(),
        reason: "outside the repository",
    })?;
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_str().ok_or(Error::InvalidPath {
                path: user.to_string(),
                reason: "not valid UTF-8",
            })?),
            _ => {
                return Err(Error::InvalidPath {
                    path: user.to_string(),
                    reason: "unexpected component",
                })
            }
        }
    }
    let s = parts.join("/");
    if !s.is_empty() {
        validate_repo_path(&s)?;
    }
    Ok(s)
}

/// Validate a branch name (DESIGN §3).
/// Common remote branch-name syntax. Local ref storage adds filesystem-specific rules.
pub fn remote_branch_error(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("empty");
    }
    if name.encode_utf16().count() > 255 {
        return Some("too long");
    }
    if !name
        .bytes()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'_' | b'/' | b'-'))
    {
        return Some("only [A-Za-z0-9._/-] allowed");
    }
    if name.contains("..") {
        return Some("contains '..'");
    }
    if name.starts_with('-') || name.starts_with('/') {
        return Some("must not start with '-' or '/'");
    }
    if name.ends_with('/') || name.ends_with(".lock") {
        return Some("must not end with '/' or '.lock'");
    }
    if name.contains("//") {
        return Some("contains '//'");
    }
    None
}

pub fn validate_branch_name(name: &str) -> Result<()> {
    let bad = |why: &str| {
        Err(Error::refused(format!(
            "invalid branch name '{name}': {why}"
        )))
    };
    if let Some(reason) = remote_branch_error(name) {
        return bad(reason);
    }
    if name == "HEAD" {
        return bad("'HEAD' is reserved");
    }
    for comp in name.split('/') {
        if comp.starts_with('.') {
            return bad("a component must not start with '.'");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_paths() {
        for p in [
            "",
            "/abs",
            "a\\b",
            "a//b",
            "a/./b",
            "../x",
            "a/..",
            ".fullrepo/HEAD",
            "x/.GIT/config",
            "a\0b",
            "C:/x",
            "a/",
        ] {
            assert!(validate_repo_path(p).is_err(), "{p:?} should be rejected");
        }
        for p in [
            "a",
            "a/b.txt",
            ".fullrepoignore",
            "dir/.vcsx",
            "..a",
            "a..b/c",
        ] {
            assert!(validate_repo_path(p).is_ok(), "{p:?} should be accepted");
        }
    }

    #[test]
    fn branch_names() {
        for n in ["main", "feature/x", "v1.2", "a_b-c"] {
            assert!(validate_branch_name(n).is_ok(), "{n}");
        }
        for n in [
            "", "-x", "/x", "x/", "a..b", "a//b", "x.lock", "a b", "HEAD", "a/.b", "ü",
        ] {
            assert!(validate_branch_name(n).is_err(), "{n}");
        }
    }

    #[test]
    fn path_in_prefix() {
        assert!(path_in("a/b", "a"));
        assert!(path_in("a", "a"));
        assert!(!path_in("ab", "a"));
        assert!(path_in("x", ""));
    }
}
