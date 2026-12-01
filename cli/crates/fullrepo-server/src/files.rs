use crate::{
    api_date,
    auth::User,
    branches,
    commits::Snapshot,
    error::{ApiError, Params, Result},
    merge,
    repositories::{authorized, check_key, Access, Repository},
    storage::{self, storage_path},
    v1::{branch_name, load_commit, path_name, valid_ref},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use fullrepo_core::{
    commit::valid_commit_id_syntax,
    line_merge::{is_binary, line_changes, LineChange},
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::HashSet;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/history/{*path}", get(history_path))
        .route("/api/repositories/{key}/history", get(history_query))
        .route("/api/repositories/{key}/history/", get(history_query))
        .route(
            "/api/repositories/{key}/files/{path}/history",
            get(history_path),
        )
        .route("/api/repositories/{key}/blame/{*path}", get(blame_path))
        .route("/api/repositories/{key}/blame", get(blame_query))
        .route("/api/repositories/{key}/blame/", get(blame_query))
        .route(
            "/api/repositories/{key}/files/{path}/blame",
            get(blame_path),
        )
        .route("/api/repositories/{key}/content/{*path}", get(content))
        .route(
            "/api/repositories/{key}/content/",
            get(|| async { missing_path() }),
        )
}

pub async fn ref_exists(pool: &PgPool, repo: i64, name: &str) -> Result<bool> {
    if valid_ref(name).is_err() {
        return Ok(false);
    }
    let exists = commit_exists(pool, repo, name).await?;
    Ok(exists
        || branches::read(pool, repo, name).await?.is_some()
        || crate::tags::resolve(pool, repo, name).await?.is_some())
}

async fn commit_exists(pool: &PgPool, repo: i64, name: &str) -> Result<bool> {
    if !valid_commit_id_syntax(name) {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_commits WHERE repository_id=$1 AND commit_id=$2)",
    )
    .bind(repo)
    .bind(name)
    .fetch_one(pool)
    .await?)
}

pub async fn resolve(pool: &PgPool, repo: i64, name: &str) -> Result<String> {
    valid_ref(name)?;
    if commit_exists(pool, repo, name).await? {
        return Ok(name.to_owned());
    }
    match branches::read(pool, repo, name).await? {
        Some(head) => head
            .head_commit_id
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| merge::operation(format!("Branch has no commits: {name}"))),
        None => crate::tags::resolve(pool, repo, name)
            .await?
            .ok_or_else(|| missing_ref(name)),
    }
}

fn missing_ref(name: &str) -> ApiError {
    ApiError::new(404, "REF_NOT_FOUND", format!("Reference not found: {name}"))
}

fn missing_file(path: &str, reference: &str) -> ApiError {
    ApiError::new(
        404,
        "FILE_NOT_FOUND",
        format!("File not found: {path} (at {reference})"),
    )
}

pub async fn read_blob(state: &AppState, repo: i64, hash: &str) -> Result<Vec<u8>> {
    let mut objects = storage::blobs(&state.pool, repo, &[hash.to_owned()]).await?;
    let object = objects.remove(hash).ok_or_else(|| {
        ApiError::new(
            500,
            "RUNTIME_ERROR",
            format!("An error occurred: Blob missing from storage: {hash}"),
        )
    })?;
    let path = storage_path(
        &state.config.fullrepo.storage.local.base_path,
        &object.storage_path,
    )?;
    Ok(tokio::fs::read(path).await?)
}

async fn open(
    state: &AppState,
    repo: &Repository,
    path: &str,
    reference: &str,
    raw: bool,
) -> Result<(Snapshot, String, Vec<u8>)> {
    path_name(path)?;
    let id = resolve(&state.pool, repo.id, reference).await?;
    let commit = load_commit(&state.pool, repo.id, &id)
        .await?
        .ok_or_else(|| {
            if raw {
                missing_ref(reference)
            } else {
                merge::operation(format!("Commit not found: {id}"))
            }
        })?;
    let hash = commit
        .files
        .get(path)
        .and_then(Option::as_ref)
        .cloned()
        .ok_or_else(|| missing_file(path, reference))?;
    let data = read_blob(state, repo.id, &hash).await?;
    Ok((commit, hash, data))
}

#[derive(Default, Deserialize)]
struct Options {
    path: Option<String>,
    branch: Option<String>,
    commit: Option<String>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    limit: Option<i32>,
}

async fn content(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, path)): Path<(String, String)>,
    Params(query): Params<Options>,
) -> Result<Response> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let reference = query.reference.as_deref().unwrap_or(&repo.default_branch);
    let (commit, hash, bytes) = open(&state, &repo, &path, reference, true).await?;
    let mut response =
        ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response();
    response.headers_mut().insert(
        "x-fullrepo-commit",
        HeaderValue::from_str(&commit.id).map_err(ApiError::internal)?,
    );
    response.headers_mut().insert(
        "x-fullrepo-blob",
        HeaderValue::from_str(&hash).map_err(ApiError::internal)?,
    );
    Ok(response)
}

async fn blame_path(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, path)): Path<(String, String)>,
    Params(query): Params<Options>,
) -> Result<Json<Value>> {
    blame(&state, &user, &key, &path, query.commit.as_deref()).await
}

async fn blame_query(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<Options>,
) -> Result<Json<Value>> {
    let path = query.path.as_deref().ok_or_else(missing_path)?;
    blame(&state, &user, &key, path, query.commit.as_deref()).await
}

