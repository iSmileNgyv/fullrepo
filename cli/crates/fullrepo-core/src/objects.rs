//! Content-addressed blob store `.fullrepo/objects/xx/yyyy…` (DESIGN §2.2).

use crate::error::{Error, IoContext, Result};
use crate::fsutil::new_temp;
use crate::oid::{Hasher, ObjectId};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Files up to this size are read into memory once (hash, then store only if missing);
/// larger files are streamed into a temp file while hashing.
const IN_MEMORY_LIMIT: u64 = 8 * 1024 * 1024;
const BUF: usize = 256 * 1024;

/// Handle to `.fullrepo/objects`.
#[derive(Debug, Clone)]
pub struct ObjectStore {
    dir: PathBuf,
}

impl ObjectStore {
    pub fn new(objects_dir: PathBuf) -> Self {
        ObjectStore { dir: objects_dir }
    }

    /// Path where blob `id` lives.
    pub fn path(&self, id: &ObjectId) -> PathBuf {
        let hex = id.to_hex();
        self.dir.join(&hex[..2]).join(&hex[2..])
    }

    /// True if the blob file exists (no integrity check).
    pub fn has(&self, id: &ObjectId) -> bool {
        self.path(id).is_file()
    }

    /// Read a blob fully (no re-hash; see [`ObjectStore::read_verified`]).
    pub fn read(&self, id: &ObjectId) -> Result<Vec<u8>> {
        let p = self.path(id);
        fs::read(&p).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::corrupt(format!("missing object {id}"))
            } else {
                Error::io(&p, e)
            }
        })
    }

    /// Read a blob and verify that it hashes to its id.
    pub fn read_verified(&self, id: &ObjectId) -> Result<Vec<u8>> {
        let data = self.read(id)?;
        if ObjectId::hash_bytes(&data) != *id {
            return Err(Error::corrupt(format!(
                "object {id} is corrupted (hash mismatch)"
            )));
        }
        Ok(data)
    }

    /// Open a blob for streaming reads.
    pub fn open(&self, id: &ObjectId) -> Result<File> {
        let p = self.path(id);
        File::open(&p).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::corrupt(format!("missing object {id}"))
            } else {
                Error::io(&p, e)
            }
        })
    }

    /// Re-hash the stored blob (streaming). Returns `Ok(false)` on mismatch.
    pub fn verify(&self, id: &ObjectId) -> Result<bool> {
        let f = self.open(id)?;
        let (got, _) = hash_reader(f, &self.path(id))?;
        Ok(got == *id)
    }

    /// Store `data`, returning its id. Atomic; no-op if already present.
    pub fn store_bytes(&self, data: &[u8]) -> Result<ObjectId> {
        let id = ObjectId::hash_bytes(data);
        self.write_if_missing(&id, data)?;
        Ok(id)
    }

    /// Store `data` that the caller claims has id `expected`; rejects mismatches.
    pub fn store_bytes_verified(&self, expected: &ObjectId, data: &[u8]) -> Result<()> {
        let id = ObjectId::hash_bytes(data);
        if id != *expected {
            return Err(Error::corrupt(format!(
                "object hash mismatch: expected {expected}, got {id}"
            )));
        }
        self.write_if_missing(&id, data)
    }

    /// Stream at most `max_len` bytes from `reader` into the store, verifying they hash to
    /// `expected` (if given). Nothing becomes visible unless the hash matches.
    pub fn store_reader(
        &self,
        reader: impl Read,
        expected: Option<&ObjectId>,
        max_len: u64,
    ) -> Result<ObjectId> {
        let (tmp, id) = self.stream_to_temp(reader, max_len)?;
        if let Some(exp) = expected {
            if *exp != id {
                return Err(Error::corrupt(format!(
                    "object hash mismatch: expected {exp}, got {id}"
                )));
            }
        }
        self.persist_temp(tmp, &id)?;
        Ok(id)
    }

    /// Hash and store a work-tree file in a single read pass. Returns the id and the number
    /// of bytes read.
    pub fn store_file(&self, path: &Path) -> Result<(ObjectId, u64)> {
        let mut f = File::open(path).at(path)?;
        let len = f.metadata().at(path)?.len();
        if len <= IN_MEMORY_LIMIT {
            let mut data = Vec::with_capacity(len as usize);
            f.read_to_end(&mut data).at(path)?;
            let id = ObjectId::hash_bytes(&data);
            self.write_if_missing(&id, &data)?;
            Ok((id, data.len() as u64))
        } else {
            let (tmp, id) = self.stream_to_temp(f, u64::MAX).map_err(|e| match e {
                Error::Io { source, .. } => Error::io(path, source),
                other => other,
            })?;
            let n = tmp.as_file().metadata().map(|m| m.len()).unwrap_or(0);
            self.persist_temp(tmp, &id)?;
            Ok((id, n))
        }
    }

    fn stream_to_temp(
        &self,
        mut reader: impl Read,
        max_len: u64,
    ) -> Result<(tempfile::NamedTempFile, ObjectId)> {
        fs::create_dir_all(&self.dir).at(&self.dir)?;
        let mut tmp = new_temp(&self.dir, ".tmp-")?;
        let mut h = Hasher::new();
        let mut buf = vec![0u8; BUF];
        let mut total: u64 = 0;
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::io(tmp.path(), e)),
            };
            total += n as u64;
            if total > max_len {
                return Err(Error::corrupt(format!(
                    "object exceeds limit of {max_len} bytes"
                )));
            }
            h.update(&buf[..n]);
            tmp.write_all(&buf[..n]).at(tmp.path())?;
        }
        Ok((tmp, h.finish()))
    }

    fn persist_temp(&self, tmp: tempfile::NamedTempFile, id: &ObjectId) -> Result<()> {
        let dest = self.path(id);
        if dest.is_file() {
            return Ok(()); // content-addressed: same bytes already there; temp is dropped
        }
        let parent = dest.parent().expect("object path has parent");
        fs::create_dir_all(parent).at(parent)?;
        tmp.persist(&dest).map_err(|e| Error::io(&dest, e.error))?;
        Ok(())
    }

    fn write_if_missing(&self, id: &ObjectId, data: &[u8]) -> Result<()> {
        let dest = self.path(id);
        if dest.is_file() {
            return Ok(());
        }
        let parent = dest.parent().expect("object path has parent");
        fs::create_dir_all(parent).at(parent)?;
        let mut tmp = new_temp(parent, ".tmp-")?;
        tmp.write_all(data).at(tmp.path())?;
        tmp.persist(&dest).map_err(|e| Error::io(&dest, e.error))?;
        Ok(())
    }

    /// Iterate over all blob ids present (used by fsck / prefix lookups).
    pub fn list(&self) -> Result<Vec<ObjectId>> {
        let mut out = Vec::new();
        let rd = match fs::read_dir(&self.dir) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(Error::io(&self.dir, e)),
        };
        for d in rd {
            let d = d.at(&self.dir)?;
            let name = d.file_name();
            let Some(prefix) = name.to_str() else {
                continue;
            };
            if prefix.len() != 2 || !d.path().is_dir() {
                continue;
            }
            for f in fs::read_dir(d.path()).at(d.path())? {
                let f = f.at(d.path())?;
                if let Some(rest) = f.file_name().to_str() {
                    if let Some(id) = ObjectId::from_hex(&format!("{prefix}{rest}")) {
                        out.push(id);
                    }
                }
            }
        }
        Ok(out)
    }
}

