//! Staging area `.fullrepo/index.json` v2 with stat cache (DESIGN §2.4).

use crate::commit::FileMap;
use crate::error::{Error, IoContext, Result};
use crate::fsutil::{atomic_write, StatData};
use crate::oid::ObjectId;
use crate::paths::validate_repo_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One staged file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexEntry {
    pub hash: ObjectId,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mtime_ns: i64,
    #[serde(default)]
    pub ctime_ns: i64,
    #[serde(default)]
    pub ino: u64,
    #[serde(default)]
    pub dev: u64,
}

impl IndexEntry {
    /// Entry without stat data (always re-hashed on next status).
    pub fn without_stat(hash: ObjectId) -> Self {
        IndexEntry {
            hash,
            size: 0,
            mtime_ns: 0,
            ctime_ns: 0,
            ino: 0,
            dev: 0,
        }
    }

    pub fn with_stat(hash: ObjectId, st: &StatData) -> Self {
        IndexEntry {
            hash,
            size: st.size,
            mtime_ns: st.mtime_ns,
            ctime_ns: st.ctime_ns,
            ino: st.ino,
            dev: st.dev,
        }
    }

    /// Does the cached stat data match `st`? (0 = "don't compare" for ino/dev/ctime; an
    /// mtime of 0 means "no stat data".)
    pub fn stat_matches(&self, st: &StatData) -> bool {
        self.mtime_ns != 0
            && self.size == st.size
            && self.mtime_ns == st.mtime_ns
            && (self.ctime_ns == 0 || st.ctime_ns == 0 || self.ctime_ns == st.ctime_ns)
            && (self.ino == 0 || st.ino == 0 || self.ino == st.ino)
            && (self.dev == 0 || st.dev == 0 || self.dev == st.dev)
    }
}

#[derive(Serialize)]
struct DiskIndexOut<'a> {
    version: u32,
    entries: &'a BTreeMap<String, IndexEntry>,
}

#[derive(Deserialize)]
struct DiskIndexIn {
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    entries: Option<BTreeMap<String, IndexEntry>>,
}

/// In-memory index.
#[derive(Debug, Clone, Default)]
pub struct Index {
    pub entries: BTreeMap<String, IndexEntry>,
    /// mtime (ns) of index.json when loaded; `None` if there was no file. Used for the
    /// racy-git rule.
    loaded_mtime_ns: Option<i64>,
    path: PathBuf,
}

impl Index {
    /// Load `index.json`. Missing file → empty index.
    pub fn load(path: &Path) -> Result<Self> {
        let data = match std::fs::read(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Index {
                    entries: BTreeMap::new(),
                    loaded_mtime_ns: None,
                    path: path.to_path_buf(),
                })
            }
            Err(e) => return Err(Error::io(path, e)),
        };
        let meta = std::fs::metadata(path).at(path)?;
        let loaded_mtime_ns = Some(StatData::from_metadata(&meta).mtime_ns);
        let raw: DiskIndexIn = serde_json::from_slice(&data)
            .map_err(|e| Error::corrupt(format!("cannot parse {}: {e}", path.display())))?;
        let entries = if let Some(e) = raw.entries {
            if let Some(v) = raw.version {
                if v > 2 {
                    return Err(Error::corrupt(format!("unsupported index version {v}")));
                }
            }
            e
        } else {
            BTreeMap::new()
        };
        for p in entries.keys() {
            validate_repo_path(p)
                .map_err(|e| Error::corrupt(format!("index contains a bad path: {e}")))?;
        }
        Ok(Index {
            entries,
            loaded_mtime_ns,
            path: path.to_path_buf(),
        })
    }

    /// Atomically write the index (keys sorted).
    pub fn save(&mut self) -> Result<()> {
        let out = DiskIndexOut {
            version: 2,
            entries: &self.entries,
        };
        let data = serde_json::to_vec(&out).expect("serializing index cannot fail");
        atomic_write(&self.path, &data)?;
        // Entries written now are judged against the new file's mtime next time.
        if let Ok(m) = std::fs::metadata(&self.path) {
            self.loaded_mtime_ns = Some(StatData::from_metadata(&m).mtime_ns);
        }
        Ok(())
    }

    /// Racy-git rule: an entry whose mtime is not strictly older than the index file
    /// cannot be trusted by stat alone.
    pub fn is_racy(&self, e: &IndexEntry) -> bool {
        match self.loaded_mtime_ns {
            None => true,
            Some(t) => e.mtime_ns >= t,
        }
    }

    /// Is the work-tree file with stat `st` known-unchanged w.r.t. entry `e` without hashing?
    pub fn is_clean_by_stat(&self, e: &IndexEntry, st: &StatData) -> bool {
        e.stat_matches(st) && !self.is_racy(e)
    }

    /// Path → blob map (for comparisons with commits).
    pub fn file_map(&self) -> FileMap {
        self.entries
            .iter()
            .map(|(p, e)| (p.clone(), e.hash))
            .collect()
    }

    /// Replace entries by a snapshot; keeps stat data of entries whose blob is unchanged.
    pub fn set_from_files(&mut self, files: &FileMap) {
        let mut new = BTreeMap::new();
        for (p, h) in files {
            let e = match self.entries.get(p) {
                Some(old) if old.hash == *h => *old,
                _ => IndexEntry::without_stat(*h),
            };
            new.insert(p.clone(), e);
        }
        self.entries = new;
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_roundtrip() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("index.json");
        let h = ObjectId::hash_bytes(b"x");
        std::fs::write(
            &p,
            format!("{{\"version\":2,\"entries\":{{\"a/b.txt\":{{\"hash\":\"{h}\",\"size\":1,\"mtimeNs\":0,\"ctimeNs\":0,\"ino\":0,\"dev\":0}}}}}}"),
        )
        .unwrap();
        let mut idx = Index::load(&p).unwrap();
        assert_eq!(idx.entries["a/b.txt"].hash, h);
        assert_eq!(idx.entries["a/b.txt"].mtime_ns, 0);
        idx.save().unwrap();
        let idx2 = Index::load(&p).unwrap();
        assert_eq!(idx2.entries, idx.entries);
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.contains("\"version\":2"));
    }

    #[test]
    fn rejects_traversal_in_index() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("index.json");
        let h = ObjectId::hash_bytes(b"x");
        std::fs::write(
            &p,
            format!("{{\"version\":2,\"entries\":{{\"../evil\":{{\"hash\":\"{h}\",\"size\":1,\"mtimeNs\":0,\"ctimeNs\":0,\"ino\":0,\"dev\":0}}}}}}"),
        )
        .unwrap();
        assert!(Index::load(&p).is_err());
    }

    #[test]
    fn stat_rules() {
        let h = ObjectId::hash_bytes(b"x");
        let st = StatData {
            size: 1,
            mtime_ns: 100,
            ctime_ns: 100,
            ino: 7,
            dev: 1,
        };
        let e = IndexEntry::with_stat(h, &st);
        assert!(e.stat_matches(&st));
        assert!(!IndexEntry::without_stat(h).stat_matches(&st));
        let mut st2 = st;
        st2.mtime_ns = 101;
        assert!(!e.stat_matches(&st2));
        let idx = Index {
            entries: BTreeMap::new(),
            loaded_mtime_ns: Some(100),
            path: PathBuf::new(),
        };
        assert!(idx.is_racy(&e), "mtime == index mtime is racy");
        let idx = Index {
            entries: BTreeMap::new(),
            loaded_mtime_ns: Some(101),
            path: PathBuf::new(),
        };
        assert!(idx.is_clean_by_stat(&e, &st));
    }
}
