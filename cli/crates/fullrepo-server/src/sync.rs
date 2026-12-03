use crate::{
    audit,
    auth::User,
    commits::{self, Graph, Snapshot, Stored},
    error::{ApiError, Input, Result},
    path_rules::{changed_paths, PathPolicy},
    repositories::{authorized, lock, resolve, Access},
    rules::{self, Event, Scan, Source},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    routing::{get, post},
    Json, Router,
};
use fullrepo_core::{
    commit::valid_commit_id_syntax, paths::remote_branch_error, validate_repo_path, ObjectId,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/sync/refs", get(refs))
        .route(
            "/api/repositories/{key}/sync/objects/missing",
            post(missing_objects),
        )
        .route(
            "/api/repositories/{key}/sync/objects/upload",
            post(crate::storage::upload),
        )
        .route(
            "/api/repositories/{key}/sync/objects/download",
            post(crate::storage::download),
        )
        .route(
            "/api/repositories/{key}/sync/commits/missing",
            post(missing_commits),
        )
        .route("/api/repositories/{key}/sync/commits/fetch", post(fetch))
        .route("/api/repositories/{key}/sync/push", post(push))
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(400, "invalid_request", message)
}

#[derive(Deserialize)]
pub struct Hashes {
    hashes: Option<Vec<Option<String>>>,
}

impl Hashes {
    pub fn validate(self) -> Result<Vec<String>> {
        valid_ids(self.hashes, "hashes", false)
    }
}

#[derive(Deserialize)]
struct Ids {
    ids: Option<Vec<Option<String>>>,
}

fn valid_ids(raw: Option<Vec<Option<String>>>, field: &str, commit: bool) -> Result<Vec<String>> {
    let raw = raw.ok_or_else(|| invalid(format!("{field} is required")))?;
    if raw.len() > 10_000 {
        return Err(invalid(format!(
            "{field} has {} entries; at most 10000",
            raw.len()
        )));
    }
    let mut seen = HashSet::new();
    let mut valid = Vec::new();
    for id in raw {
        let checked = id.as_deref().is_some_and(|id| {
            if commit {
                valid_commit_id_syntax(id)
            } else {
                id.parse::<ObjectId>().is_ok()
            }
        });
        if !checked {
            let kind = if commit { "commit" } else { "object" };
            return Err(invalid(format!(
                "Invalid {kind} id in {field}: {}",
                id.as_deref().unwrap_or("null")
            )));
        }
        if let Some(id) = id.filter(|id| seen.insert(id.clone())) {
            valid.push(id);
        }
    }
    Ok(valid)
}

pub async fn branch_refs(pool: &PgPool, repo: i64) -> Result<BTreeMap<String, String>> {
    let branches = sqlx::query_as(
        "SELECT branch,head_commit_id FROM fullrepo_branch_heads
        WHERE repository_id=$1 AND head_commit_id IS NOT NULL AND btrim(head_commit_id)<>''",
    )
    .bind(repo)
    .fetch_all(pool)
    .await?;
    Ok(branches.into_iter().collect())
}

async fn refs(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    Ok(Json(
        json!({"branches":branch_refs(&state.pool,repo.id).await?,"defaultBranch":repo.default_branch,
            "tags":crate::tags::refs(&state.pool,repo.id).await?}),
    ))
}

pub async fn present(
    connection: &mut PgConnection,
    repo: i64,
    ids: &[String],
    commits: bool,
) -> Result<HashSet<String>> {
    let statement = if commits {
        "SELECT commit_id FROM fullrepo_commits WHERE repository_id=$1 AND commit_id=ANY($2)"
    } else {
        "SELECT hash FROM fullrepo_blobs WHERE repository_id=$1 AND hash=ANY($2)"
    };
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let values = sqlx::query_scalar(statement)
        .bind(repo)
        .bind(ids)
        .fetch_all(connection)
        .await?;
    Ok(values.into_iter().collect())
}

