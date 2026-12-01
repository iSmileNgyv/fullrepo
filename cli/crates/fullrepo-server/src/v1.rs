use crate::{
    auth::{now, User},
    commits::{self, Snapshot, Stored},
    error::{ApiError, Input, Params, Result},
    repositories::{authorized, lock, Access, Repository},
    storage::{self, storage_path},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use fullrepo_core::{
    commit::valid_commit_id_syntax, paths::remote_branch_error, validate_repo_path, ObjectId,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::{BTreeMap, HashSet};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/push", post(push))
        .route("/api/repositories/{key}/refs", get(refs))
        .route("/api/repositories/{key}/commits", get(history))
        .route("/api/repositories/{key}/commits/{id}", get(commit))
        .route("/api/repositories/{key}/objects/batch", post(batch))
        .route("/api/repositories/{key}/blobs/{hash}", get(blob))
        .route("/api/repositories/{key}/tree", get(tree))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Push {
    branch: Option<String>,
    base_commit_id: Option<String>,
    new_commit: Option<Value>,
    blobs: Option<PushBlobs>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PushBlobs {
    Map(BTreeMap<String, Option<String>>),
    Empty([(); 0]),
}

async fn push(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Push>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let branch = input
        .branch
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| ApiError::bad("Branch is required for push"))?;
    branch_name(&branch)?;
    let mut payload = input
        .new_commit
        .ok_or_else(|| ApiError::bad("newCommit is required for push"))?;
    if let Some(payload) = payload.as_object_mut() {
        for (name, alias) in [
            ("parent", "parentCommitId"),
            ("mergeParent", "mergeParentCommitId"),
        ] {
            if let Some(value) = payload.remove(alias) {
                payload.entry(name).or_insert(value);
            }
        }
        if payload.get("id").is_some_and(Value::is_null) {
            payload.remove("id");
        }
        // PHP serializes an empty associative array as [] unless explicitly cast.
        if let Some(files) = payload.get_mut("files") {
            if files.as_array().is_some_and(Vec::is_empty) {
                *files = json!({});
            }
        }
    }
    let mut commit: Snapshot = serde_json::from_value(payload)
        .map_err(|error| ApiError::bad(format!("Invalid newCommit: {error}")))?;
    if commit.id.trim().is_empty() {
        return Err(ApiError::bad("newCommit.id is required"));
    }
    for path in commit.files.keys() {
        path_name(path)?;
    }
    commit.parent = commit.parent.filter(|id| !id.trim().is_empty());
    commit.merge_parent = commit.merge_parent.filter(|id| !id.trim().is_empty());
    commit.branch = Some(branch.clone());
    if commit
        .timestamp
        .as_ref()
        .is_none_or(|value| value.trim().is_empty())
    {
        commit.timestamp =
            Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true));
    }
    let expected = input.base_commit_id.filter(|id| !id.trim().is_empty());
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    ensure_writable(&mut tx, repo.id, &branch).await?;
    let current = commits::head(&mut tx, repo.id, &branch).await?;
    if expected != current {
        return Err(ApiError::new(409,"NON_FAST_FORWARD",format!(
            "Push rejected for branch '{branch}': expected head {} but remote is at {}. Pull the remote changes and merge them before pushing again.",
            expected.as_deref().unwrap_or("<empty>"),current.as_deref().unwrap_or("<empty>"))));
    }
    let blobs = match input.blobs {
        Some(PushBlobs::Map(blobs)) => blobs,
        Some(PushBlobs::Empty([])) | None => BTreeMap::new(),
    };
    for (hash, encoded) in blobs {
        if hash.trim().is_empty() {
            continue;
        }
        let id = hash
            .parse::<ObjectId>()
            .map_err(|_| ApiError::bad(format!("Invalid blob hash: {hash}")))?;
        let content = base64::engine::GeneralPurpose::new(
            &base64::alphabet::STANDARD,
            base64::engine::general_purpose::GeneralPurposeConfig::new()
                .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
        )
        .decode(encoded.as_deref().unwrap_or_default())
        .map_err(|error| ApiError::bad(error.to_string()))?;
        save_blob(&state, &mut tx, &repo, &id, content).await?;
    }
    if state.config.fullrepo.gc.enabled {
        let hashes: Vec<_> = commit.files.values().flatten().cloned().collect();
        let present = crate::v2::present(&mut tx, repo.id, &hashes, false).await?;
        if hashes.iter().any(|hash| !present.contains(hash))
            || commit.files.values().any(Option::is_none)
        {
            return Err(ApiError::bad(
                "Push references missing blobs; upload them before pushing",
            ));
        }
    }
    let id = commit.id.clone();
    if crate::v2::present(&mut tx, repo.id, std::slice::from_ref(&id), true)
        .await?
        .is_empty()
    {
        commits::save(&mut tx, repo.id, &branch, &[commit]).await?;
    }
    commits::set_head(&mut tx, repo.id, &branch, Some(&id)).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"branch":branch,"newHeadCommitId":id,"fastForward":true}),
    ))
}

