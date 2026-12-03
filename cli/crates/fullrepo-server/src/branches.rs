use crate::{
    api_date, audit,
    auth::{now, User},
    browse::branch_name,
    commits::{self, Graph, Snapshot},
    error::{ApiError, Input, Params, Result},
    merge,
    path_rules::{changed_paths, PathPolicy},
    repositories::{check_key, lock, require, Access, Repository},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::NaiveDateTime;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{PgConnection, PgExecutor};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/branches", get(list).post(create))
        .route(
            "/api/repositories/{key}/branches/{*branch}",
            get(get_branch).delete(delete),
        )
        .route(
            "/api/repositories/{key}/branches/merge/analyze",
            get(analyze),
        )
        .route("/api/repositories/{key}/branches/merge", post(merge_branch))
}

#[derive(sqlx::FromRow)]
pub struct Branch {
    branch: String,
    pub head_commit_id: Option<String>,
    updated_at: NaiveDateTime,
}

impl Branch {
    fn wire(&self, repo: &Repository, distance: Option<(usize, usize)>) -> Value {
        json!({"branchName":self.branch,"headCommitId":self.head_commit_id,"default":self.branch==repo.default_branch,
            "updatedAt":api_date::format(self.updated_at),
            "commitsAhead":distance.map(|dist| dist.0),"commitsBehind":distance.map(|dist| dist.1)})
    }
}

const SELECT: &str = "SELECT branch,head_commit_id,updated_at FROM fullrepo_branch_heads";

pub async fn read<'a>(conn: impl PgExecutor<'a>, repo: i64, name: &str) -> Result<Option<Branch>> {
    Ok(
        sqlx::query_as(&format!("{SELECT} WHERE repository_id=$1 AND branch=$2"))
            .bind(repo)
            .bind(name)
            .fetch_optional(conn)
            .await?,
    )
}

pub fn missing(name: &str) -> ApiError {
    ApiError::new(404, "branch_not_found", format!("Branch not found: {name}"))
}

fn response(message: &str, branch: Value, details: String) -> Json<Value> {
    Json(json!({"message":message,"branch":branch,"details":details}))
}

async fn permission(
    state: &AppState,
    user: &User,
    key: &str,
    access: Access,
) -> Result<Repository> {
    check_key(key)?;
    let action = match access {
        Access::CreateBranch => "create",
        Access::DeleteBranch => "delete",
        Access::Merge => "merge",
        _ => "read",
    };
    require(
        &state.pool,
        user,
        key,
        access,
        Some(&format!(
            "User does not have permission to {action} branches"
        )),
    )
    .await
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = permission(&state, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    let rows: Vec<Branch> = sqlx::query_as(&format!("{SELECT} WHERE repository_id=$1 ORDER BY id"))
        .bind(repo.id)
        .fetch_all(&mut *conn)
        .await?;
    let default = rows
        .iter()
        .find(|row| row.branch == repo.default_branch)
        .and_then(|row| row.head_commit_id.as_deref());
    let graph = if default.is_some()
        && rows
            .iter()
            .any(|row| row.branch != repo.default_branch && row.head_commit_id.is_some())
    {
        Some(Graph::load(&mut conn, repo.id).await?)
    } else {
        None
    };
    let branches: Vec<_> = rows
        .iter()
        .map(|row| {
            let distance = if row.branch == repo.default_branch {
                None
            } else {
                graph
                    .as_ref()
                    .zip(default.zip(row.head_commit_id.as_deref()))
                    .map(|(graph, (target, source))| graph.distance(target, source))
            };
            row.wire(&repo, distance)
        })
        .collect();
    Ok(Json(
        json!({"branches":branches,"defaultBranch":repo.default_branch,"totalCount":rows.len()}),
    ))
}

async fn detailed(conn: &mut PgConnection, repo: &Repository, branch: &Branch) -> Result<Value> {
    let mut distance = None;
    if branch.branch != repo.default_branch {
        if let Some(source) = branch.head_commit_id.as_deref() {
            let target = read(&mut *conn, repo.id, &repo.default_branch)
                .await?
                .and_then(|head| head.head_commit_id);
            if let Some(target) = target {
                distance = Some(Graph::load(conn, repo.id).await?.distance(&target, source));
            }
        }
    }
    Ok(branch.wire(repo, distance))
}

async fn get_branch(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, name)): Path<(String, String)>,
) -> Result<Json<Value>> {
    branch_name(&name)?;
    let repo = permission(&state, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    let branch = read(&mut *conn, repo.id, &name)
        .await?
        .ok_or_else(|| missing(&name))?;
    Ok(Json(detailed(&mut conn, &repo, &branch).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    branch_name: Option<String>,
    /// Start point: branch name, tag or commit id. Default: head of the default branch.
    from: Option<String>,
}

fn body_name<'a>(value: Option<&'a str>, field: &str, message: &str) -> Result<&'a str> {
    let name = value
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| ApiError::validation(field, message))?;
    if name.encode_utf16().count() > 255 {
        return Err(ApiError::validation(
            field,
            "Branch name must be between 1 and 255 characters",
        ));
    }
    branch_name(name)?;
    Ok(name)
}

