//! Identifier types used on the wire.
//!
//! * [`ObjectId`] — re-exported from `fullrepo-core`: SHA-256 blob id (§2.2).
//! * [`CommitId`] — a validated commit id. client commits use a 64-hex SHA-256, server merge
//!   commits use other ids (e.g. UUIDs), so a commit id is a string
//!   checked with `fullrepo_core::commit::valid_commit_id_syntax` (`[A-Za-z0-9_-]{1,128}`, the
//!   same rule as the server). That makes it safe as a file name and URL path segment.
//!   `fullrepo_core::Commit` keeps ids as plain `String`s; this type is used at the protocol
//!   boundary so every id received from a server is validated on deserialization.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use fullrepo_core::ObjectId;

/// Error returned when parsing an id fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error("invalid object id {0:?}: expected 64 lowercase hex characters")]
    InvalidObjectId(String),
    #[error("invalid commit id {0:?}")]
    InvalidCommitId(String),
}

/// Parse a blob id (64 lowercase hex).
pub fn parse_object_id(s: &str) -> Result<ObjectId, IdError> {
    ObjectId::from_hex(s).ok_or_else(|| IdError::InvalidObjectId(s.to_string()))
}

/// Validated commit id.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommitId(String);

impl CommitId {
    pub fn new(s: impl Into<String>) -> Result<Self, IdError> {
        let s = s.into();
        if fullrepo_core::commit::valid_commit_id_syntax(&s) {
            Ok(CommitId(s))
        } else {
            Err(IdError::InvalidCommitId(s))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl From<ObjectId> for CommitId {
    fn from(id: ObjectId) -> Self {
        CommitId(id.to_hex())
    }
}

impl AsRef<str> for CommitId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CommitId({})", self.0)
    }
}

impl FromStr for CommitId {
    type Err = IdError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        CommitId::new(s)
    }
}

impl Serialize for CommitId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for CommitId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        CommitId::new(s).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_id_hex_roundtrip() {
        let id = ObjectId::hash_bytes(b"hello\n");
        assert_eq!(
            id.to_hex(),
            "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03"
        );
        assert_eq!(parse_object_id(&id.to_hex()).unwrap(), id);
        // Server and core both require lowercase.
        assert!(parse_object_id(&id.to_hex().to_uppercase()).is_err());
    }

    #[test]
    fn object_id_rejects_bad_input() {
        assert!(parse_object_id("").is_err());
        assert!(parse_object_id(&"g".repeat(64)).is_err());
        assert!(parse_object_id(&"a".repeat(63)).is_err());
        assert!(parse_object_id(&"a".repeat(65)).is_err());
        assert!(parse_object_id("ä".repeat(32).as_str()).is_err());
    }

    #[test]
    fn commit_id_validation() {
        assert!(CommitId::new("a".repeat(64)).is_ok());
        assert!(CommitId::new("123e4567-e89b-12d3-a456-426614174000").is_ok());
        assert!(CommitId::new("some_id").is_ok());
        for bad in ["", "../x", "a/b", "a.json", "a b", "a\0"] {
            assert!(CommitId::new(bad).is_err(), "{bad:?}");
        }
        assert!(CommitId::new("a".repeat(129)).is_err());
    }

    #[test]
    fn serde_forms() {
        let id = ObjectId::hash_bytes(b"");
        let j = serde_json::to_string(&id).unwrap();
        assert_eq!(j, format!("\"{}\"", id.to_hex()));
        let back: ObjectId = serde_json::from_str(&j).unwrap();
        assert_eq!(back, id);
        assert!(serde_json::from_str::<CommitId>("\"../etc\"").is_err());
    }
}
