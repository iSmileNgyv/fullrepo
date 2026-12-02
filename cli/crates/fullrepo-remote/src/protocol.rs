//! Request/response bodies of the sync endpoints (§6.2) and the API routes the client
//! uses (releases, handshake, auth/self, repository info). Unknown fields are ignored.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::commit::RemoteCommit;
use crate::id::{CommitId, ObjectId};

// ----------------------------------- sync ----------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefsResponse {
    /// Branch → tip. `null` (unborn branch) is tolerated and treated as absent.
    #[serde(default)]
    pub branches: BTreeMap<String, Option<CommitId>>,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub tags: BTreeMap<String, Option<String>>,
}

impl RefsResponse {
    /// Branches that have a tip.
    pub fn tips(&self) -> impl Iterator<Item = (&String, &CommitId)> {
        self.branches
            .iter()
            .filter_map(|(b, t)| t.as_ref().map(|t| (b, t)))
    }

    pub fn tip(&self, branch: &str) -> Option<&CommitId> {
        self.branches.get(branch).and_then(Option::as_ref)
    }
}

#[derive(Debug, Serialize)]
pub struct HashesRequest<'a> {
    pub hashes: &'a [ObjectId],
}

#[derive(Debug, Serialize)]
pub struct IdsRequest<'a> {
    pub ids: &'a [CommitId],
}

#[derive(Debug, Deserialize)]
pub struct MissingObjectsResponse {
    #[serde(default)]
    pub missing: Vec<ObjectId>,
}

#[derive(Debug, Deserialize)]
pub struct MissingCommitsResponse {
    #[serde(default)]
    pub missing: Vec<CommitId>,
}

#[derive(Debug, Serialize)]
pub struct CommitsFetchRequest<'a> {
    pub wants: &'a [CommitId],
    pub haves: &'a [CommitId],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct CommitsFetchResponse {
    #[serde(default)]
    pub commits: Vec<RemoteCommit>,
    /// More commits remain (server-side `limit`); see DESIGN "Decisions (server)" §4.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadResponse {
    #[serde(default)]
    pub stored: u64,
    #[serde(default)]
    pub already_present: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushRequest {
    pub branch: String,
    pub expected_head: Option<CommitId>,
    pub new_head: CommitId,
    pub commits: Vec<RemoteCommit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushResponse {
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub old_head: Option<CommitId>,
    pub new_head: CommitId,
}

// ----------------------------------- API routes ----------------------------------------

/// `GET /api/auth/self` (server `AuthenticatedUser`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfResponse {
    #[serde(default, alias = "userid")]
    pub user_id: Option<i64>,
    #[serde(default)]
    pub user_uid: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    /// Set when the request was authenticated with a personal access token.
    #[serde(default)]
    pub token_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandshakeResponse {
    #[serde(default)]
    pub user: Option<HandshakeUser>,
    #[serde(default)]
    pub repository: Option<HandshakeRepository>,
    #[serde(default)]
    pub permissions: Option<HandshakePermissions>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandshakeUser {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub user_uid: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandshakeRepository {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub repo_key: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub private_repo: bool,
    #[serde(default)]
    pub default_branch: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandshakePermissions {
    #[serde(default)]
    pub can_read: bool,
    #[serde(default)]
    pub can_pull: bool,
    #[serde(default)]
    pub can_push: bool,
    #[serde(default)]
    pub can_create_branch: bool,
    #[serde(default)]
    pub can_delete_branch: bool,
    #[serde(default)]
    pub can_merge: bool,
    #[serde(default)]
    pub can_create_tag: bool,
    #[serde(default)]
    pub can_delete_tag: bool,
    #[serde(default)]
    pub can_manage_repo: bool,
    #[serde(default)]
    pub can_bypass_task_policy: bool,
}

/// `GET /api/repositories/{repoKey}/info`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryInfo {
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub release_enabled: bool,
}

/// `GET /api/repositories/{repoKey}/releases/latest|{version}`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseInfo {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub version_type: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub snapshot_commit_id: Option<CommitId>,
    #[serde(default)]
    pub created_by: Option<String>,
    /// Date-time string; kept as raw JSON.
    #[serde(default)]
    pub created_at: serde_json::Value,
    #[serde(default)]
    pub tasks: Vec<ReleaseTask>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseTask {
    #[serde(default)]
    pub jira_issue_key: Option<String>,
    #[serde(default)]
    pub jira_issue_type: Option<String>,
    #[serde(default)]
    pub version_type: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_tolerates_null_and_tags() {
        let id = ObjectId::hash_bytes(b"c").to_hex();
        let j = format!(
            r#"{{"branches":{{"main":"{id}","empty":null}},"defaultBranch":"main","tags":{{"v1":"{id}"}},"x":1}}"#
        );
        let r: RefsResponse = serde_json::from_str(&j).unwrap();
        assert_eq!(r.tips().count(), 1);
        assert_eq!(r.tip("main").unwrap().as_str(), id);
        assert!(r.tip("empty").is_none());
    }

    #[test]
    fn push_request_shape() {
        let id = CommitId::new("abc").unwrap();
        let req = PushRequest {
            branch: "main".into(),
            expected_head: None,
            new_head: id,
            commits: vec![],
        };
        let v = serde_json::to_value(&req).unwrap();
        assert!(v["expectedHead"].is_null());
        assert_eq!(v["newHead"], "abc");
    }

    #[test]
    fn release_created_at_any_shape() {
        let r: ReleaseInfo = serde_json::from_str(
            r#"{"version":"1.0.0","snapshotCommitId":"abc","createdAt":[2026,11,22,10,0]}"#,
        )
        .unwrap();
        assert_eq!(r.snapshot_commit_id.unwrap().as_str(), "abc");
        let s: SelfResponse =
            serde_json::from_str(r#"{"userId":1,"userUid":"u","email":"e","tokenId":3}"#).unwrap();
        assert_eq!(s.user_uid.as_deref(), Some("u"));
    }
}
