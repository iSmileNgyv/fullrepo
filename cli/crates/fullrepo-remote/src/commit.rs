//! Commit JSON as exchanged with the server (§2.3).
//!
//! The commit type is `fullrepo_core::Commit` (lenient reader: unknown fields ignored,
//! `parentCommitId`/`mergeParentCommitId` aliases, `null` message/files read as empty).
//! Commits received from a server additionally go through [`validate_commit`] before they
//! can reach the local repository.

use crate::error::RemoteError;
use crate::id::CommitId;

pub use fullrepo_core::Commit as RemoteCommit;

/// Validate a commit received from (or about to be sent to) a server: id and parent ids
/// must be valid commit ids (safe file names), every path must pass §2.5.
pub fn validate_commit(c: &RemoteCommit) -> Result<(), RemoteError> {
    CommitId::new(c.id.as_str())
        .map_err(|e| RemoteError::Protocol(format!("commit with invalid id: {e}")))?;
    for p in c.parents() {
        CommitId::new(p).map_err(|e| {
            RemoteError::Protocol(format!("commit {} has an invalid parent id: {e}", c.id))
        })?;
    }
    for p in c.files.keys() {
        fullrepo_core::validate_repo_path(p)
            .map_err(|e| RemoteError::InvalidPath(format!("commit {}: {e}", c.id)))?;
    }
    Ok(())
}

/// The commit's id as a [`CommitId`] (only call after [`validate_commit`]).
pub fn commit_id(c: &RemoteCommit) -> Result<CommitId, RemoteError> {
    CommitId::new(c.id.as_str()).map_err(|e| RemoteError::Protocol(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::ObjectId;

    fn h(s: &str) -> String {
        ObjectId::hash_bytes(s.as_bytes()).to_hex()
    }

    #[test]
    fn parses_v2_shape_and_ignores_unknown() {
        let j = format!(
            r#"{{"id":"{}","parent":null,"mergeParent":"{}","message":"m","timestamp":"2026-11-22T10:15:30.123Z",
                "authorUid":"u1","branch":"main","files":{{"a/b":"{}"}},"extra":{{"x":1}}}}"#,
            h("c"),
            h("p"),
            h("blob")
        );
        let c: RemoteCommit = serde_json::from_str(&j).unwrap();
        assert_eq!(c.parent, None);
        assert_eq!(c.merge_parent.as_deref(), Some(h("p").as_str()));
        assert_eq!(c.files.len(), 1);
        assert!(validate_commit(&c).is_ok());
        let back = serde_json::to_value(&c).unwrap();
        assert!(back.get("mergeParent").is_some());
        assert!(back.get("parent").unwrap().is_null());
        assert!(back.get("extra").is_none());
    }

    #[test]
    fn parses_v1_and_v2_field_names() {
        let j = format!(
            r#"{{"id":"123e4567-e89b-12d3-a456-426614174000","parent":"{p}","parentCommitId":"{p}",
                "mergeParent":null,"mergeParentCommitId":"{m}","message":null,"timestamp":"t","files":null}}"#,
            p = h("p"),
            m = h("m")
        );
        let c: RemoteCommit = serde_json::from_str(&j).unwrap();
        assert_eq!(c.parent.unwrap(), h("p"));
        assert_eq!(c.merge_parent.unwrap(), h("m"));
        assert_eq!(c.message, "");
        assert!(c.files.is_empty());
    }

    #[test]
    fn rejects_bad_ids_and_paths() {
        let c: RemoteCommit =
            serde_json::from_str(r#"{"id":"../x","message":"x","timestamp":"t"}"#).unwrap();
        assert!(matches!(validate_commit(&c), Err(RemoteError::Protocol(_))));
        let c: RemoteCommit = serde_json::from_str(r#"{"message":"x"}"#).unwrap();
        assert!(validate_commit(&c).is_err(), "missing id");
        let c: RemoteCommit =
            serde_json::from_str(r#"{"id":"abc","parent":"a/../b","timestamp":"t"}"#).unwrap();
        assert!(validate_commit(&c).is_err());
        let j = format!(
            r#"{{"id":"abc","message":"x","timestamp":"t","files":{{"../evil":"{}"}}}}"#,
            h("b")
        );
        let c: RemoteCommit = serde_json::from_str(&j).unwrap();
        assert!(matches!(
            validate_commit(&c),
            Err(RemoteError::InvalidPath(_))
        ));
        let j = r#"{"id":"abc","files":{"a":"nothex"}}"#;
        assert!(serde_json::from_str::<RemoteCommit>(j).is_err());
    }
}
