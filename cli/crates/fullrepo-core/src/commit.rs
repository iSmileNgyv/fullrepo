//! Commit objects `commits/<id>.json` (DESIGN §2.3).

use crate::error::{Error, IoContext, Result};
use crate::oid::{sha256_hex, ObjectId};
use crate::paths::validate_repo_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Snapshot: every tracked file → blob id, sorted by raw UTF-8 bytes.
pub type FileMap = BTreeMap<String, ObjectId>;

/// A commit. Commit ids are strings: client commits use a 64-hex SHA-256, server-created
/// merge commits use other ids (UUIDs). Ids are never recomputed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    pub id: String,
    pub parent: Option<String>,
    pub merge_parent: Option<String>,
    pub message: String,
    pub timestamp: String,
    pub author_uid: Option<String>,
    pub branch: Option<String>,
    pub files: FileMap,
}

/// Lenient wire/disk shape: accepts the v1 API field names and unknown fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCommit {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    parent_commit_id: Option<String>,
    #[serde(default)]
    merge_parent: Option<String>,
    #[serde(default)]
    merge_parent_commit_id: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    timestamp: Option<String>,
    #[serde(default)]
    author_uid: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    files: Option<FileMap>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.trim().is_empty())
}

impl<'de> Deserialize<'de> for Commit {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let r = RawCommit::deserialize(d)?;
        Ok(Commit {
            id: r.id.unwrap_or_default(),
            parent: non_empty(r.parent).or(non_empty(r.parent_commit_id)),
            merge_parent: non_empty(r.merge_parent).or(non_empty(r.merge_parent_commit_id)),
            message: r.message.unwrap_or_default(),
            timestamp: r.timestamp.unwrap_or_default(),
            author_uid: r.author_uid,
            branch: r.branch,
            files: r.files.unwrap_or_default(),
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Canonical<'a> {
    parent: Option<&'a str>,
    merge_parent: Option<&'a str>,
    message: &'a str,
    timestamp: &'a str,
    files: &'a FileMap,
}

/// Current time in the canonical commit format (RFC 3339 UTC, millisecond precision, `Z`).
pub fn now_timestamp() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// Parse any timestamp a client or the server may have written into unix millis.
/// Unparsable → 0 (sorts oldest).
pub fn timestamp_millis(ts: &str) -> i64 {
    use chrono::{DateTime, NaiveDateTime, TimeZone};
    if let Ok(t) = DateTime::parse_from_rfc3339(ts) {
        return t.timestamp_millis();
    }
    // Zone-less ISO local date-time, variable precision.
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(ts, fmt) {
            if let Some(t) = chrono::Local.from_local_datetime(&n).earliest() {
                return t.timestamp_millis();
            }
            return n.and_utc().timestamp_millis();
        }
    }
    0
}

impl Commit {
    /// Build a new commit with a canonical v2 id.
    pub fn new(
        parent: Option<String>,
        merge_parent: Option<String>,
        message: String,
        timestamp: String,
        branch: Option<String>,
        files: FileMap,
    ) -> Self {
        let mut c = Commit {
            id: String::new(),
            parent,
            merge_parent,
            message,
            timestamp,
            author_uid: None,
            branch,
            files,
        };
        c.id = c.canonical_id();
        c
    }

    /// v2 canonical id: sha256 of the compact JSON of parent, mergeParent, message,
    /// timestamp, files (in that order).
    pub fn canonical_id(&self) -> String {
        let c = Canonical {
            parent: self.parent.as_deref(),
            merge_parent: self.merge_parent.as_deref(),
            message: &self.message,
            timestamp: &self.timestamp,
            files: &self.files,
        };
        let bytes = serde_json::to_vec(&c).expect("serializing strings cannot fail");
        sha256_hex(&bytes)
    }

    /// True if the id equals the canonical v2 id.
    pub fn has_canonical_id(&self) -> bool {
        self.id == self.canonical_id()
    }

    /// Parents in order (first parent, merge parent).
    pub fn parents(&self) -> impl Iterator<Item = &str> {
        self.parent
            .iter()
            .chain(self.merge_parent.iter())
            .map(|s| s.as_str())
    }

    /// Timestamp as unix millis (0 if unparsable).
    pub fn time_millis(&self) -> i64 {
        timestamp_millis(&self.timestamp)
    }

    /// Validate every path (§2.5).
    pub fn validate_paths(&self) -> Result<()> {
        for p in self.files.keys() {
            validate_repo_path(p)?;
        }
        Ok(())
    }

    /// Parse commit JSON (lenient).
    pub fn from_json(data: &[u8]) -> std::result::Result<Self, serde_json::Error> {
        serde_json::from_slice(data)
    }