async fn missing_objects(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Hashes>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let hashes = input.validate()?;
    let mut connection = state.pool.acquire().await?;
    let existing = present(&mut connection, repo.id, &hashes, false).await?;
    let missing: Vec<_> = hashes
        .into_iter()
        .filter(|id| !existing.contains(id))
        .collect();
    Ok(Json(json!({"missing":missing})))
}

async fn missing_commits(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Ids>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let ids = valid_ids(input.ids, "ids", true)?;
    let mut connection = state.pool.acquire().await?;
    let existing = present(&mut connection, repo.id, &ids, true).await?;
    let missing: Vec<_> = ids
        .into_iter()
        .filter(|id| !existing.contains(id))
        .collect();
    Ok(Json(json!({"missing":missing})))
}

#[derive(Deserialize)]
struct Fetch {
    wants: Option<Vec<Option<String>>>,
    haves: Option<Vec<Option<String>>>,
    limit: Option<i32>,
}

async fn fetch(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Fetch>,
) -> Result<axum::response::Response> {
    use axum::{body::Body, response::IntoResponse};
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let wants = valid_ids(input.wants, "wants", true)?;
    if wants.is_empty() {
        return Err(invalid("wants must not be empty"));
    }
    let haves = valid_ids(Some(input.haves.unwrap_or_default()), "haves", true)?;
    let limit = input
        .limit
        .map(|limit| {
            usize::try_from(limit)
                .ok()
                .filter(|&limit| limit > 0)
                .ok_or_else(|| invalid("limit must be >= 1"))
        })
        .transpose()?
        .unwrap_or(usize::MAX);
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let graph = Graph::load(&mut tx, repo.id).await?;
    let missing: Vec<_> = wants.iter().filter(|id| !graph.contains(id)).collect();
    if !missing.is_empty() {
        return Err(ApiError::new(
            404,
            "commit_not_found",
            format!("{} wanted commit(s) not found", missing.len()),
        )
        .with_extra(json!({"missing":missing})));
    }
    let mut order = graph.topo_missing(&wants, &haves);
    let truncated = order.len() > limit;
    order.truncate(limit);
    let order: Vec<String> = order.into_iter().map(str::to_owned).collect();
    let (sender, receiver) = tokio::sync::mpsc::channel(2);
    tokio::spawn(async move {
        let result = stream_commits(&sender, &mut tx, repo.id, order, truncated).await;
        if let Err(error) = result {
            tracing::error!(?error, "commit fetch failed");
            let _ = sender
                .send(Err(std::io::Error::other("commit fetch failed")))
                .await;
        }
    });
    let stream = futures_util::stream::unfold(receiver, |mut rx| async {
        rx.recv().await.map(|item| (item, rx))
    });
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        Body::from_stream(stream),
    )
        .into_response())
}