/// Server-side write guards shared by every endpoint that advances a branch.
pub async fn ensure_writable(conn: &mut sqlx::PgConnection, repo: i64, branch: &str) -> Result<()> {
    let (default_branch,release,mode): (String,bool,String) = sqlx::query_as(
        "SELECT r.default_branch,coalesce(s.release_enabled,false),r.versioning_mode FROM fullrepo_repositories r
         LEFT JOIN fullrepo_repository_settings s ON s.repository_id=r.id WHERE r.id=$1")
        .bind(repo).fetch_one(conn).await?;
    if release && branch == default_branch {
        return Err(ApiError::forbidden(
            "Default branch is protected while release mode is enabled",
        ));
    }
    if mode != "PROJECT" {
        return Err(ApiError::bad(format!(
            "Versioning mode {mode} is not available yet; use PROJECT."
        )));
    }
    Ok(())
}

pub async fn save_blob(
    state: &AppState,
    connection: &mut sqlx::PgConnection,
    repo: &Repository,
    id: &ObjectId,
    content: Vec<u8>,
) -> Result<()> {
    if ObjectId::hash_bytes(&content) != *id {
        return Err(ApiError::bad(format!(
            "Blob content does not match hash: {id}"
        )));
    }
    let hash = id.to_hex();
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_blobs WHERE repository_id=$1 AND hash=$2)",
    )
    .bind(repo.id)
    .bind(&hash)
    .fetch_one(&mut *connection)
    .await?;
    if exists {
        sqlx::query(
            "UPDATE fullrepo_blobs SET last_uploaded_at=$3 WHERE repository_id=$1 AND hash=$2",
        )
        .bind(repo.id)
        .bind(hash)
        .bind(now())
        .execute(connection)
        .await?;
        return Ok(());
    }
    let relative = storage::relative(&repo.key, id);
    let copy = relative.clone();
    let base = state.config.fullrepo.storage.local.base_path.clone();
    let size = content.len() as i64;
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let target = storage_path(&base, &copy)?;
        let staging = base.join(".staging");
        std::fs::create_dir_all(&staging)?;
        let dirname = target
            .parent()
            .ok_or_else(|| ApiError::internal("missing blob directory"))?;
        std::fs::create_dir_all(dirname)?;
        let mut temp = tempfile::Builder::new()
            .prefix(".tmp-")
            .tempfile_in(staging)?;
        temp.write_all(&content)?;
        temp.persist(&target).map_err(ApiError::internal)?;
        storage::persist_pack(&base, &[target])?;
        Ok::<_, ApiError>(())
    })
    .await
    .map_err(ApiError::internal)??;
    sqlx::query("INSERT INTO fullrepo_blobs (repository_id,hash,storage_type,storage_path,content_type,content_size,created_at)
        VALUES ($1,$2,'LOCAL',$3,'application/octet-stream',$4,$5)")
        .bind(repo.id).bind(hash).bind(relative).bind(size).bind(now()).execute(connection).await?;
    Ok(())
}

async fn refs(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut refs = json!({
        "defaultBranch": repo.default_branch,
        "branches": crate::v2::branch_refs(&state.pool, repo.id).await?,
    });
    let tags = crate::tags::refs(&state.pool, repo.id).await?;
    // Repositories without tags answer without a `tags` key.
    if !tags.is_empty() {
        refs["tags"] = json!(tags);
    }
    Ok(Json(refs))
}

pub fn branch_name(name: &str) -> Result<()> {
    if let Some(reason) = remote_branch_error(name) {
        return Err(ApiError::bad(format!(
            "Invalid branch name '{name}': {reason}"
        )));
    }
    Ok(())
}

