use crate::{
    api_date,
    auth::User,
    branches,
    browse::{load_commit, path_name, valid_ref},
    commits::Snapshot,
    error::{ApiError, Params, Result},
    merge,
    repositories::{authorized, check_key, Access, Repository},
    storage::{self, storage_path},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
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
use tokio::io::AsyncReadExt;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/history/{*path}", get(history_path))
        .route("/api/repositories/{key}/blame/{*path}", get(blame_path))
        .route("/api/repositories/{key}/content/{*path}", get(content))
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
    ApiError::new(404, "ref_not_found", format!("Reference not found: {name}"))
}

pub(crate) fn missing_file(path: &str, reference: &str) -> ApiError {
    ApiError::new(
        404,
        "file_not_found",
        format!("File not found: {path} (at {reference})"),
    )
}

pub async fn read_blob(state: &AppState, repo: i64, hash: &str) -> Result<Vec<u8>> {
    let mut objects = storage::blobs(&state.pool, repo, &[hash.to_owned()]).await?;
    let object = objects.remove(hash).ok_or_else(|| {
        ApiError::new(
            500,
            "storage_error",
            format!("Blob missing from storage: {hash}"),
        )
    })?;
    read_stored_blob(state, &object.storage_path, None).await
}

pub(crate) async fn read_stored_blob(
    state: &AppState,
    relative: &str,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>> {
    let path = storage_path(&state.config.fullrepo.storage.local.base_path, relative)?;
    if let Some(max_bytes) = max_bytes {
        let mut bytes = Vec::new();
        tokio::fs::File::open(path)
            .await?
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .await?;
        return Ok(bytes);
    }
    Ok(tokio::fs::read(path).await?)
}

async fn open(
    state: &AppState,
    repo: &Repository,
    path: &str,
    reference: &str,
    raw: bool,
) -> Result<(Snapshot, String, Vec<u8>)> {
    let (commit, hash) = locate(state, repo, path, reference, raw).await?;
    let data = read_blob(state, repo.id, &hash).await?;
    Ok((commit, hash, data))
}

/// The commit `reference` points at and the blob hash of `path` in it.
async fn locate(
    state: &AppState,
    repo: &Repository,
    path: &str,
    reference: &str,
    raw: bool,
) -> Result<(Snapshot, String)> {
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
    Ok((commit, hash))
}

#[derive(Default, Deserialize)]
struct Options {
    #[serde(rename = "ref")]
    reference: Option<String>,
    limit: Option<i32>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContentOptions {
    #[serde(rename = "ref")]
    reference: Option<String>,
    start_line: Option<String>,
    end_line: Option<String>,
    /// Blob hash the client already has: an equal hash answers 304 without content.
    known_hash: Option<String>,
}

#[derive(Clone)]
pub(crate) struct ContentRange {
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub size: usize,
}

fn select_lines(
    bytes: &[u8],
    start_line: Option<&str>,
    end_line: Option<&str>,
) -> Result<(std::ops::Range<usize>, ContentRange)> {
    use crate::stats::invalid_field;

    let line_number = |value: &str, field| {
        value
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| invalid_field(field, "Use a positive line number"))
    };
    let start = start_line.map_or(Ok(1), |value| line_number(value, "startLine"))?;
    let end = end_line
        .map(|value| line_number(value, "endLine"))
        .transpose()?;
    if end.is_some_and(|end| end < start) {
        return Err(invalid_field("endLine", "Must be on or after startLine"));
    }
    let text = std::str::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
        .ok_or_else(|| {
            invalid_field(
                if start_line.is_some() {
                    "startLine"
                } else {
                    "endLine"
                },
                "Line ranges require a text file",
            )
        })?;
    let mut total = 0;
    let mut offset = 0;
    let mut from = 0;
    let mut to = text.len();
    for line in text.split_inclusive('\n') {
        total += 1;
        if total == start {
            from = offset;
        }
        offset += line.len();
        if Some(total) == end {
            to = offset;
        }
    }
    if start > total && (total != 0 || start_line.is_some()) {
        return Err(invalid_field(
            "startLine",
            "Line is past the end of the file",
        ));
    }
    Ok((
        from..to,
        ContentRange {
            start_line: if total == 0 { 0 } else { start },
            end_line: end.unwrap_or(total).min(total),
            total_lines: total,
            size: bytes.len(),
        },
    ))
}

#[derive(Clone)]
pub(crate) struct ContentRef(pub String);

async fn content(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, path)): Path<(String, String)>,
    headers: HeaderMap,
    Params(query): Params<ContentOptions>,
) -> Result<Response> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let reference = query.reference.as_deref().unwrap_or(&repo.default_branch);
    let (commit, hash) = locate(&state, &repo, &path, reference, true).await?;
    let etag = format!("\"{hash}\"");
    let known = query
        .known_hash
        .as_deref()
        .is_some_and(|known| known == hash)
        || headers
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.split(',').any(|tag| tag.trim() == etag));
    let mut response = if known {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        content_response(&state, &repo, &hash, &query).await?
    };
    response
        .extensions_mut()
        .insert(ContentRef(reference.to_owned()));
    let headers = response.headers_mut();
    headers.insert(
        "x-fullrepo-commit",
        HeaderValue::from_str(&commit.id).map_err(ApiError::internal)?,
    );
    let blob = HeaderValue::from_str(&hash).map_err(ApiError::internal)?;
    headers.insert("x-fullrepo-blob", blob);
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).map_err(ApiError::internal)?,
    );
    Ok(response)
}

