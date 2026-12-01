//! Reflog `logs/HEAD`, `logs/refs/heads/<branch>` (DESIGN §2.7).
//!
//! Format: `<old|64 zeros> <new> <unix-millis> <action>\t<message>\n`.

use crate::error::{Error, IoContext, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const ZERO_ID: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// One reflog line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogEntry {
    pub old: Option<String>,
    pub new: String,
    pub time_millis: i64,
    pub action: String,
    pub message: String,
}

/// Reflog storage rooted at `.fullrepo`.
#[derive(Debug, Clone)]
pub struct Reflog {
    logs: PathBuf,
}

impl Reflog {
    pub fn new(vcs: &Path) -> Self {
        Reflog {
            logs: vcs.join("logs"),
        }
    }

    fn head_log(&self) -> PathBuf {
        self.logs.join("HEAD")
    }

    fn branch_log(&self, branch: &str) -> PathBuf {
        let mut p = self.logs.join("refs").join("heads");
        for c in branch.split('/') {
            p.push(c);
        }
        p
    }

    /// Append to HEAD's log and (if given) the branch log.
    pub fn record(
        &self,
        branch: Option<&str>,
        old: Option<&str>,
        new: &str,
        action: &str,
        message: &str,
    ) -> Result<()> {
        let line = format_line(old, new, now_millis(), action, message);
        append(&self.head_log(), &line)?;
        if let Some(b) = branch {
            append(&self.branch_log(b), &line)?;
        }
        Ok(())
    }

    /// Append only to a branch log (branch moved without HEAD moving).
    pub fn record_branch_only(
        &self,
        branch: &str,
        old: Option<&str>,
        new: &str,
        action: &str,
        message: &str,
    ) -> Result<()> {
        let line = format_line(old, new, now_millis(), action, message);
        append(&self.branch_log(branch), &line)
    }

    /// Read HEAD log, newest first.
    pub fn read_head(&self) -> Result<Vec<ReflogEntry>> {
        read(&self.head_log())
    }

    /// Read a branch log, newest first.
    pub fn read_branch(&self, branch: &str) -> Result<Vec<ReflogEntry>> {
        read(&self.branch_log(branch))
    }

    /// Rename a branch's log file.
    pub fn rename_branch(&self, old: &str, new: &str) -> Result<()> {
        let from = self.branch_log(old);
        if !from.is_file() {
            return Ok(());
        }
        let to = self.branch_log(new);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p).at(p)?;
        }
        std::fs::rename(&from, &to).at(&from)?;
        if let Some(p) = from.parent() {
            crate::fsutil::prune_empty_dirs(p, &self.logs.join("refs").join("heads"));
        }
        Ok(())
    }

    /// Delete a branch's log.
    pub fn delete_branch(&self, branch: &str) -> Result<()> {
        let p = self.branch_log(branch);
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(&p, e)),
        }
        if let Some(parent) = p.parent() {
            crate::fsutil::prune_empty_dirs(parent, &self.logs.join("refs").join("heads"));
        }
        Ok(())
    }

    /// All files under logs/ (for fsck dangling detection).
    pub fn all_entries(&self) -> Result<Vec<ReflogEntry>> {
        let mut out = Vec::new();
        let mut stack = vec![self.logs.clone()];
        while let Some(d) = stack.pop() {
            let rd = match std::fs::read_dir(&d) {
                Ok(r) => r,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::io(&d, e)),
            };
            for e in rd {
                let e = e.at(&d)?;
                let ft = e.file_type().at(e.path())?;
                if ft.is_dir() {
                    stack.push(e.path());
                } else if ft.is_file() {
                    out.extend(read(&e.path())?);
                }
            }
        }
        Ok(out)
    }
}

fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn format_line(old: Option<&str>, new: &str, millis: i64, action: &str, message: &str) -> String {
    let clean = |s: &str| s.replace(['\n', '\r', '\t'], " ");
    let action = if action.trim().is_empty() {
        "update".to_string()
    } else {
        clean(action).replace(' ', "-")
    };
    format!(
        "{} {} {} {}\t{}\n",
        old.filter(|o| !o.is_empty()).unwrap_or(ZERO_ID),
        new,
        millis,
        action,
        clean(message)
    )
}

fn append(path: &Path, line: &str) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).at(p)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .at(path)?;
    f.write_all(line.as_bytes()).at(path)
}

fn is_zero(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c == b'0')
}

/// Parse one line in either format. Returns `None` for blank/garbage lines.
pub fn parse_line(line: &str) -> Option<ReflogEntry> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.trim().is_empty() {
        return None;
    }
    let (head, tail) = match line.find('\t') {
        Some(i) => (&line[..i], &line[i + 1..]),
        None => (line, ""),
    };
    let parts: Vec<&str> = head.split_whitespace().collect();
    if parts.len() < 3 {
        return None;
    }
    let old = if is_zero(parts[0]) {
        None
    } else {
        Some(parts[0].to_string())
    };
    let new = parts[1].to_string();
    let time_millis = parts[2].parse::<i64>().ok()?;
    Some(ReflogEntry {
        old,
        new,
        time_millis,
        action: parts[3..].join(" "),
        message: tail.to_string(),
    })
}

fn read(path: &Path) -> Result<Vec<ReflogEntry>> {
    let data = match crate::fsutil::read_optional(path)? {
        Some(d) => d,
        None => return Ok(Vec::new()),
    };
    let text = String::from_utf8_lossy(&data);
    let mut v: Vec<ReflogEntry> = text.lines().filter_map(parse_line).collect();
    v.reverse();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lines() {
        let ours = format_line(Some("a1"), "b2", 1234, "checkout", "moving from x to y");
        let e = parse_line(&ours).unwrap();
        assert_eq!(e.old.as_deref(), Some("a1"));
        assert_eq!(e.time_millis, 1234);
        assert_eq!(e.action, "checkout");
        assert_eq!(e.message, "moving from x to y");
        assert!(parse_line("").is_none());
        assert!(parse_line("garbage").is_none());
    }

    #[test]
    fn record_and_read_newest_first() {
        let t = tempfile::tempdir().unwrap();
        let r = Reflog::new(t.path());
        r.record(Some("main"), None, "c1", "commit", "one").unwrap();
        r.record(Some("main"), Some("c1"), "c2", "commit", "two\nlines")
            .unwrap();
        let h = r.read_head().unwrap();
        assert_eq!(h[0].new, "c2");
        assert_eq!(h[0].message, "two lines");
        assert_eq!(r.read_branch("main").unwrap().len(), 2);
    }
}