async fn stream_commits(
    sender: &tokio::sync::mpsc::Sender<std::io::Result<axum::body::Bytes>>,
    connection: &mut PgConnection,
    repo: i64,
    order: Vec<String>,
    truncated: bool,
) -> Result<()> {
    use axum::body::Bytes;
    use std::io::Write;
    if sender
        .send(Ok(Bytes::from_static(b"{\"commits\":[")))
        .await
        .is_err()
    {
        return Ok(());
    }
    let mut first = true;
    for chunk in order.chunks(500) {
        let rows: Vec<Stored> = sqlx::query_as(&format!(
            "{} WHERE repository_id=$1 AND commit_id=ANY($2)",
            commits::SELECT
        ))
        .bind(repo)
        .bind(chunk)
        .fetch_all(&mut *connection)
        .await?;
        let mut by_id: HashMap<_, _> = rows
            .into_iter()
            .map(|row| (row.commit_id.clone(), row))
            .collect();
        let mut output = Vec::new();
        for id in chunk {
            let snapshot = by_id
                .remove(id)
                .ok_or_else(|| ApiError::internal("commit vanished during fetch"))?
                .snapshot()?;
            if !first {
                output.write_all(b",")?;
            }
            first = false;
            serde_json::to_writer(&mut output, &snapshot).map_err(ApiError::internal)?;
        }
        if sender.send(Ok(Bytes::from(output))).await.is_err() {
            return Ok(());
        }
    }
    let _ = sender
        .send(Ok(Bytes::from(format!("],\"truncated\":{truncated}}}"))))
        .await;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Push {
    branch: Option<String>,
    new_head: Option<String>,
    expected_head: Option<String>,
    commits: Option<Vec<Option<Snapshot>>>,
}

fn invalid_commit(id: Option<&str>, message: impl Into<String>) -> ApiError {
    let error = ApiError::new(422, "invalid_commit", message);
    match id {
        Some(id) => error.with_extra(json!({"commit":id})),
        None => error,
    }
}

fn validate_snapshot(commit: &Snapshot) -> Result<()> {
    let id = commit.id.as_str();
    let error = |message| invalid_commit(Some(id), message);
    if id.trim().is_empty() {
        return Err(invalid_commit(None, "Commit id is empty"));
    }
    if !valid_commit_id_syntax(id) {
        return Err(error("Commit id has invalid format"));
    }
    for (parent, field) in [
        (commit.parent.as_deref(), "parent has invalid format"),
        (
            commit.merge_parent.as_deref(),
            "mergeParent has invalid format",
        ),
    ] {
        if parent.is_some_and(|id| !valid_commit_id_syntax(id)) {
            return Err(error(field));
        }
    }
    if commit
        .message
        .as_ref()
        .is_some_and(|message| message.encode_utf16().count() > 2000)
    {
        return Err(error("message longer than 2000 characters"));
    }
    if commit
        .message
        .as_ref()
        .is_some_and(|message| message.contains('\0'))
    {
        return Err(error("message contains NUL"));
    }
    for (field, len, message) in [
        (&commit.timestamp, 64, "timestamp too long"),
        (&commit.author_uid, 255, "authorUid too long"),
        (&commit.branch, 255, "branch field invalid"),
    ] {
        if field
            .as_ref()
            .is_some_and(|value| value.encode_utf16().count() > len || value.contains('\0'))
        {
            return Err(error(message));
        }
    }
    if commit
        .branch
        .as_ref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(error("branch field invalid"));
    }
    Ok(())
}