async fn content_response(
    state: &AppState,
    repo: &Repository,
    hash: &str,
    query: &ContentOptions,
) -> Result<Response> {
    let bytes = axum::body::Bytes::from(read_blob(state, repo.id, hash).await?);
    let range = (query.start_line.is_some() || query.end_line.is_some())
        .then(|| {
            select_lines(
                &bytes,
                query.start_line.as_deref(),
                query.end_line.as_deref(),
            )
        })
        .transpose()?;
    let body = range
        .as_ref()
        .map_or_else(|| bytes.clone(), |(span, _)| bytes.slice(span.clone()));
    let mut response = ([(header::CONTENT_TYPE, "application/octet-stream")], body).into_response();
    if let Some((_, range)) = range {
        for (name, number) in [
            ("x-fullrepo-start-line", range.start_line),
            ("x-fullrepo-end-line", range.end_line),
            ("x-fullrepo-total-lines", range.total_lines),
        ] {
            response
                .headers_mut()
                .insert(name, HeaderValue::from(number));
        }
        response.extensions_mut().insert(range);
    }
    Ok(response)
}

async fn blame_path(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, path)): Path<(String, String)>,
    Params(query): Params<Options>,
) -> Result<Json<Value>> {
    blame(&state, &user, &key, &path, query.reference.as_deref()).await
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
    let (commit, hash, bytes) = open(
        state,
        &repo,
        path,
        reference.unwrap_or(&repo.default_branch),
        false,
    )
    .await?;
    let binary = is_binary(&bytes);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let lines: Vec<&str> = if binary {
        Vec::new()
    } else {
        text.lines().collect()
    };
    let (owners, commits) =
        attribute_lines(state, repo.id, path, &commit, &hash, &text, lines.len()).await?;
    let entries: Vec<_> = lines
        .iter()
        .zip(&owners)
        .enumerate()
        .map(|(index, (line, owner))| {
            let origin = &commits[*owner];
            json!({"lineNumber":index+1,"commitId":origin.id,"commitMessage":short_message(origin),
                "authorUid":origin.author_uid,"timestamp":origin.timestamp,"content":line})
        })
        .collect();
    let unique_commits: HashSet<usize> = owners.iter().copied().collect();
    let unique_authors: HashSet<Option<&str>> = unique_commits
        .iter()
        .map(|owner| commits[*owner].author_uid.as_deref())
        .collect();
    let body = json!({"filePath":path,"repoKey":key,"commitId":commit.id,"branch":commit.branch,"totalLines":entries.len(),
        "lines":entries,"binary":binary,"uniqueCommits":unique_commits.len(),"uniqueAuthors":unique_authors.len()});
    Ok(Json(crate::authors::annotate(&state.pool, body).await?))
}

