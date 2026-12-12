//! Server-side authoring: one atomic multi-file commit without a client checkout.
//!
//! `POST /api/repositories/{key}/commits` applies upserts/deletes on top of a branch head with
//! optimistic concurrency (`expectedParentCommit`). File content at a ref is already served by
//! `GET /api/repositories/{key}/content/{path}?ref=`.
use crate::{
    audit,
    auth::User,
    branches::{self, missing},
    browse::{branch_name, ensure_writable, load_commit, path_name, save_blob},
    commits::{self, Snapshot},
    error::{ApiError, Input, Result},
    path_rules::PathPolicy,
    repositories::{authorized, check_key, lock, Access},
    rules::{self, Event, Scan, Source},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use base64::Engine;
use fullrepo_core::ObjectId;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const MAX_CHANGES: usize = 5000;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/repositories/{key}/commits", post(create))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    branch: Option<String>,
    /// Required key semantics: absent or null means "the branch must still be empty".
    #[serde(alias = "expected_parent_commit")]
    expected_parent_commit: Option<String>,
    message: Option<String>,
    author: Option<String>,
    changes: Option<Vec<Change>>,
}

#[derive(Deserialize)]
struct Change {
    path: Option<String>,
    action: Option<String>,
    content: Option<String>,
}

pub(crate) enum Op {
    Upsert(Vec<u8>),
    Delete,
}

/// One atomic commit. Workspaces commit through this too, so every check below applies to them.
pub(crate) struct Commit {
    pub branch: String,
    /// `None`: the branch must still be empty.
    pub expected_parent: Option<String>,
    pub message: String,
    pub author: Option<String>,
    pub changes: Vec<(String, Op)>,
}

/// Where `needle` starts if it occurs exactly once, overlapping occurrences included ("abab" is twice
/// in "ababab"); otherwise how often it occurs, counting stops at 2.
pub(crate) fn unique(haystack: &str, needle: &str) -> std::result::Result<usize, usize> {
    let first = haystack.find(needle).ok_or(0usize)?;
    let next = first + needle.chars().next().map_or(1, char::len_utf8);
    match haystack[next..].contains(needle) {
        false => Ok(first),
        true => Err(2),
    }
}

fn decode(content: &str) -> Result<Vec<u8>> {
    base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::general_purpose::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    )
    .decode(content)
    .map_err(|error| ApiError::validation("changes.content", &error.to_string()))
}

fn check_changes(changes: &[(String, Op)]) -> Result<()> {
    if changes.is_empty() {
        return Err(ApiError::validation(
            "changes",
            "At least one change is required",
        ));
    }
    if changes.len() > MAX_CHANGES {
        return Err(ApiError::validation(
            "changes",
            "A commit may contain at most 5000 changes",
        ));
    }
    let mut seen = BTreeSet::new();
    for (path, _) in changes {
        path_name(path)?;
        if !seen.insert(path.as_str()) {
            return Err(ApiError::bad(format!("Duplicate path in changes: {path}")));
        }
    }
    Ok(())
}

fn parse(changes: Vec<Change>) -> Result<Vec<(String, Op)>> {
    let mut result = Vec::with_capacity(changes.len());
    for change in changes {
        let path = change
            .path
            .filter(|path| !path.is_empty())
            .ok_or_else(|| ApiError::validation("changes.path", "Path is required"))?;
        let op = match change.action.as_deref() {
            Some("upsert") => Op::Upsert(decode(change.content.as_deref().ok_or_else(|| {
                ApiError::validation("changes.content", "Content is required for upsert")
            })?)?),
            Some("delete") => Op::Delete,
            _ => {
                return Err(ApiError::validation(
                    "changes.action",
                    "Action must be 'upsert' or 'delete'",
                ))
            }
        };
        result.push((path, op));
    }
    Ok(result)
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Request>,
) -> Result<(StatusCode, Json<Value>)> {
    check_key(&key)?;
    let branch = input
        .branch
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| ApiError::validation("branch", "Branch is required"))?;
    branch_name(&branch)?;
    let message = input
        .message
        .filter(|message| !message.trim().is_empty())
        .ok_or_else(|| ApiError::validation("message", "Message is required"))?;
    let expected_parent = input
        .expected_parent_commit
        .filter(|id| !id.trim().is_empty());
    let changes = parse(
        input
            .changes
            .ok_or_else(|| ApiError::validation("changes", "Changes are required"))?,
    )?;
    let commit = Commit {
        branch,
        expected_parent,
        message,
        author: input.author,
        changes,
    };
    Ok((
        StatusCode::CREATED,
        Json(apply(&state, &user, &key, commit).await?),
    ))
}