fn missing_path() -> ApiError {
    ApiError::missing_query("path")
}

async fn blame(
    state: &AppState,
    user: &User,
    key: &str,
    path: &str,
    reference: Option<&str>,
) -> Result<Json<Value>> {
    check_key(key)?;
    let repo = authorized(&state.pool, user, key, Access::Read).await?;
    let (commit, _, bytes) = open(
        state,
        &repo,
        path,
        reference.unwrap_or(&repo.default_branch),
        false,
    )
    .await?;
    let binary = is_binary(&bytes);
    let lines: Vec<_> = if binary {
        Vec::new()
    } else {
        let raw = commit.message.as_deref().unwrap_or_default();
        let message = if raw.encode_utf16().count() > 50 {
            let partial: Vec<_> = raw.encode_utf16().take(47).collect();
            format!("{}...", String::from_utf16_lossy(&partial))
        } else {
            raw.to_owned()
        };
        String::from_utf8_lossy(&bytes).lines().enumerate().map(|(index,line)| {
            json!({"lineNumber":index+1,"commitId":commit.id,"commitMessage":message,"author":"Unknown",
                "timestamp":commit.timestamp,"content":line,"age":0})
        }).collect()
    };
    let unique = usize::from(!lines.is_empty());
    Ok(Json(
        json!({"filePath":path,"repoKey":key,"commitId":commit.id,"branch":commit.branch,"totalLines":lines.len(),
        "lines":lines,"binary":binary,"uniqueCommits":unique,"uniqueAuthors":unique}),
    ))
}

async fn history_path(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, path)): Path<(String, String)>,
    Params(query): Params<Options>,
) -> Result<Json<Value>> {
    history(&state, &user, &key, &path, query).await
}

async fn history_query(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(mut query): Params<Options>,
) -> Result<Json<Value>> {
    let path = query.path.take().ok_or_else(missing_path)?;
    history(&state, &user, &key, &path, query).await
}

async fn history(
    state: &AppState,
    user: &User,
    key: &str,
    path: &str,
    query: Options,
) -> Result<Json<Value>> {
    check_key(key)?;
    let repo = authorized(&state.pool, user, key, Access::Read).await?;
    path_name(path)?;
    let branch = query.branch.as_deref().unwrap_or(&repo.default_branch);
    branch_name(branch)?;
    let head = branches::read(&state.pool, repo.id, branch)
        .await?
        .ok_or_else(|| branches::missing(branch))?
        .head_commit_id
        .ok_or_else(|| merge::operation(format!("Branch has no commits: {branch}")))?;
    let mut current = load_commit(&state.pool, repo.id, &head)
        .await?
        .ok_or_else(|| merge::operation("HEAD commit not found"))?;
    let blob = current.files.get(path).and_then(Option::as_ref).cloned();
    let exists = blob.is_some();
    let mut found = exists;
    let mut visited = HashSet::new();
    let mut entries = Vec::new();
    let limit = query.limit.unwrap_or(100).max(0) as usize;
    while (entries.len() < limit || !found) && visited.insert(current.id.clone()) {
        let parent = match current.parent.as_deref() {
            Some(id) => load_commit(&state.pool, repo.id, id).await?,
            None => None,
        };
        let old = parent
            .as_ref()
            .and_then(|commit| commit.files.get(path))
            .and_then(Option::as_deref);
        let new = current.files.get(path).and_then(Option::as_deref);
        found |= old.is_some() || new.is_some();
        if old != new && entries.len() < limit {
            let (kind, changes) = match (old, new) {
                (Some(old), Some(new)) => (
                    "MODIFIED",
                    Some(count_changes(state, repo.id, old, new).await),
                ),
                (None, Some(_)) => ("ADDED", None),
                _ => ("DELETED", None),
            };
            entries.push(json!({"commitId":current.id,"message":current.message,"author":"Unknown","timestamp":current.timestamp,
                "branch":current.branch,"changeType":kind,"oldPath":path,"newPath":path,"blobHash":new,
                "linesAdded":changes.map(|change| change.0),"linesDeleted":changes.map(|change| change.1),"createdAt":current.created_at.map(api_date::format)}));
        }
        let Some(parent) = parent else { break };
        current = parent;
    }
    if !found {
        return Err(missing_file(path, branch));
    }
    Ok(Json(
        json!({"filePath":path,"repoKey":key,"totalCommits":entries.len(),"commits":entries,"exists":exists,"currentBlobHash":blob}),
    ))
}

async fn count_changes(state: &AppState, repo: i64, old: &str, new: &str) -> (usize, usize) {
    let (Ok(old), Ok(new)) = tokio::join!(read_blob(state, repo, old), read_blob(state, repo, new))
    else {
        return (0, 0);
    };
    if is_binary(&old) || is_binary(&new) {
        return (0, 0);
    }
    tokio::task::spawn_blocking(move || {
        let old = String::from_utf8_lossy(&old);
        let new = String::from_utf8_lossy(&new);
        let old: Vec<_> = old.lines().collect();
        let new: Vec<_> = new.lines().collect();
        let mut added = 0;
        let mut deleted = 0;
        for change in line_changes(&old, &new) {
            match change {
                LineChange::Insert => added += 1,
                LineChange::Delete => deleted += 1,
                LineChange::Equal => {}
            }
        }
        (added, deleted)
    })
    .await
    .unwrap_or_default()
}