fn short_message(commit: &Snapshot) -> String {
    let raw = commit.message.as_deref().unwrap_or_default();
    if raw.chars().count() > 50 {
        format!("{}...", raw.chars().take(47).collect::<String>())
    } else {
        raw.to_owned()
    }
}

/// For every line of `path` at `start`, the commit that last changed it. Walks the
/// first-parent history and follows unchanged lines through a line diff. Returns, per line,
/// an index into the returned commit list.
async fn attribute_lines(
    state: &AppState,
    repo: i64,
    path: &str,
    start: &Snapshot,
    hash: &str,
    text: &str,
    count: usize,
) -> Result<(Vec<usize>, Vec<Snapshot>)> {
    let mut owners = vec![0; count];
    let mut commits: Vec<Snapshot> = Vec::new();
    // (line position in the current version, line index in the requested version)
    let mut pending: Vec<(usize, usize)> = (0..count).map(|line| (line, line)).collect();
    let mut current = start.clone();
    let mut current_hash = hash.to_owned();
    let mut current_text = text.to_owned();
    let mut visited = HashSet::new();
    while !pending.is_empty() && visited.insert(current.id.clone()) {
        let parent = match current.parent.as_deref() {
            Some(id) => load_commit(&state.pool, repo, id).await?,
            None => None,
        };
        let parent_hash = parent
            .as_ref()
            .and_then(|commit| commit.files.get(path).cloned().flatten());
        let (Some(parent), Some(parent_hash)) = (parent, parent_hash) else {
            break;
        };
        if parent_hash == current_hash {
            current = parent;
            continue;
        }
        let parent_bytes = read_blob(state, repo, &parent_hash).await?;
        if is_binary(&parent_bytes) {
            break;
        }
        let parent_text = String::from_utf8_lossy(&parent_bytes).into_owned();
        let old: Vec<&str> = parent_text.lines().collect();
        let new: Vec<&str> = current_text.lines().collect();
        let mut previous = vec![None; new.len()];
        let (mut o, mut n) = (0, 0);
        for change in line_changes(&old, &new) {
            match change {
                LineChange::Equal => {
                    previous[n] = Some(o);
                    o += 1;
                    n += 1;
                }
                LineChange::Insert => n += 1,
                LineChange::Delete => o += 1,
            }
        }
        let mut carried = Vec::new();
        let owner = commits.len();
        let mut used = false;
        for (position, line) in pending {
            match previous.get(position).copied().flatten() {
                Some(old_position) => carried.push((old_position, line)),
                None => {
                    owners[line] = owner;
                    used = true;
                }
            }
        }
        if used {
            commits.push(current);
        }
        pending = carried;
        current = parent;
        current_hash = parent_hash;
        current_text = parent_text;
    }
    if !pending.is_empty() {
        let owner = commits.len();
        for (_, line) in pending {
            owners[line] = owner;
        }
        commits.push(current);
    }
    Ok((owners, commits))
}

async fn history_path(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, path)): Path<(String, String)>,
    Params(query): Params<Options>,
) -> Result<Json<Value>> {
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
    let reference = query.reference.as_deref().unwrap_or(&repo.default_branch);
    let head = resolve(&state.pool, repo.id, reference).await?;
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
            entries.push(json!({"commitId":current.id,"message":current.message,"authorUid":current.author_uid,"timestamp":current.timestamp,
                "branch":current.branch,"changeType":kind,"oldPath":path,"newPath":path,"blobHash":new,
                "linesAdded":changes.map(|change| change.0),"linesDeleted":changes.map(|change| change.1),"createdAt":current.created_at.map(api_date::format)}));
        }
        let Some(parent) = parent else { break };
        current = parent;
    }
    if !found {
        return Err(missing_file(path, reference));
    }
    let body = json!({"filePath":path,"repoKey":key,"totalCommits":entries.len(),"commits":entries,"exists":exists,"currentBlobHash":blob});
    Ok(Json(crate::authors::annotate(&state.pool, body).await?))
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