/// Checks and stores one commit in one transaction: permission, task branch, protected branch,
/// expected parent, path rules, repository rules and secret scan, then webhooks and audit.
pub(crate) async fn apply(
    state: &AppState,
    user: &User,
    key: &str,
    input: Commit,
) -> Result<Value> {
    let Commit {
        branch,
        expected_parent: expected,
        message,
        author,
        changes,
    } = input;
    branch_name(&branch)?;
    if message.trim().is_empty() {
        return Err(ApiError::validation("message", "Message is required"));
    }
    if message.encode_utf16().count() > 10_000 {
        return Err(ApiError::validation(
            "message",
            "Message must not exceed 10000 characters",
        ));
    }
    if author
        .as_ref()
        .is_some_and(|author| author.encode_utf16().count() > 255)
    {
        return Err(ApiError::validation(
            "author",
            "Author must not exceed 255 characters",
        ));
    }
    check_changes(&changes)?;
    let repo = authorized(&state.pool, user, key, Access::Push).await?;
    user.require_task_branch(&branch)?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    branches::read(&mut *tx, repo.id, &branch)
        .await?
        .ok_or_else(|| missing(&branch))?;
    ensure_writable(&mut tx, repo.id, &branch).await?;
    let current = commits::head(&mut tx, repo.id, &branch).await?;
    if expected != current {
        return Err(ApiError::new(
            409,
            "branch_head_mismatch",
            format!(
                "Branch '{branch}' head is {} but expected {}",
                current.as_deref().unwrap_or("<empty>"),
                expected.as_deref().unwrap_or("<empty>")
            ),
        )
        .with_extra(json!({"currentHead": current, "expectedParentCommit": expected})));
    }
    let mut files = match current.as_deref() {
        Some(head) => {
            load_commit(&mut *tx, repo.id, head)
                .await?
                .ok_or_else(|| ApiError::internal("branch head commit is missing"))?
                .files
        }
        None => Default::default(),
    };
    let mut report = Vec::with_capacity(changes.len());
    let mut changed = Vec::new();
    let mut blobs = Vec::new();
    let mut scans = Vec::new();
    for (path, op) in changes {
        match op {
            Op::Upsert(content) => {
                let id = ObjectId::hash_bytes(&content);
                let hash = id.to_hex();
                if files.get(&path).and_then(Option::as_deref) != Some(hash.as_str()) {
                    changed.push(path.clone());
                    // Larger files are not scanned.
                    if content.len() <= 1 << 20 {
                        scans.push(Scan {
                            path: path.clone(),
                            old: files.get(&path).cloned().flatten(),
                            new: Source::Memory(content.clone()),
                        });
                    }
                }
                blobs.push((id, content));
                files.insert(path.clone(), Some(hash.clone()));
                report.push(json!({"path":path,"action":"upsert","blobHash":hash}));
            }
            Op::Delete => {
                if files.remove(&path).is_none() {
                    return Err(ApiError::bad(format!(
                        "Cannot delete a file that does not exist: {path}"
                    )));
                }
                changed.push(path.clone());
                report.push(json!({"path":path,"action":"delete","blobHash":null}));
            }
        }
    }
    if changed.is_empty() {
        return Err(ApiError::bad("Commit would not change any file"));
    }
    PathPolicy::load(&mut tx, &repo, user)
        .await?
        .check(changed.iter().map(String::as_str))?;
    let commit_id = uuid::Uuid::new_v4().simple().to_string();
    let context = rules::Context {
        event: Event::WebCommit,
        branch: &branch,
        source: None,
        paths: changed.iter().cloned().collect(),
        commits: vec![(commit_id.clone(), message.clone())],
        scans,
    };
    rules::enforce(state, &mut tx, &repo, user, &context).await?;
    for (id, content) in blobs {
        save_blob(state, &mut tx, &repo, &id, content).await?;
    }
    let commit = Snapshot {
        id: commit_id,
        parent: current,
        message: Some(message),
        timestamp: Some(fullrepo_core::commit::now_timestamp()),
        author_uid: Some(author.unwrap_or_else(|| user.user_uid.clone())),
        branch: Some(branch.clone()),
        files,
        ..Snapshot::default()
    };
    commits::save(&mut tx, repo.id, &branch, std::slice::from_ref(&commit)).await?;
    commits::set_head(&mut tx, repo.id, &branch, Some(&commit.id)).await?;
    crate::webhooks::push(
        state,
        &mut tx,
        &repo,
        user,
        &branch,
        commit.parent.as_deref(),
        &commit.id,
        Some(std::slice::from_ref(&commit)),
    )
    .await?;
    tx.commit().await?;
    crate::automations::pushed(state, &repo, &branch, commit.parent.as_deref(), &commit.id);
    audit::allowed(
        &state.pool,
        user,
        Some(repo.id),
        "commit.create",
        &branch,
        json!({"branch":branch,"commit":commit.id,"paths":changed.len()}),
    )
    .await;
    crate::findings::recheck(
        state,
        repo.id,
        &branch,
        commit.parent.as_deref(),
        &commit.id,
    )
    .await;
    crate::docs::recheck(state, &repo, &branch, commit.parent.as_deref(), &commit.id).await;
    Ok(
        json!({"id":commit.id,"parent":commit.parent,"branch":branch,"message":commit.message,
        "authorUid":commit.author_uid,"timestamp":commit.timestamp,"headCommitId":commit.id,
        "fileCount":commit.files.len(),"changes":report}),
    )
}