pub fn path_name(path: &str) -> Result<()> {
    validate_repo_path(path).map_err(|error| {
        let reason = match &error {
            fullrepo_core::Error::InvalidPath { reason, .. } => *reason,
            _ => "invalid path",
        };
        ApiError::bad(format!("Invalid path '{path}': {reason}"))
    })
}

pub fn commit_id(id: &str) -> Result<()> {
    if !valid_commit_id_syntax(id) {
        return Err(ApiError::bad(format!("Invalid commit id: {id}")));
    }
    Ok(())
}

pub async fn load_commit<'a>(
    pool: impl sqlx::PgExecutor<'a>,
    repo: i64,
    id: &str,
) -> Result<Option<Snapshot>> {
    sqlx::query_as::<_, Stored>(&format!(
        "{} WHERE repository_id=$1 AND commit_id=$2",
        commits::SELECT
    ))
    .bind(repo)
    .bind(id)
    .fetch_optional(pool)
    .await?
    .map(Stored::snapshot)
    .transpose()
}

pub fn commit_not_found(id: &str) -> ApiError {
    ApiError::new(404, "COMMIT_NOT_FOUND", format!("Commit not found: {id}"))
}

fn url(key: &str, hash: Option<&str>) -> String {
    format!("/api/repositories/{key}/blobs/{}", hash.unwrap_or("null"))
}

fn wire_snapshot(commit: Snapshot, key: &str, include_files: bool) -> Value {
    let details = if include_files && !commit.files.is_empty() {
        Some(commit.files.iter().map(|(path,hash)| json!({"path":path,"blobHash":hash,"url":url(key,hash.as_deref())})).collect::<Vec<_>>())
    } else {
        None
    };
    json!({"id":commit.id,"parent":commit.parent,"mergeParent":commit.merge_parent,"authorUid":commit.author_uid,
        "branch":commit.branch,"message":commit.message,"timestamp":commit.timestamp,"files":commit.files,"fileEntries":details})
}

async fn commit(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let commit = load_commit_or_tag(&state.pool, repo.id, &id).await?;
    Ok(Json(wire_snapshot(commit, &key, true)))
}

pub async fn load_commit_or_tag(pool: &PgPool, repo: i64, reference: &str) -> Result<Snapshot> {
    let validation = commit_id(reference);
    if validation.is_ok() {
        if let Some(commit) = load_commit(pool, repo, reference).await? {
            return Ok(commit);
        }
    }
    if remote_branch_error(reference).is_none() {
        if let Some(id) = crate::tags::resolve(pool, repo, reference).await? {
            return load_commit(pool, repo, &id)
                .await?
                .ok_or_else(|| commit_not_found(&id));
        }
    }
    validation?;
    Err(commit_not_found(reference))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct History {
    branch: Option<String>,
    limit: Option<i32>,
    from_commit: Option<String>,
}

async fn history(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<History>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let branch = query
        .branch
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or("main");
    branch_name(branch)?;
    let mut cursor = if let Some(from) = query.from_commit {
        commit_id(&from)?;
        Some(from)
    } else {
        branch_tip(&state.pool, repo.id, branch)
            .await?
            .ok_or_else(|| ApiError::bad(format!("Branch not found: {branch}")))?
    };
    let mut visited = HashSet::new();
    let mut commits = Vec::new();
    for _ in 0..query.limit.unwrap_or(100) {
        let Some(id) = cursor.as_deref() else { break };
        if !visited.insert(id.to_owned()) {
            break;
        }
        let Some(commit) = load_commit(&state.pool, repo.id, id).await? else {
            break;
        };
        cursor = commit.parent.clone();
        commits.push(wire_snapshot(commit, &key, false));
    }
    Ok(Json(json!({"commits":commits,"hasMore":cursor.is_some()})))
}

#[derive(Deserialize)]
struct Batch {
    hashes: Option<Vec<String>>,
}

async fn batch(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Batch>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let hashes = input
        .hashes
        .ok_or_else(|| ApiError::validation("hashes", "hashes is required"))?;
    let rows = storage::blobs(&state.pool, repo.id, &hashes).await?;
    let mut found = BTreeMap::new();
    for (hash, blob) in rows {
        let path = storage_path(
            &state.config.fullrepo.storage.local.base_path,
            &blob.storage_path,
        )?;
        if let Ok(data) = tokio::fs::read(path).await {
            found.insert(hash, STANDARD.encode(data));
        }
    }
    Ok(Json(json!({"objects":found})))
}

async fn blob(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, hash)): Path<(String, String)>,
) -> Result<Response> {
    if ObjectId::from_hex(&hash).is_none() {
        return Err(ApiError::bad(format!("Invalid blob hash: {hash}")));
    }
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut blobs = storage::blobs(&state.pool, repo.id, std::slice::from_ref(&hash)).await?;
    let blob = blobs
        .remove(&hash)
        .ok_or_else(|| ApiError::new(404, "NOT_FOUND", "Blob not found"))?;
    let path = storage_path(
        &state.config.fullrepo.storage.local.base_path,
        &blob.storage_path,
    )?;
    let content_type = blob
        .content_type
        .as_deref()
        .and_then(|mime| mime.parse::<HeaderValue>().ok())
        .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
    let content = tokio::fs::read(path).await?;
    Ok(([(header::CONTENT_TYPE, content_type)], content).into_response())
}