async fn push(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Push>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let branch = input.branch.as_deref().unwrap_or("");
    if let Some(reason) = remote_branch_error(branch) {
        return Err(ApiError::new(
            400,
            "invalid_branch",
            format!(
                "Invalid branch name '{}': {reason}",
                input.branch.as_deref().unwrap_or("null")
            ),
        ));
    }
    user.require_task_branch(branch)?;
    let new_head = input
        .new_head
        .filter(|id| valid_commit_id_syntax(id))
        .ok_or_else(|| invalid("newHead must be a commit id"))?;
    let expected = input.expected_head.filter(|id| !id.trim().is_empty());
    if expected
        .as_ref()
        .is_some_and(|id| !valid_commit_id_syntax(id))
    {
        return Err(invalid("expectedHead must be a commit id or null"));
    }
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    crate::browse::ensure_writable(&mut tx, repo.id, branch).await?;
    let current = commits::head(&mut tx, repo.id, branch).await?;
    let conflict = |message| {
        ApiError::new(409, "non_fast_forward", message).with_extra(json!({"currentHead":current}))
    };
    if expected != current {
        return Err(conflict(format!(
            "Remote branch '{branch}' is at {}, not {}; fetch/pull first",
            current.as_deref().unwrap_or("<none>"),
            expected.as_deref().unwrap_or("<none>")
        )));
    }

    let mut batch = Vec::new();
    let mut batch_ids = HashSet::new();
    let mut blobs = BTreeSet::new();
    let mut referenced = BTreeSet::from([new_head.clone()]);
    for commit in input.commits.unwrap_or_default() {
        let mut commit = commit.ok_or_else(|| invalid_commit(None, "Commit entry is null"))?;
        commit.parent = commit.parent.filter(|id| !id.trim().is_empty());
        commit.merge_parent = commit.merge_parent.filter(|id| !id.trim().is_empty());
        validate_snapshot(&commit)?;
        if !batch_ids.insert(commit.id.clone()) {
            return Err(invalid_commit(
                Some(&commit.id),
                format!("Commit {} appears twice in the batch", commit.id),
            ));
        }
        for (path, blob) in &commit.files {
            validate_repo_path(path).map_err(|reason| {
                ApiError::new(
                    422,
                    "invalid_path",
                    format!("Commit {} has invalid path '{path}': {reason}", commit.id),
                )
                .with_extra(json!({"commit":commit.id,"path":path}))
            })?;
            let blob = blob
                .as_ref()
                .filter(|blob| !blob.trim().is_empty())
                .ok_or_else(|| {
                    invalid_commit(
                        Some(&commit.id),
                        format!("Commit {} has no blob id for '{path}'", commit.id),
                    )
                })?;
            blobs.insert(blob.clone());
        }
        referenced.extend(commit.parents().map(str::to_owned));
        referenced.insert(commit.id.clone());
        batch.push(commit);
    }
    let blobs: Vec<_> = blobs.into_iter().collect();
    let found = present(&mut tx, repo.id, &blobs, false).await?;
    let missing: Vec<_> = blobs
        .into_iter()
        .filter(|hash| !found.contains(hash))
        .collect();
    if !missing.is_empty() {
        return Err(ApiError::new(
            422,
            "missing_objects",
            format!(
                "{} referenced blob(s) are not on the server; upload them first",
                missing.len()
            ),
        )
        .with_extra(json!({"missing":missing})));
    }
    let found = present(
        &mut tx,
        repo.id,
        &referenced.into_iter().collect::<Vec<_>>(),
        true,
    )
    .await?;
    let mut seen = HashSet::new();
    let mut missing = Vec::new();
    let mut missing_seen = HashSet::new();
    for commit in &batch {
        for parent in commit.parents() {
            if !seen.contains(parent) && !found.contains(parent) && missing_seen.insert(parent) {
                missing.push(parent);
            }
        }
        seen.insert(commit.id.as_str());
    }
    if !missing.is_empty() {
        return Err(ApiError::new(
            422,
            "missing_parents",
            format!(
                "{} parent commit(s) are neither on the server nor earlier in the batch",
                missing.len()
            ),
        )
        .with_extra(json!({"missing":missing})));
    }
    if !batch_ids.contains(&new_head) && !found.contains(&new_head) {
        return Err(conflict(format!(
            "newHead {new_head} is neither in the batch nor on the server"
        )));
    }
    batch.retain(|commit| !found.contains(&commit.id));
    if user.task_repository_id.is_some() {
        let (permissions, _) = resolve(&mut tx, &user, &repo).await?;
        if !permissions.allows(Access::Push) {
            return Err(ApiError::forbidden("Push access denied"));
        }
        if current.is_none()
            && branch != repo.default_branch
            && !permissions.allows(Access::CreateBranch)
        {
            return Err(ApiError::forbidden("Create branch access denied"));
        }
        if batch.iter().any(|commit| commit.merge_parent.is_some())
            && !permissions.allows(Access::Merge)
        {
            return Err(ApiError::forbidden("Merge access denied"));
        }
    }
    // The pusher is the author of every new commit (`authorUid` is not part of the commit id).
    for commit in &mut batch {
        commit.author_uid = Some(user.user_uid.clone());
    }
    if let Some(expected) = expected.as_deref().filter(|id| *id != new_head) {
        let mut graph = Graph::default();
        graph.insert(expected.to_owned(), None, None);
        for commit in &batch {
            graph.insert(
                commit.id.clone(),
                commit.parent.clone(),
                commit.merge_parent.clone(),
            );
        }
        if !graph.ancestors([new_head.as_str()]).contains(expected) {
            let mut graph = Graph::load(&mut tx, repo.id).await?;
            for commit in &batch {
                graph.insert(
                    commit.id.clone(),
                    commit.parent.clone(),
                    commit.merge_parent.clone(),
                );
            }
            if !graph.ancestors([new_head.as_str()]).contains(expected) {
                return Err(conflict(format!(
                    "newHead {new_head} does not descend from {expected}"
                )));
            }
        }
    }
    let policy = PathPolicy::load(&mut tx, &repo, &user).await?;
    let changes = check_push_paths(
        &mut tx,
        repo.id,
        &policy,
        &batch,
        expected.as_deref(),
        &new_head,
    )
    .await?;
    let paths = changes.paths.len();
    let context = rules::Context {
        event: Event::Push,
        branch,
        source: None,
        paths: changes.paths,
        commits: batch
            .iter()
            .map(|commit| {
                (
                    commit.id.clone(),
                    commit.message.clone().unwrap_or_default(),
                )
            })
            .collect(),
        scans: changes.scans,
    };
    rules::enforce(&state, &mut tx, &repo, &user, &context).await?;
    commits::save(&mut tx, repo.id, branch, &batch).await?;
    commits::set_head(&mut tx, repo.id, branch, Some(&new_head)).await?;
    crate::webhooks::push(
        &state,
        &mut tx,
        &repo,
        &user,
        branch,
        current.as_deref(),
        &new_head,
        Some(&batch),
    )
    .await?;
    tx.commit().await?;
    crate::automations::pushed(&state, &repo, branch, current.as_deref(), &new_head);
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "push",
        branch,
        json!({"branch":branch,"from":current,"to":new_head,"commits":batch.len(),"paths":paths}),
    )
    .await;
    crate::findings::recheck(&state, repo.id, branch, current.as_deref(), &new_head).await;
    crate::docs::recheck(&state, &repo, branch, current.as_deref(), &new_head).await;
    Ok(Json(
        json!({"branch":branch,"oldHead":current,"newHead":new_head}),
    ))
}

