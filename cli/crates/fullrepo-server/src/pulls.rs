use crate::{
    api_date, audit,
    auth::{now, User},
    branches::{self, Merge},
    browse::branch_name,
    commits::Graph,
    error::{ApiError, Input, Params, Result},
    merge,
    repositories::{authorized, check_key, lock, Access},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgExecutor};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/repositories/{key}/pull-requests",
            get(list).post(create),
        )
        .route(
            "/api/repositories/{key}/pull-requests/{id}",
            get(get_pull).put(update),
        )
        .route(
            "/api/repositories/{key}/pull-requests/{id}/close",
            post(close),
        )
        .route(
            "/api/repositories/{key}/pull-requests/{id}/reopen",
            post(reopen),
        )
        .route(
            "/api/repositories/{key}/pull-requests/{id}/merge",
            post(merge_pull),
        )
        .route(
            "/api/repositories/{key}/pull-requests/{id}/analysis",
            get(analyze),
        )
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Pull {
    id: i64,
    title: String,
    description: Option<String>,
    status: String,
    source_branch: String,
    target_branch: String,
    source_head_commit_id: Option<String>,
    target_head_commit_id: Option<String>,
    merge_commit_id: Option<String>,
    created_by: Option<String>,
    merged_by: Option<String>,
    #[serde(serialize_with = "api_date::optional")]
    created_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "api_date::optional")]
    updated_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "api_date::optional")]
    closed_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "api_date::optional")]
    merged_at: Option<NaiveDateTime>,
}

const SELECT: &str = "SELECT p.id,p.title,p.description,p.status,p.source_branch,p.target_branch,
    p.source_head_commit_id,p.target_head_commit_id,p.merge_commit_id,creator.email AS created_by,merger.email AS merged_by,
    p.created_at,p.updated_at,p.closed_at,p.merged_at FROM fullrepo_pull_requests p
    LEFT JOIN fullrepo_users creator ON p.created_by=creator.id LEFT JOIN fullrepo_users merger ON p.merged_by=merger.id";

async fn by_id<'a>(conn: impl PgExecutor<'a>, repo: i64, id: i64) -> Result<Pull> {
    sqlx::query_as(&format!("{SELECT} WHERE p.repository_id=$1 AND p.id=$2"))
        .bind(repo)
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| {
            ApiError::new(
                404,
                "pull_request_not_found",
                format!("Pull request not found: {id}"),
            )
        })
}

#[derive(Deserialize)]
struct Filter {
    status: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct PullPage {
    pub limit: i64,
    pub offset: i64,
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<Filter>,
    page: Option<Extension<PullPage>>,
) -> Result<Json<Value>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let status = query
        .status
        .filter(|status| !status.is_empty())
        .map(|status| status.to_ascii_uppercase());
    if status
        .as_deref()
        .is_some_and(|status| !matches!(status, "OPEN" | "CLOSED" | "MERGED"))
    {
        return Err(ApiError::bad("Invalid pull request status"));
    }
    let page = page.map(|Extension(page)| page);
    let mut pulls: Vec<Pull> = sqlx::query_as(&format!(
        "{SELECT} WHERE p.repository_id=$1 AND ($2::varchar IS NULL OR p.status=$2)
        ORDER BY p.created_at DESC, CASE WHEN $3::bigint IS NOT NULL THEN p.id END DESC
        LIMIT $3 OFFSET $4"
    ))
    .bind(repo.id)
    .bind(status)
    .bind(page.map(|page| page.limit + 1))
    .bind(page.map_or(0, |page| page.offset))
    .fetch_all(&state.pool)
    .await?;
    let next = page.filter(|page| pulls.len() as i64 > page.limit);
    if next.is_some() {
        pulls.pop();
    }
    let mut value = json!({"pullRequests":pulls,"totalCount":pulls.len()});
    if let Some(page) = page {
        value["nextOffset"] = json!(next.map(|_| page.offset + page.limit));
    }
    Ok(Json(value))
}

