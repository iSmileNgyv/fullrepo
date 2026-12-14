//! A workspace's link to its repository: the exact commit whose files it starts with, the changes
//! made since, and the commit of those changes. A commit from a workspace is an ordinary commit
//! (`authoring::apply`): permission, task branch, protected branches, the expected parent, path
//! rules, repository rules and the secret scan all apply, in one transaction.

use super::{refusal, usable, workspace_path, Workspace, JOB_SECONDS};
use crate::{
    audit,
    auth::User,
    authoring::{self, Op},
    browse::{self, load_commit},
    error::{ApiError, Input, Params, Result},
    files,
    repositories::{Access, Repository},
    storage, AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use fullrepo_runner::protocol::{sha256_hex, tool, JobError, BATCH_BYTES};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

const MAX_SOURCE_FILES: usize = 100_000;
const MAX_BATCH_FILES: usize = 2000;
/// Changes listed in one answer.
const MAX_LISTED: usize = 1000;
const MAX_UNSUPPORTED: usize = 200;
const MAX_COMMIT_FILES: usize = 1000;
const MAX_COMMIT_BYTES: u64 = 32 << 20;
/// Diff text in one answer, within the MCP response limit.
const DIFF_BYTES: usize = 160 * 1024;
const DIFF_FILE_BYTES: u64 = 256 * 1024;
const MANIFEST_SECONDS: i64 = 60;
const HASH_CHUNK: usize = 500;

pub(super) struct Origin {
    pub reference: String,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub files: BTreeMap<String, String>,
}

/// The branch, tag or commit a new workspace starts from, as one exact commit and its files.
pub(super) async fn resolve(
    state: &AppState,
    repo: &Repository,
    reference: Option<&str>,
) -> Result<Origin> {
    let given = reference.filter(|reference| !reference.is_empty());
    let reference = given.unwrap_or(&repo.default_branch).to_owned();
    browse::valid_ref(&reference)?;
    let (branch, commit) = match browse::branch_tip(&state.pool, repo.id, &reference).await? {
        Some(head) => (Some(reference.clone()), head),
        // A repository without commits: an empty workspace whose commits go to the default branch.
        None if given.is_none() => (Some(reference.clone()), None),
        None => (
            None,
            browse::resolve_ref(&state.pool, repo.id, &reference).await?,
        ),
    };
    let files: BTreeMap<String, String> = match &commit {
        Some(id) => load_commit(&state.pool, repo.id, id)
            .await?
            .ok_or_else(|| browse::commit_not_found(id))?
            .files
            .into_iter()
            .filter_map(|(path, hash)| Some((path, hash?)))
            .collect(),
        None => BTreeMap::new(),
    };
    if files.len() > MAX_SOURCE_FILES {
        return Err(ApiError::new(
            409,
            "repository_too_large",
            format!("A workspace starts with at most {MAX_SOURCE_FILES} files"),
        ));
    }
    Ok(Origin {
        reference,
        branch,
        commit,
        files,
    })
}

fn source_error(error: impl std::fmt::Display) -> JobError {
    JobError::new("source_failed", error.to_string())
}

fn api_error(error: ApiError) -> JobError {
    JobError::new("source_failed", error.message())
}

async fn unpack(
    state: &AppState,
    runner: &str,
    id: &str,
    batch: &mut Vec<Value>,
) -> std::result::Result<(), JobError> {
    let files = std::mem::take(batch);
    state
        .runners
        .call(
            runner,
            id,
            tool::UNPACK,
            json!({"worktree_id":id,"files":files}),
            60,
        )
        .await
        .map(|_| ())
}

/// Writes the files of the workspace's commit into its sandbox, in batches of at most
/// [`BATCH_BYTES`]; a larger file goes in parts. Refused before anything is sent when the files do
/// not fit the workspace.
pub(super) async fn materialize(
    state: &AppState,
    runner: &str,
    id: &str,
    repo: i64,
    files: BTreeMap<String, String>,
    disk_mb: u64,
) -> std::result::Result<Value, JobError> {
    if files.is_empty() {
        return Ok(json!({"files":0,"bytes":0}));
    }
    let hashes: Vec<String> = files
        .values()
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let found = storage::blobs(&state.pool, repo, &hashes)
        .await
        .map_err(api_error)?;
    let base = &state.config.fullrepo.storage.local.base_path;
    let mut plan = Vec::with_capacity(files.len());
    let mut total = 0u64;
    for (path, hash) in &files {
        let blob = found
            .get(hash)
            .ok_or_else(|| source_error(format!("{path}: content missing from storage")))?;
        let disk = storage::storage_path(base, &blob.storage_path).map_err(api_error)?;
        total += tokio::fs::metadata(&disk)
            .await
            .map_err(|error| source_error(format!("{path}: {error}")))?
            .len();
        plan.push((path, &blob.storage_path));
    }
    // Room for the file system's own blocks.
    let room = disk_mb.saturating_sub(1).saturating_mul(1 << 20);
    if total > room {
        return Err(JobError::new(
            "repository_too_large",
            format!(
                "The files need {} MB; the workspace has {disk_mb} MB: ask for a larger limits.diskMb",
                total.div_ceil(1 << 20)
            ),
        ));
    }
    let mut batch = Vec::new();
    let mut used = 0usize;
    for (path, stored) in plan {
        let content = files::read_stored_blob(state, stored, None)
            .await
            .map_err(|error| source_error(format!("{path}: {}", error.message())))?;
        let mut offset = 0;
        let mut append = false;
        loop {
            if used >= BATCH_BYTES || batch.len() >= MAX_BATCH_FILES {
                unpack(state, runner, id, &mut batch).await?;
                used = 0;
            }
            let take = (BATCH_BYTES - used).min(content.len() - offset);
            batch.push(
                json!({"path":path,"data":STANDARD.encode(&content[offset..offset + take]),
                "append":append}),
            );
            used += take;
            offset += take;
            append = true;
            if offset >= content.len() {
                break;
            }
        }
    }
    if !batch.is_empty() {
        unpack(state, runner, id, &mut batch).await?;
    }
    Ok(json!({"files":files.len(),"bytes":total}))
}

/// A file's content and the hash of that content, or why the runner could not read it.
pub(super) type FileRead = std::result::Result<(Vec<u8>, String), JobError>;

/// Whole files of the workspace (up to [`BATCH_BYTES`] each) in the order asked, through
/// `fs.read_many` in as few runner calls as fit; a file that cannot be read does not stop the
/// others (O2/O3). `seconds`: each runner call's limit.
pub(super) async fn read_each(
    state: &AppState,
    workspace: &Workspace,
    paths: &[String],
    seconds: i64,
) -> Result<Vec<FileRead>> {
    let mut contents = Vec::with_capacity(paths.len());
    let mut rest = paths;
    while !rest.is_empty() {
        let answer = state
            .runners
            .call(
                &workspace.runner_id,
                &workspace.id,
                tool::READ_MANY,
                json!({"worktree_id":workspace.id,"paths":rest}),
                seconds,
            )
            .await
            .map_err(refusal)?;
        let items = answer["files"].as_array().cloned().unwrap_or_default();
        if items.is_empty() || items.len() > rest.len() {
            return Err(refusal(JobError::new(
                "runner_error",
                "The runner sent no files",
            )));
        }
        for (item, path) in items.iter().zip(rest) {
            if let Some(code) = item["error"].as_str() {
                let message = format!("{path}: {}", item["message"].as_str().unwrap_or_default());
                contents.push(Err(JobError::new(code, message)));
                continue;
            }
            let bytes = STANDARD
                .decode(item["content"].as_str().unwrap_or_default())
                .ok()
                .filter(|bytes| bytes.len() <= BATCH_BYTES)
                .ok_or_else(|| {
                    refusal(JobError::new(
                        "runner_error",
                        "The runner sent an invalid file",
                    ))
                })?;
            // Computed here: the hash always belongs to the content returned.
            let hash = sha256_hex(&bytes);
            contents.push(Ok((bytes, hash)));
        }
        rest = &rest[items.len()..];
    }
    Ok(contents)
}

/// Whole files of the workspace, each with the hash of the content returned; any file that
/// cannot be read fails the whole read.
async fn read_contents(
    state: &AppState,
    workspace: &Workspace,
    paths: &[String],
) -> Result<BTreeMap<String, (Vec<u8>, String)>> {
    let mut contents = BTreeMap::new();
    for (path, read) in paths
        .iter()
        .zip(read_each(state, workspace, paths, JOB_SECONDS).await?)
    {
        contents.insert(path.clone(), read.map_err(refusal)?);
    }
    Ok(contents)
}

/// One file of the workspace as it is, up to [`BATCH_BYTES`], and its hash.
pub(super) async fn read_file(
    state: &AppState,
    workspace: &Workspace,
    _id: &str,
    path: &str,
) -> Result<(Vec<u8>, String)> {
    let mut contents = read_contents(state, workspace, &[path.to_owned()]).await?;
    contents
        .remove(path)
        .ok_or_else(|| ApiError::new(404, "file_not_found", "No such file"))
}

struct Change {
    path: String,
    status: &'static str,
    size: Option<u64>,
    hash: Option<String>,
}

impl Change {
    fn view(&self) -> Value {
        json!({"path":self.path,"status":self.status,"size":self.size,"hash":self.hash})
    }
}

struct Changes {
    base: BTreeMap<String, String>,
    changes: Vec<Change>,
    /// Links, sockets, directories at a file's place, names FullRepo cannot store.
    unsupported: Vec<Value>,
}

/// The workspace against its base commit. Files ignored by the default rules, `.gitignore` or
/// `.fullrepoignore` count only when the base commit has them.
async fn compute(state: &AppState, repo: &Repository, workspace: &Workspace) -> Result<Changes> {
    let base: BTreeMap<String, String> = match &workspace.base_commit {
        Some(commit) => load_commit(&state.pool, repo.id, commit)
            .await?
            .ok_or_else(|| browse::commit_not_found(commit))?
            .files
            .into_iter()
            .filter_map(|(path, hash)| Some((path, hash?)))
            .collect(),
        None => BTreeMap::new(),
    };
    let manifest = state
        .runners
        .call(
            &workspace.runner_id,
            &workspace.id,
            tool::MANIFEST,
            json!({"worktree_id":workspace.id}),
            MANIFEST_SECONDS,
        )
        .await
        .map_err(refusal)?;
    if manifest["truncated"] == true {
        return Err(ApiError::new(
            409,
            "workspace_too_large",
            "The workspace has too many files to compare: add ignore rules (.fullrepoignore) for generated files",
        ));
    }
    let mut seen = HashSet::new();
    let mut changes = Vec::new();
    let mut unsupported = Vec::new();
    for file in manifest["files"].as_array().into_iter().flatten() {
        let (Some(path), Some(hash)) = (file["path"].as_str(), file["sha256"].as_str()) else {
            continue;
        };
        seen.insert(path.to_owned());
        if browse::path_name(path).is_err() {
            unsupported.push(
                json!({"path":path,"type":"file","reason":"FullRepo cannot store this path",
                "tracked":false}),
            );
            continue;
        }
        let status = match base.get(path) {
            Some(known) if known == hash => continue,
            Some(_) => "modified",
            None => "added",
        };
        changes.push(Change {
            path: path.into(),
            status,
            size: file["size"].as_u64(),
            hash: Some(hash.into()),
        });
    }
    for other in manifest["other"].as_array().into_iter().flatten() {
        let Some(path) = other["path"].as_str() else {
            continue;
        };
        seen.insert(path.to_owned());
        unsupported.push(json!({"path":path,"type":other["type"],
            "reason":"only regular files can be committed","tracked":base.contains_key(path)}));
    }
    // Files of the base commit the manifest did not list: deleted, or ignored but still there.
    let missing: Vec<String> = base
        .keys()
        .filter(|path| !seen.contains(*path))
        .cloned()
        .collect();
    for chunk in missing.chunks(HASH_CHUNK) {
        let answer = state
            .runners
            .call(
                &workspace.runner_id,
                &workspace.id,
                tool::HASH,
                json!({"worktree_id":workspace.id,"paths":chunk}),
                MANIFEST_SECONDS,
            )
            .await
            .map_err(refusal)?;
        for path in chunk {
            let found = &answer["files"][path];
            match found["sha256"].as_str() {
                _ if found.is_null() => changes.push(Change {
                    path: path.clone(),
                    status: "deleted",
                    size: None,
                    hash: None,
                }),
                Some(hash) if Some(hash) == base.get(path).map(String::as_str) => {}
                Some(hash) => changes.push(Change {
                    path: path.clone(),
                    status: "modified",
                    size: found["size"].as_u64(),
                    hash: Some(hash.into()),
                }),
                None => unsupported.push(json!({"path":path,"type":found["type"],
                    "reason":"only regular files can be committed","tracked":true})),
            }
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Changes {
        base,
        changes,
        unsupported,
    })
}

/// S5 handoff: every change of the workspace against its base commit as (path, status, hash),
/// sorted by path; the hash is absent for deletions.
pub(super) async fn change_list(
    state: &AppState,
    repo: &Repository,
    workspace: &Workspace,
) -> Result<Vec<(String, &'static str, Option<String>)>> {
    Ok(compute(state, repo, workspace)
        .await?
        .changes
        .into_iter()
        .map(|change| (change.path, change.status, change.hash))
        .collect())
}

fn within(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The changes under `paths` (files or folders); every path must name at least one.
fn select<'a>(changes: &'a [Change], paths: Option<&[String]>) -> Result<Vec<&'a Change>> {
    let Some(paths) = paths else {
        return Ok(changes.iter().collect());
    };
    for path in paths {
        workspace_path(path)?;
        if !changes.iter().any(|change| within(&change.path, path)) {
            return Err(ApiError::new(
                400,
                "path_not_changed",
                format!("{path} has no changes"),
            ));
        }
    }
    Ok(changes
        .iter()
        .filter(|change| paths.iter().any(|path| within(&change.path, path)))
        .collect())
}

fn counts(changes: &[&Change]) -> Value {
    let count = |status: &str| {
        changes
            .iter()
            .filter(|change| change.status == status)
            .count()
    };
    json!({"added":count("added"),"modified":count("modified"),"deleted":count("deleted")})
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ChangesQuery {
    diff: Option<bool>,
    /// Files or folders, comma-separated.
    paths: Option<String>,
}

pub(super) async fn changes(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<ChangesQuery>,
) -> Result<Json<Value>> {
    let (repo, workspace) = usable(&state, &user, &key, &id, Access::Read).await?;
    let paths: Option<Vec<String>> = query
        .paths
        .filter(|paths| !paths.is_empty())
        .map(|paths| paths.split(',').map(str::to_owned).collect());
    let computed = compute(&state, &repo, &workspace).await?;
    let selected = select(&computed.changes, paths.as_deref())?;
    let listed: Vec<Value> = selected
        .iter()
        .take(MAX_LISTED)
        .map(|change| change.view())
        .collect();
    let mut value = json!({"workspaceId":id,
        "base":{"commit":workspace.base_commit,"branch":workspace.branch},
        "counts":counts(&selected),"changes":listed,"truncated":selected.len() > MAX_LISTED,
        "unsupported":computed.unsupported.iter().take(MAX_UNSUPPORTED).collect::<Vec<_>>()});
    if query.diff == Some(true) {
        value["diffs"] = diffs(&state, &repo, &workspace, &computed.base, &selected).await?;
    }
    Ok(Json(value))
}

/// Unified diffs of text files until [`DIFF_BYTES`]; the rest is listed as omitted.
async fn diffs(
    state: &AppState,
    repo: &Repository,
    workspace: &Workspace,
    base: &BTreeMap<String, String>,
    selected: &[&Change],
) -> Result<Value> {
    let mut shown = Vec::new();
    let mut omitted = Vec::new();
    let mut used = 0usize;
    for change in selected {
        if used >= DIFF_BYTES || change.size.is_some_and(|size| size > DIFF_FILE_BYTES) {
            omitted.push(json!(change.path));
            continue;
        }
        let old = match base.get(&change.path) {
            Some(hash) => {
                let bytes = files::read_blob(state, repo.id, hash).await?;
                if bytes.len() as u64 > DIFF_FILE_BYTES {
                    omitted.push(json!(change.path));
                    continue;
                }
                Some(bytes)
            }
            None => None,
        };
        let new = if change.status == "deleted" {
            None
        } else {
            read_contents(state, workspace, std::slice::from_ref(&change.path))
                .await?
                .remove(&change.path)
                .map(|(bytes, _)| bytes)
        };
        let text = fullrepo_core::diff::unified(&change.path, old.as_deref(), new.as_deref());
        if used + text.len() > DIFF_BYTES {
            omitted.push(json!(change.path));
            used = DIFF_BYTES;
            continue;
        }
        used += text.len();
        shown.push(json!({"path":change.path,"diff":text}));
    }
    Ok(json!({"files":shown,"omitted":omitted}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CommitRequest {
    branch: Option<String>,
    message: String,
    expected_parent_commit: Option<String>,
    /// Files or folders to commit; default: every change.
    paths: Option<Vec<String>>,
    author: Option<String>,
}

pub(super) async fn commit(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(input): Input<CommitRequest>,
) -> Result<(StatusCode, Json<Value>)> {
    let (repo, workspace) = usable(&state, &user, &key, &id, Access::Push).await?;
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_executions WHERE workspace_id=$1 AND status='running')",
    )
    .bind(&id)
    .fetch_one(&state.pool)
    .await?;
    if running {
        return Err(ApiError::new(
            409,
            "execution_running",
            "An execution is running in this workspace: wait for it or cancel it, then commit",
        ));
    }
    let branch = input
        .branch
        .filter(|branch| !branch.is_empty())
        .or_else(|| workspace.branch.clone())
        .ok_or_else(|| {
            ApiError::new(
                400,
                "branch_required",
                "This workspace started from a tag or commit: name the branch to commit to",
            )
        })?;
    let expected = input
        .expected_parent_commit
        .filter(|commit| !commit.is_empty())
        .or_else(|| workspace.base_commit.clone());
    let computed = compute(&state, &repo, &workspace).await?;
    let chosen = |path: &str| {
        input
            .paths
            .as_ref()
            .is_none_or(|paths| paths.iter().any(|prefix| within(path, prefix)))
    };
    let (blocked, skipped): (Vec<&Value>, Vec<&Value>) =
        computed.unsupported.iter().partition(|item| {
            let path = item["path"].as_str().unwrap_or_default();
            item["tracked"] == true && chosen(path)
                || input
                    .paths
                    .as_ref()
                    .is_some_and(|paths| paths.iter().any(|prefix| within(path, prefix)))
        });
    if !blocked.is_empty() {
        return Err(ApiError::new(
            409,
            "unsupported_file",
            "Only regular files can be committed: replace or exclude these paths",
        )
        .with_extra(json!({"paths":blocked.iter().take(MAX_UNSUPPORTED).collect::<Vec<_>>()})));
    }
    let selected = select(&computed.changes, input.paths.as_deref())?;
    if selected.is_empty() {
        return Err(ApiError::new(
            400,
            "nothing_to_commit",
            "The workspace has no changes against its base commit",
        ));
    }
    if selected.len() > MAX_COMMIT_FILES {
        return Err(ApiError::new(
            400,
            "too_many_changes",
            format!("At most {MAX_COMMIT_FILES} files per commit: commit by folder with paths"),
        ));
    }
    let mut total = 0u64;
    for change in &selected {
        let size = change.size.unwrap_or(0);
        if size > BATCH_BYTES as u64 {
            return Err(ApiError::new(
                400,
                "file_too_large",
                format!(
                    "{}: a workspace commit takes files up to {BATCH_BYTES} bytes; exclude it or ignore it",
                    change.path
                ),
            ));
        }
        total += size;
    }
    if total > MAX_COMMIT_BYTES {
        return Err(ApiError::new(
            400,
            "commit_too_large",
            format!("At most {} MB per commit", MAX_COMMIT_BYTES >> 20),
        ));
    }
    let upserts: Vec<String> = selected
        .iter()
        .filter(|change| change.status != "deleted")
        .map(|change| change.path.clone())
        .collect();
    let mut contents = read_contents(&state, &workspace, &upserts).await?;
    let mut operations = Vec::with_capacity(selected.len());
    for change in &selected {
        if change.status == "deleted" {
            operations.push((change.path.clone(), Op::Delete));
            continue;
        }
        let (bytes, hash) = contents
            .remove(&change.path)
            .ok_or_else(|| ApiError::internal("a changed file was not read"))?;
        // The file changed between listing and reading: nothing is committed.
        if change.hash.as_deref() != Some(hash.as_str()) {
            return Err(ApiError::new(
                409,
                "workspace_changed",
                format!("{} changed while committing; try again", change.path),
            ));
        }
        operations.push((change.path.clone(), Op::Upsert(bytes)));
    }
    let committed: Vec<Value> = selected
        .iter()
        .map(|change| json!({"path":change.path,"status":change.status}))
        .collect();
    let result = authoring::apply(
        &state,
        &user,
        &key,
        authoring::Commit {
            branch: branch.clone(),
            expected_parent: expected.clone(),
            message: input.message,
            author: input.author,
            changes: operations,
        },
    )
    .await?;
    let new_commit = result["id"].as_str().unwrap_or_default().to_owned();
    // Later changes are compared with what was just committed.
    sqlx::query(
        "UPDATE fullrepo_workspaces SET base_commit=$2,branch=$3
         WHERE id=$1 AND base_commit IS NOT DISTINCT FROM $4",
    )
    .bind(&id)
    .bind(&new_commit)
    .bind(&branch)
    .bind(&workspace.base_commit)
    .execute(&state.pool)
    .await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "workspace.commit",
        &id,
        json!({"workspaceId":id,"commit":new_commit,"branch":branch,"paths":committed.len()}),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(
            json!({"workspaceId":id,"commit":result,"branch":branch,"baseCommit":new_commit,
            "committed":committed,"skipped":skipped}),
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::{select, within, Change};

    #[test]
    fn paths_select_files_and_whole_folders_only() {
        assert!(within("src/a.py", "src"));
        assert!(within("src", "src"));
        assert!(!within("srcx/a.py", "src"));
        let change = |path: &str| Change {
            path: path.into(),
            status: "modified",
            size: Some(1),
            hash: None,
        };
        let changes = [change("a.py"), change("src/b.py"), change("srcx/c.py")];
        let picked: Vec<&str> = select(&changes, Some(&["src".into()]))
            .unwrap()
            .iter()
            .map(|change| change.path.as_str())
            .collect();
        assert_eq!(picked, ["src/b.py"]);
        assert_eq!(select(&changes, None).unwrap().len(), 3);
        assert_eq!(
            select(&changes, Some(&["docs".into()]))
                .err()
                .unwrap()
                .code(),
            "path_not_changed"
        );
        assert_eq!(
            select(&changes, Some(&["../x".into()]))
                .err()
                .unwrap()
                .code(),
            "invalid_path"
        );
    }
}