struct PushChanges {
    paths: BTreeSet<String>,
    scans: Vec<Scan>,
}

async fn check_push_paths(
    conn: &mut PgConnection,
    repo: i64,
    policy: &PathPolicy,
    batch: &[Snapshot],
    expected: Option<&str>,
    new_head: &str,
) -> Result<PushChanges> {
    let new: HashMap<_, _> = batch
        .iter()
        .map(|commit| (commit.id.as_str(), &commit.files))
        .collect();
    let head_moved = expected.filter(|id| *id != new_head);
    let stored_ids: Vec<_> = batch
        .iter()
        .filter_map(|commit| commit.parent.as_deref())
        .chain(head_moved.into_iter().flat_map(|id| [id, new_head]))
        .filter(|id| !new.contains_key(id))
        .collect();
    let mut stored = HashMap::new();
    if !stored_ids.is_empty() {
        let query = format!(
            "{} WHERE repository_id=$1 AND commit_id=ANY($2)",
            commits::SELECT
        );
        let mut rows = sqlx::query_as::<_, Stored>(&query)
            .bind(repo)
            .bind(&stored_ids)
            .fetch(conn);
        use futures_util::TryStreamExt;
        while let Some(row) = rows.try_next().await? {
            let commit = row.snapshot()?;
            stored.insert(commit.id, commit.files);
        }
    }
    let files = |id| {
        new.get(id)
            .copied()
            .or_else(|| stored.get(id))
            .ok_or_else(|| ApiError::internal(format!("Missing snapshot {id} during push")))
    };
    let empty = BTreeMap::new();
    let mut changed = BTreeSet::new();
    let mut scans = Vec::new();
    for commit in batch {
        let before = commit
            .parent
            .as_deref()
            .map(files)
            .transpose()?
            .unwrap_or(&empty);
        for path in changed_paths(before, &commit.files) {
            changed.insert(path);
            if let Some(Some(hash)) = commit.files.get(path) {
                scans.push(Scan {
                    path: path.to_owned(),
                    old: before.get(path).cloned().flatten(),
                    new: Source::Stored(hash.clone()),
                });
            }
        }
    }
    // A ref update can introduce changes using already stored commits or a second-parent edge.
    if let Some(old_head) = head_moved {
        changed.extend(changed_paths(files(old_head)?, files(new_head)?));
    }
    if policy.restricted() {
        policy.check(changed.iter().copied())?;
    }
    Ok(PushChanges {
        paths: changed.into_iter().map(str::to_owned).collect(),
        scans,
    })
}