pub async fn branch_tip(pool: &PgPool, repo: i64, branch: &str) -> Result<Option<Option<String>>> {
    Ok(sqlx::query_scalar(
        "SELECT head_commit_id FROM fullrepo_branch_heads WHERE repository_id=$1 AND branch=$2",
    )
    .bind(repo)
    .bind(branch)
    .fetch_optional(pool)
    .await?)
}

pub fn valid_ref(reference: &str) -> Result<()> {
    if let Some(reason) = remote_branch_error(reference) {
        return Err(ApiError::bad(format!(
            "Invalid ref '{reference}': {reason}"
        )));
    }
    Ok(())
}

pub async fn resolve_ref(pool: &PgPool, repo: i64, reference: &str) -> Result<Option<String>> {
    valid_ref(reference)?;
    if let Some(head) = branch_tip(pool, repo, reference).await? {
        return Ok(head);
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_commits WHERE repository_id=$1 AND commit_id=$2)",
    )
    .bind(repo)
    .bind(reference)
    .fetch_one(pool)
    .await?;
    if exists {
        Ok(Some(reference.to_owned()))
    } else if let Some(id) = crate::tags::resolve(pool, repo, reference).await? {
        Ok(Some(id))
    } else {
        Err(ApiError::new(
            404,
            "REF_NOT_FOUND",
            format!("Reference not found: {reference}"),
        ))
    }
}

#[derive(Deserialize)]
struct Tree {
    #[serde(rename = "ref")]
    reference: Option<String>,
    path: Option<String>,
}

async fn tree(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<Tree>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let reference = query
        .reference
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&repo.default_branch);
    let path = query
        .path
        .as_deref()
        .unwrap_or_default()
        .trim()
        .trim_matches('/');
    if !path.is_empty() {
        path_name(path)?;
    }
    let commit_id = resolve_ref(&state.pool, repo.id, reference).await?;
    let mut entries = Vec::new();
    if let Some(id) = &commit_id {
        let commit = load_commit(&state.pool, repo.id, id)
            .await?
            .ok_or_else(|| ApiError::bad(format!("Commit not found: {id}")))?;
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{path}/")
        };
        let mut children = BTreeMap::new();
        let mut exact = None;
        for (file, hash) in commit.files {
            if !path.is_empty() && file == path {
                let name = path.rsplit('/').next().unwrap_or_default();
                exact = Some(tree_entry(name, &file, None, &key, hash.clone()));
            }
            if let Some(rest) = file.strip_prefix(&prefix).filter(|value| !value.is_empty()) {
                if let Some((dir, _)) = rest.split_once('/') {
                    let full = format!("{prefix}{dir}");
                    children
                        .entry((false, dir.to_lowercase(), dir.to_owned()))
                        .or_insert_with(|| tree_entry(dir, &full, Some("DIR"), &key, None));
                } else {
                    children
                        .entry((true, rest.to_lowercase(), rest.to_owned()))
                        .or_insert_with(|| tree_entry(rest, &file, None, &key, hash));
                }
            }
        }
        entries.extend(children.into_values());
        if entries.is_empty() {
            entries.extend(exact);
        }
    }
    Ok(Json(
        json!({"repoKey":key,"ref":reference,"commitId":commit_id,"path":path,"entries":entries}),
    ))
}

fn tree_entry(
    name: &str,
    path: &str,
    directory: Option<&str>,
    key: &str,
    hash: Option<String>,
) -> Value {
    let content = directory.is_none().then(|| url(key, hash.as_deref()));
    json!({"name":name,"path":path,"type":directory.unwrap_or("FILE"),"blobHash":hash,"url":content})
}