/// Stream-hash any reader.
pub fn hash_reader(mut r: impl Read, path_for_errors: &Path) -> Result<(ObjectId, u64)> {
    let mut h = Hasher::new();
    let mut buf = vec![0u8; BUF];
    let mut total = 0u64;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::io(path_for_errors, e)),
        };
        total += n as u64;
        h.update(&buf[..n]);
    }
    Ok((h.finish(), total))
}

/// Stream-hash a file without storing it.
pub fn hash_file(path: &Path) -> Result<ObjectId> {
    let f = File::open(path).at(path)?;
    Ok(hash_reader(f, path)?.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_and_verify() {
        let t = tempfile::tempdir().unwrap();
        let s = ObjectStore::new(t.path().join("objects"));
        let id = s.store_bytes(b"hello").unwrap();
        assert!(s.has(&id));
        assert_eq!(s.read_verified(&id).unwrap(), b"hello");
        assert_eq!(s.store_bytes(b"hello").unwrap(), id);
        let bad = ObjectId::hash_bytes(b"other");
        assert!(s.store_bytes_verified(&bad, b"hello").is_err());
        assert!(s.store_reader(&b"zzz"[..], Some(&bad), 100).is_err());
        assert!(!s.has(&ObjectId::hash_bytes(b"zzz")));
        let id2 = s.store_reader(&b"zzz"[..], None, 100).unwrap();
        assert!(s.verify(&id2).unwrap());
        assert!(s.store_reader(&b"too long"[..], None, 3).is_err());
        // no temp files left behind
        for e in fs::read_dir(t.path().join("objects")).unwrap() {
            let n = e.unwrap().file_name();
            assert!(!n.to_string_lossy().starts_with(".tmp-"), "{n:?}");
        }
        // corrupt the blob → verify reports mismatch
        fs::write(s.path(&id), b"HELLO").unwrap();
        assert!(!s.verify(&id).unwrap());
        assert!(s.read_verified(&id).is_err());
    }
}