pub(crate) fn validate_start(from: Option<&str>) -> Result<()> {
    if from.is_some_and(|reference| reference.encode_utf16().count() > 255) {
        return Err(ApiError::validation(
            "from",
            "Reference must not exceed 255 characters",
        ));
    }
    Ok(())
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Create>,
) -> Result<(StatusCode, Json<Value>)> {
    let name = body_name(
        input.branch_name.as_deref(),
        "branchName",
        "Branch name is required",
    )?;
    let repo = permission(&state, &user, &key, Access::CreateBranch).await?;
    user.require_task_branch(name)?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    if read(&mut *tx, repo.id, name).await?.is_some() {
        return Err(ApiError::new(
            409,
            "branch_already_exists",
            format!("Branch already exists: {name}"),
        ));
    }
    let head = if let Some(reference) = input.from.as_deref().filter(|from| !from.trim().is_empty())
    {
        validate_start(Some(reference))?;
        Some(crate::files::resolve(&state.pool, repo.id, reference).await?)
    } else {
        commits::head(&mut tx, repo.id, &repo.default_branch).await?
    };
    let branch = insert(&mut tx, repo.id, name, head.as_deref()).await?;
    let details = format!(
        "Created from commit: {}",
        head.as_deref().unwrap_or("repository default")
    );
    let result = detailed(&mut tx, &repo, &branch).await?;
    crate::webhooks::branch_created(&mut tx, &repo, &user, name, head.as_deref()).await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "branch.create",
        name,
        json!({}),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        response("Branch created successfully", result, details),
    ))
}

pub(crate) async fn insert(
    conn: &mut PgConnection,
    repo: i64,
    name: &str,
    head: Option<&str>,
) -> Result<Branch> {
    Ok(sqlx::query_as(
        "INSERT INTO fullrepo_branch_heads (repository_id,branch,head_commit_id,updated_at)
        VALUES ($1,$2,$3,$4) RETURNING branch,head_commit_id,updated_at",
    )
    .bind(repo)
    .bind(name)
    .bind(head)
    .bind(now())
    .fetch_one(conn)
    .await?)
}

