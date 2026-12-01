//! Small filesystem helpers: atomic writes, directory pruning, stat extraction.

use crate::error::{Error, IoContext, Result};
use std::fs;
use std::io::Write;
use std::path::Path;

/// Atomically replace `path` with `data` (temp file in the same directory + rename).
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::corrupt(format!("{} has no parent", path.display())))?;
    fs::create_dir_all(dir).at(dir)?;
    let mut tmp = new_temp(dir, ".tmp-")?;
    tmp.write_all(data).at(tmp.path())?;
    tmp.as_file().sync_data().at(tmp.path())?;
    tmp.persist(path).map_err(|e| Error::io(path, e.error))?;
    Ok(())
}

/// Like [`atomic_write`] without fsync (used for work-tree files, where speed matters and
/// atomicity is what protects readers).
pub fn atomic_write_nosync(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::corrupt(format!("{} has no parent", path.display())))?;
    fs::create_dir_all(dir).at(dir)?;
    let mut tmp = new_temp(dir, ".fullrepo-tmp-")?;
    tmp.write_all(data).at(tmp.path())?;
    // Keep the permissions of a file we replace (the executable bit is not tracked, but we
    // must not silently drop it from a user's file).
    if let Ok(m) = fs::symlink_metadata(path) {
        if m.is_file() {
            let _ = fs::set_permissions(tmp.path(), m.permissions());
        }
    }
    tmp.persist(path).map_err(|e| Error::io(path, e.error))?;
    Ok(())
}

/// Create a named temp file in `dir` with regular-file permissions (0666 & !umask) instead
/// of tempfile's default 0600.
pub fn new_temp(dir: &Path, prefix: &str) -> Result<tempfile::NamedTempFile> {
    let mut b = tempfile::Builder::new();
    b.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(fs::Permissions::from_mode(0o666));
    }
    b.tempfile_in(dir).at(dir)
}

/// Remove empty directories from `start` upward, stopping at (and never removing) `stop`.
pub fn prune_empty_dirs(start: &Path, stop: &Path) {
    let mut cur = start.to_path_buf();
    while cur != stop && cur.starts_with(stop) {
        if fs::remove_dir(&cur).is_err() {
            break;
        }
        if !cur.pop() {
            break;
        }
    }
}

/// Read a whole file, mapping NotFound to `None`.
pub fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(d) => Ok(Some(d)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(path, e)),
    }
}

/// Stat data cached in the index (DESIGN §2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatData {
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub ino: u64,
    pub dev: u64,
}

impl StatData {
    #[cfg(unix)]
    pub fn from_metadata(m: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        StatData {
            size: m.len(),
            mtime_ns: m.mtime().saturating_mul(1_000_000_000) + m.mtime_nsec(),
            ctime_ns: m.ctime().saturating_mul(1_000_000_000) + m.ctime_nsec(),
            ino: m.ino(),
            dev: m.dev(),
        }
    }

    #[cfg(not(unix))]
    pub fn from_metadata(m: &fs::Metadata) -> Self {
        let mtime_ns = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        StatData {
            size: m.len(),
            mtime_ns,
            ctime_ns: 0,
            ino: 0,
            dev: 0,
        }
    }
}
