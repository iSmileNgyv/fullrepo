//! Repository side of an external task: the view over task tokens, their branch, changes, blocked
//! attempts, findings, pull requests and report pages. FullRepo has no task entity.
use crate::{
    api_date, audit,
    auth::User,
    branches,
    commits::Graph,
    error::{ApiError, Params, Result},
    findings, merge,
    repositories::{authorized, Access},
    task_tokens, AppState,
};
use axum::{
    extract::{Extension, Path, State},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, NaiveDateTime};
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_FILES: usize = 1000;
const MAX_ROWS: i64 = 100;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/tasks", get(list))
        .route("/api/repositories/{key}/tasks/{task_ref}", get(detail))
}

#[derive(Deserialize)]
struct Page {
    before: Option<String>,
    limit: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct Row {
    task_ref: String,
    branch: Option<String>,
    tokens: i64,
    active_tokens: i64,
    last_activity_at: NaiveDateTime,
    finish_status: Option<String>,
}

pub(crate) const SUMMARY_COLUMNS: &str = "task_ref,max(task_branch) AS branch,count(*) AS tokens,
    greatest(max(created_at),max(last_used_at),max(finished_at)) AS last_activity_at,
    (array_agg(finish_status ORDER BY finished_at DESC) FILTER (WHERE finish_status IS NOT NULL))[1] AS finish_status";

/// Cursor: microseconds since the epoch of the last activity, `_`, and the task reference.
fn cursor(before: &str) -> Result<(NaiveDateTime, String)> {
    let invalid = || ApiError::validation("before", "Use the nextBefore value of a previous page");
    let (micros, task_ref) = before.split_once('_').ok_or_else(invalid)?;
    let at = micros
        .parse::<i64>()
        .ok()
        .and_then(DateTime::from_timestamp_micros)
        .ok_or_else(invalid)?;
    Ok((at.naive_utc(), task_ref.to_owned()))
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(page): Params<Page>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let limit = page.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(ApiError::validation(
            "limit",
            "Use a limit between 1 and 200",
        ));
    }
    let before = page.before.as_deref().map(cursor).transpose()?;
    let mut rows: Vec<Row> = sqlx::query_as(
        &format!("SELECT {SUMMARY_COLUMNS},
                count(*) FILTER (WHERE NOT is_revoked AND (expires_at IS NULL OR expires_at > $2)) AS active_tokens
         FROM fullrepo_user_tokens WHERE repository_id=$1 AND task_ref IS NOT NULL
         GROUP BY task_ref
         HAVING $3::timestamp IS NULL
             OR (greatest(max(created_at),max(last_used_at),max(finished_at)),task_ref) < ($3,$4)
         ORDER BY last_activity_at DESC,task_ref DESC LIMIT $5"),
    )
    .bind(repo.id)
    .bind(crate::auth::now())
    .bind(before.as_ref().map(|(at, _)| *at))
    .bind(before.as_ref().map(|(_, task_ref)| task_ref.clone()))
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await?;
    let next_before = if rows.len() > limit as usize {
        rows.pop();
        rows.last().map(|row| {
            format!(
                "{}_{}",
                row.last_activity_at.and_utc().timestamp_micros(),
                row.task_ref
            )
        })
    } else {
        None
    };
    let tasks: Vec<_> = rows
        .into_iter()
        .map(|row| {
            json!({"taskRef":row.task_ref,"branch":row.branch,"tokens":row.tokens,
                "activeTokens":row.active_tokens,
                "lastActivityAt":api_date::format(row.last_activity_at),
                "finishStatus":row.finish_status})
        })
        .collect();
    Ok(Json(json!({"tasks":tasks,"nextBefore":next_before})))
}

async fn detail(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, task_ref)): Path<(String, String)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let (_, manage) = task_tokens::visibility(&state, &user, &key).await?;
    let (branch, ids) = task_branch(&state.pool, repo.id, &task_ref).await?;
    let tokens =
        task_tokens::task_summaries(&state.pool, repo.id, &task_ref, manage, user.user_id).await?;
    let mut conn = state.pool.acquire().await?;
    let changes = branch_changes(&mut conn, repo.id, &branch, &repo.default_branch).await?;
    let head = changes.head.clone();
    let changes = json!({"baseCommitId":changes.base,"headCommitId":changes.head,
        "files":changes.files.iter().map(|(path, change)| json!({"path":path,"change":change})).collect::<Vec<_>>(),
        "truncated":changes.truncated});

    let blocked = audit::blocked_for_tokens(&state.pool, repo.id, &ids, MAX_ROWS).await?;
    let findings = findings::for_branch(&mut conn, repo.id, &branch, MAX_ROWS).await?;
    let pulls: Vec<(i64, String, String, String)> = sqlx::query_as(
        "SELECT id,title,status,target_branch FROM fullrepo_pull_requests
         WHERE repository_id=$1 AND source_branch=$2 ORDER BY id DESC LIMIT $3",
    )
    .bind(repo.id)
    .bind(&branch)
    .bind(MAX_ROWS)
    .fetch_all(&mut *conn)
    .await?;
    let pulls: Vec<_> = pulls
        .into_iter()
        .map(|(id, title, status, target)| {
            json!({"id":id,"title":title,"status":status,"targetBranch":target})
        })
        .collect();
    let reports = crate::docs::task_reports(&mut conn, repo.id, &task_ref).await?;
    // S5: the caller's own latest checkpoint of the task (get_checkpoint has the rest).
    let checkpoint =
        crate::checkpoints::latest_for_task(&state.pool, repo.id, user.user_id, &task_ref).await?;
    Ok(Json(json!({
        "taskRef":task_ref,"branch":branch,"branchHead":head,"defaultBranch":repo.default_branch,
        "tokens":tokens,"changes":changes,"blocked":blocked,"findings":findings,
        "pulls":pulls,"reports":reports,"checkpoint":checkpoint
    })))
}