async fn delete(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, name)): Path<(String, String)>,
) -> Result<Json<Value>> {
    branch_name(&name)?;
    let repo = permission(&state, &user, &key, Access::DeleteBranch).await?;
    user.forbid_outside_task_branch()?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    if name == repo.default_branch {
        return Err(merge::operation(format!(
            "Cannot delete the default branch: {name}"
        )));
    }
    let branch: Branch = sqlx::query_as("DELETE FROM fullrepo_branch_heads WHERE repository_id=$1 AND branch=$2 RETURNING branch,head_commit_id,updated_at")
        .bind(repo.id).bind(&name).fetch_optional(&mut *tx).await?.ok_or_else(|| missing(&name))?;
    crate::webhooks::branch_deleted(
        &mut tx,
        &repo,
        &user,
        &name,
        branch.head_commit_id.as_deref(),
    )
    .await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "branch.delete",
        &name,
        json!({}),
    )
    .await;
    let details = format!(
        "Deleted branch at commit: {}",
        branch.head_commit_id.as_deref().unwrap_or("null")
    );
    Ok(response(
        "Branch deleted successfully",
        branch.wire(&repo, None),
        details,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Merge {
    pub source_branch: Option<String>,
    pub target_branch: Option<String>,
    pub message: Option<String>,
    pub strategy: Option<String>,
    #[serde(default)]
    pub auto_resolve: bool,
    /// Run the whole merge, report the outcome and roll everything back.
    #[serde(default)]
    pub dry_run: bool,
}

/// Wire form of a dry run: the merge ran inside a transaction that the caller rolls back.
pub fn dry_run(result: Result<Json<Value>>) -> Result<Json<Value>> {
    match result {
        Ok(Json(merged)) => Ok(Json(
            json!({"dryRun":true,"mergeable":true,"conflicts":[],"result":merged}),
        )),
        Err(error) if error.code() == "merge_conflict" => {
            let conflicts = error
                .extra()
                .and_then(|extra| extra.get("conflicts"))
                .cloned();
            Ok(Json(
                json!({"dryRun":true,"mergeable":false,"conflicts":conflicts.unwrap_or(json!([])),"result":null}),
            ))
        }
        Err(error) => Err(error),
    }
}

pub async fn branch_pair(
    conn: &mut PgConnection,
    repo: &Repository,
    source: &str,
    target: Option<&str>,
) -> Result<(Branch, Branch)> {
    let target = target.unwrap_or(&repo.default_branch);
    let source_row = read(&mut *conn, repo.id, source)
        .await?
        .ok_or_else(|| missing(source))?;
    let target_row = read(conn, repo.id, target)
        .await?
        .ok_or_else(|| missing(target))?;
    Ok((source_row, target_row))
}

async fn analyze(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(input): Params<Merge>,
) -> Result<Json<Value>> {
    let source = input
        .source_branch
        .as_deref()
        .ok_or_else(|| ApiError::bad("sourceBranch is required"))?;
    branch_name(source)?;
    if let Some(target) = &input.target_branch {
        branch_name(target)?;
    }
    let repo = permission(&state, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    let (source, target) =
        branch_pair(&mut conn, &repo, source, input.target_branch.as_deref()).await?;
    let (Some(source), Some(target)) = (source.head_commit_id, target.head_commit_id) else {
        return Err(merge::operation(
            "Cannot analyze merge: one or both branches have no commits",
        ));
    };
    let graph = Graph::load(&mut conn, repo.id).await?;
    Ok(Json(
        merge::analyze(&state, &mut conn, &repo, &graph, &target, &source)
            .await?
            .response,
    ))
}

async fn merge_branch(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Merge>,
) -> Result<Json<Value>> {
    body_name(
        input.source_branch.as_deref(),
        "sourceBranch",
        "Source branch name is required",
    )?;
    if let Some(target) = &input.target_branch {
        branch_name(target)?;
    }
    if input
        .message
        .as_ref()
        .is_some_and(|value| value.encode_utf16().count() > 500)
    {
        return Err(ApiError::validation(
            "message",
            "Merge message must not exceed 500 characters",
        ));
    }
    merge::validate_strategy(input.strategy.as_deref())?;
    let repo = permission(&state, &user, &key, Access::Merge).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let dry = input.dry_run;
    let source = input.source_branch.clone();
    let target_name = input
        .target_branch
        .clone()
        .unwrap_or_else(|| repo.default_branch.clone());
    let old_head = commits::head(&mut tx, repo.id, &target_name).await?;
    let output = perform_merge(&state, &mut tx, &repo, &user, input, None).await;
    if dry {
        tx.rollback().await?;
        return dry_run(output);
    }
    let output = output?;
    tx.commit().await?;
    let branch = &output.0["branch"];
    if let Some(target) = branch["branchName"].as_str() {
        audit::allowed(
            &state.pool,
            &user,
            Some(repo.id),
            "merge",
            target,
            json!({"source":source,"target":target,"commit":branch["headCommitId"]}),
        )
        .await;
        if let Some(new) = branch["headCommitId"].as_str() {
            crate::automations::pushed(&state, &repo, target, old_head.as_deref(), new);
            crate::findings::recheck(&state, repo.id, target, old_head.as_deref(), new).await;
            crate::docs::recheck(&state, &repo, target, old_head.as_deref(), new).await;
        }
    }
    Ok(output)
}

pub async fn perform_merge(
    state: &AppState,
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    input: Merge,
    pull: Option<i64>,
) -> Result<Json<Value>> {
    let source_name = input
        .source_branch
        .as_deref()
        .ok_or_else(|| ApiError::bad("Source branch name is required"))?;
    let (source, target) =
        branch_pair(conn, repo, source_name, input.target_branch.as_deref()).await?;
    user.require_task_branch(&target.branch)?;
    let (Some(source_id), Some(target_id)) = (
        source.head_commit_id.as_deref(),
        target.head_commit_id.as_deref(),
    ) else {
        return Err(merge::operation(
            "Cannot merge: one or both branches have no commits",
        ));
    };
    let graph = Graph::load(conn, repo.id).await?;
    if source_id == target_id || graph.ancestors([target_id]).contains(source_id) {
        return Ok(response(
            "Already up-to-date",
            target.wire(repo, None),
            "Source is already contained in target".into(),
        ));
    }
    let policy = PathPolicy::load(conn, repo, user).await?;
    let strategy = input.strategy.as_deref();
    let contained = graph.ancestors([source_id]).contains(target_id);
    let (message, details) = if contained && matches!(strategy, Some("fast-forward" | "rebase")) {
        if policy.restricted() {
            let target = merge::snapshot(conn, repo.id, target_id).await?;
            let source = merge::snapshot(conn, repo.id, source_id).await?;
            policy.check(changed_paths(&target.files, &source.files))?;
        }
        commits::set_head(conn, repo.id, &target.branch, Some(source_id)).await?;
        (
            "Fast-forward merge completed successfully",
            format!("Fast-forwarded from {target_id} to {source_id}"),
        )
    } else if strategy == Some("rebase") {
        let created = merge::rebase(
            state,
            conn,
            repo,
            &graph,
            &target.branch,
            target_id,
            source_id,
            input.auto_resolve,
            &policy,
        )
        .await?;
        (
            "Rebase merge completed successfully",
            format!("Replayed {created} commit(s) onto {target_id}"),
        )
    } else {
        let plan = merge::analyze(state, conn, repo, &graph, target_id, source_id).await?;
        let message = input.message.unwrap_or_else(|| {
            format!("Merge branch '{}' into '{}'", source.branch, target.branch)
        });
        let commit = merge_commit(user, &target.branch, target_id, source_id, message);
        let merged = plan
            .apply(state, conn, repo, commit, input.auto_resolve, &policy)
            .await?;
        (
            "Merge completed successfully",
            format!(
                "Merged {} file(s). Merge commit: {}",
                merged.files.len(),
                merged.id
            ),
        )
    };
    let branch = read(&mut *conn, repo.id, &target.branch)
        .await?
        .ok_or_else(|| missing(&target.branch))?;
    if let Some(head) = branch.head_commit_id.as_deref() {
        crate::rules::enforce_merge(
            state,
            conn,
            repo,
            user,
            &target.branch,
            &source.branch,
            target_id,
            head,
            pull,
        )
        .await?;
        crate::webhooks::push(
            state,
            conn,
            repo,
            user,
            &target.branch,
            Some(target_id),
            head,
            None,
        )
        .await?;
    }
    let branch = detailed(conn, repo, &branch).await?;
    Ok(response(message, branch, details))
}

pub fn merge_commit(
    user: &User,
    branch: &str,
    target: &str,
    source: &str,
    message: String,
) -> Snapshot {
    Snapshot {
        id: uuid::Uuid::new_v4().simple().to_string(),
        parent: Some(target.into()),
        merge_parent: Some(source.into()),
        message: Some(message),
        timestamp: Some(fullrepo_core::commit::now_timestamp()),
        author_uid: Some(user.user_uid.clone()),
        branch: Some(branch.into()),
        ..Snapshot::default()
    }
}