async fn get_pull(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Pull>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    Ok(Json(by_id(&state.pool, repo.id, id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edit {
    title: Option<String>,
    description: Option<String>,
    source_branch: Option<String>,
    target_branch: Option<String>,
}

impl Edit {
    fn validate(&self, creating: bool) -> Result<()> {
        if (creating || self.title.is_some())
            && self
                .title
                .as_ref()
                .is_none_or(|title| title.trim().is_empty())
        {
            return Err(ApiError::validation("title", "Title is required"));
        }
        if self
            .title
            .as_ref()
            .is_some_and(|title| title.encode_utf16().count() > 200)
        {
            return Err(ApiError::validation(
                "title",
                "Title must not exceed 200 characters",
            ));
        }
        if self
            .description
            .as_ref()
            .is_some_and(|value| value.encode_utf16().count() > 4000)
        {
            return Err(ApiError::validation(
                "description",
                "Description must not exceed 4000 characters",
            ));
        }
        for (value, field) in [
            (&self.source_branch, "sourceBranch"),
            (&self.target_branch, "targetBranch"),
        ] {
            if value
                .as_ref()
                .is_some_and(|value| value.encode_utf16().count() > 255)
            {
                return Err(ApiError::validation(
                    field,
                    "Branch name must not exceed 255 characters",
                ));
            }
        }
        Ok(())
    }
}

async fn tip(
    conn: &mut PgConnection,
    repo: i64,
    branch: &str,
    kind: &str,
) -> Result<Option<String>> {
    Ok(branches::read(conn, repo, branch)
        .await?
        .ok_or_else(|| ApiError::bad(format!("{kind} branch not found: {branch}")))?
        .head_commit_id)
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Edit>,
) -> Result<(StatusCode, Json<Pull>)> {
    check_key(&key)?;
    input.validate(true)?;
    let source = input
        .source_branch
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| ApiError::validation("sourceBranch", "Source branch is required"))?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    user.require_task_branch(source)?;
    let target = input
        .target_branch
        .as_deref()
        .unwrap_or(&repo.default_branch);
    branch_name(source)?;
    branch_name(target)?;
    if source == target {
        return Err(ApiError::bad(
            "Source and target branches must be different",
        ));
    }
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let duplicate: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_pull_requests WHERE repository_id=$1
        AND source_branch=$2 AND target_branch=$3 AND status='OPEN')",
    )
    .bind(repo.id)
    .bind(source)
    .bind(target)
    .fetch_one(&mut *tx)
    .await?;
    if duplicate {
        return Err(ApiError::bad(
            "Open pull request already exists for these branches",
        ));
    }
    let source_tip = tip(&mut tx, repo.id, source, "Source").await?;
    let target_tip = tip(&mut tx, repo.id, target, "Target").await?;
    let id: i64 = sqlx::query_scalar("INSERT INTO fullrepo_pull_requests
        (repository_id,title,description,status,source_branch,target_branch,source_head_commit_id,target_head_commit_id,created_at,updated_at,created_by)
        VALUES ($1,$2,$3,'OPEN',$4,$5,$6,$7,$8,$8,$9) RETURNING id")
        .bind(repo.id).bind(input.title.as_deref().unwrap_or_default().trim()).bind(&input.description).bind(source).bind(target)
        .bind(source_tip).bind(target_tip).bind(now()).bind(user.user_id).fetch_one(&mut *tx).await?;
    let result = by_id(&mut *tx, repo.id, id).await?;
    crate::webhooks::pull_request(
        &mut tx,
        &repo,
        &user,
        "pull_request.opened",
        serde_json::to_value(&result).map_err(ApiError::internal)?,
    )
    .await?;
    tx.commit().await?;
    crate::automations::pull_opened(
        &state,
        &repo,
        crate::automations::PullContext {
            id: result.id,
            title: result.title.clone(),
            source_branch: result.source_branch.clone(),
            target_branch: result.target_branch.clone(),
            head_commit: result.source_head_commit_id.clone(),
            base_commit: result.target_head_commit_id.clone(),
        },
    );
    Ok((StatusCode::CREATED, Json(result)))
}

async fn update(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(input): Input<Edit>,
) -> Result<Json<Pull>> {
    check_key(&key)?;
    input.validate(false)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let pull = by_id(&mut *tx, repo.id, id).await?;
    if pull.status != "OPEN" {
        return Err(ApiError::bad("Only open pull requests can be updated"));
    }
    let (branch, head) = if let Some(branch) = input.target_branch {
        if branch == pull.source_branch {
            return Err(ApiError::bad(
                "Source and target branches must be different",
            ));
        }
        let head = tip(&mut tx, repo.id, &branch, "Target").await?;
        (branch, head)
    } else {
        (pull.target_branch, pull.target_head_commit_id)
    };
    sqlx::query("UPDATE fullrepo_pull_requests SET title=coalesce($2,title),description=coalesce($3,description),
        target_branch=$4,target_head_commit_id=$5,updated_at=$6 WHERE id=$1")
        .bind(id).bind(input.title.as_deref().map(str::trim)).bind(input.description).bind(branch).bind(head).bind(now())
        .execute(&mut *tx).await?;
    let result = by_id(&mut *tx, repo.id, id).await?;
    tx.commit().await?;
    Ok(Json(result))
}

async fn close(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Pull>> {
    change_status(&state, &user, &key, id, false).await
}

async fn reopen(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Pull>> {
    change_status(&state, &user, &key, id, true).await
}

async fn change_status(
    state: &AppState,
    user: &User,
    key: &str,
    id: i64,
    reopening: bool,
) -> Result<Json<Pull>> {
    check_key(key)?;
    let repo = authorized(&state.pool, user, key, Access::Read).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let pull = by_id(&mut *tx, repo.id, id).await?;
    let (status, closed) = match (reopening, pull.status.as_str()) {
        (true, "CLOSED") => ("OPEN", None),
        (true, _) => return Err(ApiError::bad("Only closed pull requests can be reopened")),
        (false, "MERGED") => return Err(ApiError::bad("Merged pull requests cannot be closed")),
        (false, "CLOSED") => return Ok(Json(pull)),
        (false, _) => ("CLOSED", Some(now())),
    };
    sqlx::query(
        "UPDATE fullrepo_pull_requests SET status=$2,closed_at=$3,updated_at=$4 WHERE id=$1",
    )
    .bind(id)
    .bind(status)
    .bind(closed)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    let result = by_id(&mut *tx, repo.id, id).await?;
    if !reopening {
        crate::webhooks::pull_request(
            &mut tx,
            &repo,
            user,
            "pull_request.closed",
            serde_json::to_value(&result).map_err(ApiError::internal)?,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(result))
}

async fn analyze(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    let pull = by_id(&mut *conn, repo.id, id).await?;
    let (source, target) = branches::branch_pair(
        &mut conn,
        &repo,
        &pull.source_branch,
        Some(&pull.target_branch),
    )
    .await?;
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

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeInput {
    message: Option<String>,
    strategy: Option<String>,
    #[serde(default)]
    auto_resolve: bool,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MergeBody {
    // Laravel encodes its empty default payload as [].
    Empty([(); 0]),
    Options(MergeInput),
}

async fn merge_pull(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    input: Option<Json<MergeBody>>,
) -> Result<Json<Value>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Merge).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let pull = by_id(&mut *tx, repo.id, id).await?;
    if pull.status != "OPEN" {
        return Err(ApiError::bad("Only open pull requests can be merged"));
    }
    let input = match input {
        Some(Json(MergeBody::Options(value))) => value,
        Some(Json(MergeBody::Empty([]))) | None => MergeInput::default(),
    };
    merge::validate_strategy(input.strategy.as_deref())?;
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
    let dry = input.dry_run;
    let old_head = crate::commits::head(&mut tx, repo.id, &pull.target_branch).await?;
    let merged = branches::perform_merge(
        &state,
        &mut tx,
        &repo,
        &user,
        Merge {
            source_branch: Some(pull.source_branch.clone()),
            target_branch: Some(pull.target_branch.clone()),
            message: input.message,
            strategy: input.strategy,
            auto_resolve: input.auto_resolve,
            dry_run: dry,
        },
        Some(id),
    )
    .await
    .map_err(ApiError::into_pr_error);
    if dry {
        tx.rollback().await?;
        return branches::dry_run(merged);
    }
    let merged = merged?;
    let head = merged.0["branch"]["headCommitId"].as_str();
    sqlx::query(
        "UPDATE fullrepo_pull_requests SET status='MERGED',merged_at=$2,updated_at=$2,merged_by=$3,
        merge_commit_id=$4,target_head_commit_id=$4 WHERE id=$1",
    )
    .bind(id)
    .bind(now())
    .bind(user.user_id)
    .bind(head)
    .execute(&mut *tx)
    .await?;
    let result = by_id(&mut *tx, repo.id, id).await?;
    let result = serde_json::to_value(result).map_err(ApiError::internal)?;
    crate::webhooks::pull_request(&mut tx, &repo, &user, "pull_request.merged", result.clone())
        .await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "merge",
        &pull.target_branch,
        json!({"source":pull.source_branch,"target":pull.target_branch,"commit":head,"pullId":id}),
    )
    .await;
    if let Some(head) = head {
        crate::automations::pushed(
            &state,
            &repo,
            &pull.target_branch,
            old_head.as_deref(),
            head,
        );
        crate::findings::recheck(
            &state,
            repo.id,
            &pull.target_branch,
            old_head.as_deref(),
            head,
        )
        .await;
        crate::docs::recheck(
            &state,
            &repo,
            &pull.target_branch,
            old_head.as_deref(),
            head,
        )
        .await;
    }
    Ok(Json(result))
}