    /// Pretty JSON as written to disk.
    pub fn to_json_pretty(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).expect("serializing commit cannot fail")
    }
}

/// Is `id` safe to use as a file name under `commits/`?
pub fn valid_commit_id_syntax(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// Handle to `.fullrepo/commits`.
#[derive(Debug, Clone)]
pub struct CommitStore {
    dir: PathBuf,
}

impl CommitStore {
    pub fn new(dir: PathBuf) -> Self {
        CommitStore { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn find_file(&self, id: &str) -> Option<PathBuf> {
        if !valid_commit_id_syntax(id) {
            return None;
        }
        let path = self.dir.join(format!("{id}.json"));
        path.is_file().then_some(path)
    }

    /// Does the commit exist on disk?
    pub fn has(&self, id: &str) -> bool {
        self.find_file(id).is_some()
    }

    /// Read `<id>.json`. A missing commit or an id mismatch is
    /// reported as corruption.
    pub fn read(&self, id: &str) -> Result<Commit> {
        let path = self
            .find_file(id)
            .ok_or_else(|| Error::corrupt(format!("missing commit {id}")))?;
        let data = std::fs::read(&path).at(&path)?;
        let mut c = Commit::from_json(&data)
            .map_err(|e| Error::corrupt(format!("cannot parse commit {id}: {e}")))?;
        if c.id.is_empty() {
            c.id = id.to_string();
        } else if c.id != id {
            return Err(Error::corrupt(format!(
                "commit file {} contains id {}",
                path.display(),
                c.id
            )));
        }
        Ok(c)
    }

    /// Write a commit verbatim (keeps its id) atomically as `<id>.json`. Validates paths and
    /// id syntax first. Existing files are left untouched (ids are immutable).
    pub fn write(&self, c: &Commit) -> Result<()> {
        if !valid_commit_id_syntax(&c.id) {
            return Err(Error::corrupt(format!("invalid commit id '{}'", c.id)));
        }
        c.validate_paths()?;
        if self.has(&c.id) {
            return Ok(());
        }
        let path = self.dir.join(format!("{}.json", c.id));
        crate::fsutil::atomic_write(&path, &c.to_json_pretty())
    }

    /// All commit ids present on disk.
    pub fn list_ids(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(Error::io(&self.dir, e)),
        };
        for e in rd {
            let e = e.at(&self.dir)?;
            let Some(name) = e.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            if valid_commit_id_syntax(id) && e.path().is_file() {
                out.push(id.to_string());
            }
        }
        out.sort();
        out.dedup();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_id_is_stable_and_documented_shape() {
        let mut files = FileMap::new();
        files.insert("b.txt".into(), ObjectId::hash_bytes(b"b"));
        files.insert("a.txt".into(), ObjectId::hash_bytes(b"a"));
        let c = Commit::new(
            None,
            None,
            "msg \"q\"".into(),
            "2026-11-22T10:15:30.123Z".into(),
            Some("main".into()),
            files.clone(),
        );
        let expected_json = format!(
            "{{\"parent\":null,\"mergeParent\":null,\"message\":\"msg \\\"q\\\"\",\"timestamp\":\"2026-11-22T10:15:30.123Z\",\"files\":{{\"a.txt\":\"{}\",\"b.txt\":\"{}\"}}}}",
            ObjectId::hash_bytes(b"a"),
            ObjectId::hash_bytes(b"b")
        );
        assert_eq!(c.id, sha256_hex(expected_json.as_bytes()));
        // id, authorUid, branch are not part of the hash
        let mut d = c.clone();
        d.branch = None;
        d.author_uid = Some("u".into());
        assert_eq!(d.canonical_id(), c.id);
    }

    #[test]
    fn reads_v1_field_names_and_unknown_fields() {
        let j = br#"{"id":"x1","parent":null,"parentCommitId":"p0","mergeParent":null,
            "mergeParentCommitId":null,"message":"m","timestamp":"2026-01-04T10:15:30.123456Z",
            "files":{},"somethingNew":1}"#;
        let c = Commit::from_json(j).unwrap();
        assert_eq!(c.parent.as_deref(), Some("p0"));
        assert_eq!(c.merge_parent, None);
        assert!(c.time_millis() > 0);
    }

    #[test]
    fn timestamps() {
        assert_eq!(timestamp_millis("1970-01-01T00:00:01.500Z"), 1500);
        assert!(timestamp_millis("2026-01-04T10:15:30.123456789") > 0);
        assert_eq!(timestamp_millis("garbage"), 0);
        let now = now_timestamp();
        assert_eq!(now.len(), 24, "{now}");
        assert!(now.ends_with('Z'));
    }
}
