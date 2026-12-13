//! Lists of the caller's own workspaces and executions, newest first, for one repository or for all
//! repositories the caller can still read. The same ownership rule as reading one: a workspace belongs
//! to its creator, and a task token reaches only the workspaces it created, in its own repository.
//! Nothing here starts, changes or reaches a runner.

use super::{task_token, view, Execution, Workspace};
use crate::{
    auth::{now, User},
    error::{ApiError, Params, Result},
    repositories::{authorized, Access},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;
const WORKSPACE_STATES: &[&str] = &[
    "open",
    "closed",
    "creating",
    "ready",
    "failed",
    "destroying",
    "destroyed",
    "expired",
];
const EXECUTION_STATES: &[&str] = &[
    "active",
    "finished",
    "running",
    "completed",
    "failed",
    "timed_out",
    "cancelled",
    "lost",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WorkspaceQuery {
    /// `open` (creating, ready or destroying, not expired), `closed`, or one status.
    status: Option<String>,
    runner_id: Option<String>,
    /// The `id` of the last workspace of the previous page.
    before: Option<String>,
    limit: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExecutionQuery {
    /// `active` (running), `finished`, or one status.
    status: Option<String>,
    workspace_id: Option<String>,
    /// The `id` of the last execution of the previous page.
    before: Option<String>,
    limit: Option<i64>,
}

fn limit(value: Option<i64>) -> Result<i64> {
    let limit = value.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::validation("limit", "Use 1 to 100"));
    }
    Ok(limit)
}

fn state_filter(value: Option<String>, allowed: &[&str]) -> Result<Option<String>> {
    match value {
        Some(value) if !allowed.contains(&value.as_str()) => Err(ApiError::validation(
            "status",
            &format!("Use one of: {}", allowed.join(", ")),
        )),
        value => Ok(value),
    }
}

#[derive(sqlx::FromRow)]
struct ListedWorkspace {
    #[sqlx(flatten)]
    workspace: Workspace,
    repo_key: String,
    task_token_id: Option<i64>,
    finished_at: Option<chrono::NaiveDateTime>,
}

#[derive(sqlx::FromRow)]
struct ListedExecution {
    #[sqlx(flatten)]
    execution: Execution,
    repo_key: String,
    profile: String,
}

/// The repository a task token is bound to: it lists only there, whatever was asked.
fn scope(user: &User, repository: Option<i64>) -> Option<i64> {
    user.task_repository_id.or(repository)
}

/// Keeps the rows of repositories the caller can still read (access can be withdrawn after a
/// workspace was created). Each repository is checked once.
async fn readable<T>(
    state: &AppState,
    user: &User,
    rows: Vec<T>,
    key: impl Fn(&T) -> &str,
) -> Vec<T> {
    let mut allowed: HashMap<String, bool> = HashMap::new();
    let mut kept = Vec::with_capacity(rows.len());
    for row in rows {
        let repo = key(&row).to_owned();
        let ok = match allowed.get(&repo) {
            Some(ok) => *ok,
            None => {
                let ok = authorized(&state.pool, user, &repo, Access::Read)
                    .await
                    .is_ok();
                allowed.insert(repo, ok);
                ok
            }
        };
        if ok {
            kept.push(row);
        }
    }
    kept
}

async fn workspaces(
    state: &AppState,
    user: &User,
    repository: Option<i64>,
    query: WorkspaceQuery,
) -> Result<Json<Value>> {
    let limit = limit(query.limit)?;
    let status = state_filter(query.status, WORKSPACE_STATES)?;
    let rows: Vec<ListedWorkspace> = sqlx::query_as(
        "SELECT w.id,w.runner_id,r.name AS runner_name,w.profile,w.network,w.status,w.limits,w.error,
                w.created_at,w.expires_at,w.source_ref,w.branch,w.base_commit,w.source,w.project,
                (r.revoked_at IS NULL AND r.user_id=w.user_id AND EXISTS (SELECT FROM fullrepo_runner_repositories a
                    WHERE a.runner_id=r.id AND a.repository_id=w.repository_id)) AS runner_allowed,
                p.repo_key,w.task_token_id,w.finished_at
         FROM fullrepo_workspaces w JOIN fullrepo_runners r ON r.id=w.runner_id
              JOIN fullrepo_repositories p ON p.id=w.repository_id
         WHERE w.user_id=$1 AND ($2::bigint IS NULL OR w.repository_id=$2)
           AND ($3::bigint IS NULL OR w.task_token_id=$3)
           AND ($4::text IS NULL
                OR ($4='open' AND w.status IN ('creating','ready','destroying') AND w.expires_at>$8)
                OR ($4='closed' AND NOT (w.status IN ('creating','ready','destroying') AND w.expires_at>$8))
                OR ($4='expired' AND (w.status='expired' OR (w.status='ready' AND w.expires_at<=$8)))
                OR ($4 NOT IN ('open','closed','expired') AND w.status=$4
                    AND NOT (w.status='ready' AND w.expires_at<=$8)))
           AND ($5::text IS NULL OR w.runner_id=$5)
           AND ($6::text IS NULL OR (w.created_at,w.id) <
                (SELECT b.created_at,b.id FROM fullrepo_workspaces b WHERE b.id=$6))
         ORDER BY w.created_at DESC,w.id DESC LIMIT $7",
    )
    .bind(user.user_id)
    .bind(scope(user, repository))
    .bind(task_token(user))
    .bind(&status)
    .bind(&query.runner_id)
    .bind(&query.before)
    .bind(limit + 1)
    .bind(now())
    .fetch_all(&state.pool)
    .await?;
    let more = rows.len() as i64 > limit;
    let page: Vec<ListedWorkspace> = rows.into_iter().take(limit as usize).collect();
    let next_before = more
        .then(|| page.last().map(|row| row.workspace.id.clone()))
        .flatten();
    let page = if repository.is_some() {
        page
    } else {
        readable(state, user, page, |row| &row.repo_key).await
    };
    let items: Vec<Value> = page
        .iter()
        .map(|row| {
            let mut value = view(state, &row.workspace);
            value["repository"] = json!(row.repo_key);
            value["runnerAllowed"] = json!(row.workspace.runner_allowed);
            value["byTaskToken"] = json!(row.task_token_id.is_some());
            value["finishedAt"] = json!(row.finished_at.map(crate::api_date::format));
            value
        })
        .collect();
    Ok(Json(json!({"workspaces":items,"nextBefore":next_before})))
}

async fn executions(
    state: &AppState,
    user: &User,
    repository: Option<i64>,
    query: ExecutionQuery,
) -> Result<Json<Value>> {
    let limit = limit(query.limit)?;
    let status = state_filter(query.status, EXECUTION_STATES)?;
    let rows: Vec<ListedExecution> = sqlx::query_as(
        "SELECT e.*,p.repo_key,w.profile
         FROM fullrepo_executions e JOIN fullrepo_workspaces w ON w.id=e.workspace_id
              JOIN fullrepo_repositories p ON p.id=w.repository_id
         WHERE w.user_id=$1 AND ($2::bigint IS NULL OR w.repository_id=$2)
           AND ($3::bigint IS NULL OR w.task_token_id=$3)
           AND ($4::text IS NULL OR ($4='active' AND e.status='running')
                OR ($4='finished' AND e.status<>'running') OR e.status=$4)
           AND ($5::text IS NULL OR e.workspace_id=$5)
           AND ($6::text IS NULL OR (e.created_at,e.id) <
                (SELECT b.created_at,b.id FROM fullrepo_executions b WHERE b.id=$6))
         ORDER BY e.created_at DESC,e.id DESC LIMIT $7",
    )
    .bind(user.user_id)
    .bind(scope(user, repository))
    .bind(task_token(user))
    .bind(&status)
    .bind(&query.workspace_id)
    .bind(&query.before)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await?;
    let more = rows.len() as i64 > limit;
    let page: Vec<ListedExecution> = rows.into_iter().take(limit as usize).collect();
    let next_before = more
        .then(|| page.last().map(|row| row.execution.id.clone()))
        .flatten();
    let page = if repository.is_some() {
        page
    } else {
        readable(state, user, page, |row| &row.repo_key).await
    };
    let items: Vec<Value> = page
        .iter()
        .map(|row| {
            let mut value = row.execution.view();
            value["repository"] = json!(row.repo_key);
            value["backend"] = json!(if row.profile == super::native::PROFILE { "native" } else { "sandbox" });
            value["runner"] = json!({"id":row.execution.runner_id,
                "status":if state.runners.online(&row.execution.runner_id) {"online"} else {"offline"}});
            value
        })
        .collect();
    Ok(Json(json!({"executions":items,"nextBefore":next_before})))
}

pub(super) async fn repository_workspaces(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<WorkspaceQuery>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    workspaces(&state, &user, Some(repo.id), query).await
}

pub(super) async fn own_workspaces(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Params(query): Params<WorkspaceQuery>,
) -> Result<Json<Value>> {
    workspaces(&state, &user, None, query).await
}

pub(super) async fn repository_executions(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<ExecutionQuery>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    executions(&state, &user, Some(repo.id), query).await
}

pub(super) async fn own_executions(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Params(query): Params<ExecutionQuery>,
) -> Result<Json<Value>> {
    executions(&state, &user, None, query).await
}