/// Branch and token ids of a task of this repository.
pub(crate) async fn task_branch(
    pool: &sqlx::PgPool,
    repo: i64,
    task_ref: &str,
) -> Result<(String, Vec<i64>)> {
    let (branch, ids): (Option<String>, Vec<i64>) = sqlx::query_as(
        "SELECT max(task_branch),array_agg(id) FROM fullrepo_user_tokens
         WHERE repository_id=$1 AND task_ref=$2 HAVING count(*)>0",
    )
    .bind(repo)
    .bind(task_ref)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| ApiError::new(404, "task_not_found", format!("Task not found: {task_ref}")))?;
    Ok((branch.unwrap_or_else(|| format!("ai/{task_ref}")), ids))
}

pub(crate) struct BranchChanges {
    pub base: Option<String>,
    pub head: Option<String>,
    /// Path and `ADDED` / `DELETED` / `MODIFIED`, sorted by path, at most MAX_FILES.
    pub files: Vec<(String, &'static str)>,
    pub truncated: bool,
}

/// Files a branch changed since its merge base with the default branch.
pub(crate) async fn branch_changes(
    conn: &mut sqlx::PgConnection,
    repo: i64,
    branch: &str,
    default_branch: &str,
) -> Result<BranchChanges> {
    let head = branches::read(&mut *conn, repo, branch)
        .await?
        .and_then(|row| row.head_commit_id);
    let default_head = branches::read(&mut *conn, repo, default_branch)
        .await?
        .and_then(|row| row.head_commit_id);
    let mut changes = BranchChanges {
        base: None,
        head: head.clone(),
        files: Vec::new(),
        truncated: false,
    };
    let Some(head) = &head else {
        return Ok(changes);
    };
    let graph = Graph::load(conn, repo).await?;
    changes.base = default_head
        .as_deref()
        .and_then(|default| graph.merge_base(default, head))
        .map(str::to_owned);
    let after = merge::snapshot(conn, repo, head).await?;
    let before = match &changes.base {
        Some(base) => merge::snapshot(conn, repo, base).await?.files,
        None => Default::default(),
    };
    let side = |files: &std::collections::BTreeMap<String, Option<String>>, path: &str| {
        files.get(path).cloned().flatten()
    };
    let paths: std::collections::BTreeSet<_> = before.keys().chain(after.files.keys()).collect();
    for path in paths {
        let (old, new) = (side(&before, path), side(&after.files, path));
        if old == new {
            continue;
        }
        if changes.files.len() == MAX_FILES {
            changes.truncated = true;
            break;
        }
        let change = match (&old, &new) {
            (None, _) => "ADDED",
            (_, None) => "DELETED",
            _ => "MODIFIED",
        };
        changes.files.push((path.clone(), change));
    }
    Ok(changes)
}
