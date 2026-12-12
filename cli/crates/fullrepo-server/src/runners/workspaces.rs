//! Workspaces and executions as callers see them. A workspace belongs to one user, one repository
//! and one runner; every request checks all three again. MCP tools go through these handlers.

use super::{new_id, offline, supported, LEASE_SECONDS};
use crate::{
    api_date, audit,
    auth::{now, ActorKind, User},
    error::{ApiError, Input, Params, Result},
    repositories::{authorized, Access, Repository},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::{Duration, NaiveDateTime};
use fullrepo_runner::protocol::{check_path, tool, JobError, JobRef, Message, MAX_FILE_BYTES};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration as Wait;

const MAX_TTL_MINUTES: i64 = 240;
const MAX_TIMEOUT_SECONDS: i32 = 600;
const MAX_COMMAND_BYTES: usize = 16 * 1024;
/// A tool call must end before the MCP call timeout (30 s).
const MAX_WAIT_SECONDS: i64 = 20;
const JOB_SECONDS: i64 = 25;
const TAIL_CHARS: usize = 4000;

pub(super) fn routes() -> Router<AppState> {
    const WORKSPACE: &str = "/api/repositories/{key}/workspaces/{id}";
    const EXECUTION: &str = "/api/repositories/{key}/executions/{id}";
    Router::new()
        .route("/api/repositories/{key}/workspaces", post(create))
        .route(WORKSPACE, get(read))
        .route(
            &format!("{WORKSPACE}/files"),
            get(read_file).post(write_file),
        )
        .route(&format!("{WORKSPACE}/executions"), post(start))
        .route(&format!("{WORKSPACE}/destroy"), post(destroy))
        .route(EXECUTION, get(execution))
        .route(&format!("{EXECUTION}/logs"), get(logs))
        .route(&format!("{EXECUTION}/cancel"), post(cancel))
        .route("/api/image-probe/{seed}", get(image_probe_answer))
}

#[derive(sqlx::FromRow)]
struct Workspace {
    id: String,
    runner_id: String,
    runner_name: String,
    runner_allowed: bool,
    profile: String,
    network: String,
    status: String,
    limits: Option<Value>,
    error: Option<String>,
    created_at: NaiveDateTime,
    expires_at: NaiveDateTime,
}

/// The caller's own workspaces. A task token reaches only those it created itself.
const WORKSPACE: &str = "SELECT w.id,w.runner_id,r.name AS runner_name,w.profile,w.network,w.status,w.limits,w.error,
        w.created_at,w.expires_at,
        (r.revoked_at IS NULL AND r.user_id=w.user_id AND EXISTS (SELECT FROM fullrepo_runner_repositories a
            WHERE a.runner_id=r.id AND a.repository_id=w.repository_id)) AS runner_allowed
     FROM fullrepo_workspaces w JOIN fullrepo_runners r ON r.id=w.runner_id
     WHERE w.repository_id=$1 AND w.user_id=$2 AND ($3::bigint IS NULL OR w.task_token_id=$3)";

fn task_token(user: &User) -> Option<i64> {
    user.task_repository_id.and(user.token_id)
}

async fn find(state: &AppState, repo: &Repository, user: &User, id: &str) -> Result<Workspace> {
    sqlx::query_as(&format!("{WORKSPACE} AND w.id=$4"))
        .bind(repo.id)
        .bind(user.user_id)
        .bind(task_token(user))
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or_else(|| ApiError::new(404, "workspace_not_found", "Workspace not found"))
}

/// A workspace that can take work now.
async fn usable(
    state: &AppState,
    user: &User,
    key: &str,
    id: &str,
    access: Access,
) -> Result<(Repository, Workspace)> {
    let repo = authorized(&state.pool, user, key, access).await?;
    let workspace = find(state, &repo, user, id).await?;
    if !workspace.runner_allowed {
        return Err(ApiError::forbidden(
            "The runner of this workspace may no longer run code of this repository",
        ));
    }
    if workspace.status != "ready" || workspace.expires_at <= now() {
        return Err(ApiError::new(
            409,
            "workspace_not_ready",
            format!("The workspace is {}", current_status(&workspace)),
        ));
    }
    if !state.runners.online(&workspace.runner_id) {
        return Err(refusal(offline()));
    }
    Ok((repo, workspace))
}

fn current_status(workspace: &Workspace) -> &str {
    if workspace.status == "ready" && workspace.expires_at <= now() {
        "expired"
    } else {
        &workspace.status
    }
}

/// A runner's error as an API error. Its text comes from the runner's machine: shortened, and the
/// code is one of ours.
fn refusal(error: JobError) -> ApiError {
    let (status, code) = match error.code.as_str() {
        "file_not_found" => (404, "file_not_found"),
        "workspace_not_found" => (409, "workspace_lost"),
        "conflict" => (409, "conflict"),
        "runner_full" => (409, "runner_full"),
        "runner_offline" => (409, "runner_offline"),
        "no_space" => (409, "no_space"),
        "symlink_refused" => (400, "symlink_refused"),
        "invalid_path" => (400, "invalid_path"),
        "file_too_large" => (400, "file_too_large"),
        "unknown_profile" => (400, "unknown_profile"),
        "runner_timeout" => (504, "runner_timeout"),
        "isolation_failed" => (502, "isolation_failed"),
        "image_missing" => (409, "image_missing"),
        _ => (502, "runner_error"),
    };
    ApiError::new(status, code, super::clipped(&error.message, 500))
}

fn view(state: &AppState, workspace: &Workspace) -> Value {
    json!({"id":workspace.id,"status":current_status(workspace),"profile":workspace.profile,
        "runner":{"id":workspace.runner_id,"name":workspace.runner_name,
            "status":if state.runners.online(&workspace.runner_id) {"online"} else {"offline"}},
        "limits":workspace.limits,"error":workspace.error,"network":workspace.network,
        "createdAt":api_date::format(workspace.created_at),"expiresAt":api_date::format(workspace.expires_at)})
}

fn check_key(key: Option<&str>) -> Result<()> {
    if key.is_some_and(|key| !(1..=100).contains(&key.len()) || key.chars().any(char::is_control)) {
        return Err(ApiError::validation(
            "idempotencyKey",
            "Use 1-100 characters",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    runner_id: String,
    profile: Option<String>,
    ttl_minutes: Option<i64>,
    idempotency_key: Option<String>,
    /// Network access of the workspace. `none` is the only policy until the egress proxy (S3).
    network: Option<String>,
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Create>,
) -> Result<(StatusCode, Json<Value>)> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    check_key(input.idempotency_key.as_deref())?;
    let profile = input.profile.unwrap_or_else(|| "python".into());
    if profile.is_empty() || profile.len() > 50 || profile.contains('\0') {
        return Err(ApiError::validation("profile", "Unknown profile"));
    }
    let network = input.network.unwrap_or_else(|| "none".into());
    if network != "none" {
        return Err(ApiError::new(
            400,
            "network_policy_unsupported",
            "Workspaces have no network access; the only network policy is \"none\"",
        ));
    }
    let ttl = input.ttl_minutes.unwrap_or(60);
    if !(1..=MAX_TTL_MINUTES).contains(&ttl) {
        return Err(ApiError::validation("ttlMinutes", "Use 1 to 240 minutes"));
    }
    let mut tx = state.pool.begin().await?;
    crate::auth::lock_token_owner(&mut tx, user.user_id).await?;
    if let Some(idempotency) = &input.idempotency_key {
        let known: Option<String> = sqlx::query_scalar(
            "SELECT id FROM fullrepo_workspaces WHERE user_id=$1 AND idempotency_key=$2",
        )
        .bind(user.user_id)
        .bind(idempotency)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(id) = known {
            drop(tx);
            let workspace = find(&state, &repo, &user, &id).await?;
            return Ok((StatusCode::OK, Json(view(&state, &workspace))));
        }
    }
    let (capabilities, paused): (Value, bool) = sqlx::query_as(
        "SELECT r.capabilities,r.paused_at IS NOT NULL FROM fullrepo_runners r
         JOIN fullrepo_runner_repositories a ON a.runner_id=r.id
         WHERE r.id=$1 AND r.user_id=$2 AND a.repository_id=$3 AND r.revoked_at IS NULL",
    )
    .bind(&input.runner_id)
    .bind(user.user_id)
    .bind(repo.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        ApiError::new(
            404,
            "runner_not_found",
            "No such runner for this repository",
        )
    })?;
    if !supported(&capabilities) {
        return Err(ApiError::new(
            409,
            "runner_unsupported",
            "This runner has no sandbox; workspaces need one",
        ));
    }
    if paused {
        return Err(ApiError::new(
            409,
            "runner_paused",
            "The runner's owner paused it; it takes no new workspace",
        ));
    }
    if !state.runners.online(&input.runner_id) {
        return Err(refusal(offline()));
    }
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_workspaces WHERE user_id=$1 AND status IN ('creating','ready')",
    )
    .bind(user.user_id)
    .fetch_one(&mut *tx)
    .await?;
    let limit = state.config.fullrepo.runners.max_workspaces_per_user;
    if open >= limit {
        return Err(ApiError::new(
            409,
            "workspace_limit",
            format!("You have {open} open workspaces; destroy one first"),
        ));
    }
    let id = new_id("wsp");
    sqlx::query(
        "INSERT INTO fullrepo_workspaces
           (id,repository_id,user_id,task_token_id,runner_id,profile,status,idempotency_key,created_at,expires_at,network)
         VALUES ($1,$2,$3,$4,$5,$6,'creating',$7,$8,$9,$10)",
    )
    .bind(&id)
    .bind(repo.id)
    .bind(user.user_id)
    .bind(task_token(&user))
    .bind(&input.runner_id)
    .bind(&profile)
    .bind(&input.idempotency_key)
    .bind(now())
    .bind(now() + Duration::minutes(ttl))
    .bind(&network)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "workspace.create",
        &id,
        json!({"workspaceId":id,"runnerId":input.runner_id,"profile":profile}),
    )
    .await;
    // Survives a caller that gives up waiting.
    let creation = tokio::spawn({
        let (state, id, runner) = (state.clone(), id.clone(), input.runner_id);
        async move {
            let job = json!({"workspace_id":id,"profile":profile,"ttl_s":ttl*60,"limits":{}});
            let result = state
                .runners
                .call(&runner, &id, tool::CREATE, job, 60)
                .await;
            let (status, limits, error) = match result {
                Ok(value) => ("ready", Some(value["limits"].clone()), None),
                Err(error) => (
                    "failed",
                    None,
                    Some(super::clipped(&error.to_string(), 600)),
                ),
            };
            let updated = sqlx::query(
                "UPDATE fullrepo_workspaces SET status=$2,limits=$3,error=$4,
                        finished_at=CASE WHEN $2='failed' THEN $5 END
                 WHERE id=$1 AND status='creating'",
            )
            .bind(&id)
            .bind(status)
            .bind(limits)
            .bind(error)
            .bind(now())
            .execute(&state.pool)
            .await;
            // Destroyed, or given up, while it was being created.
            if status == "failed" || !updated.is_ok_and(|rows| rows.rows_affected() == 1) {
                remove(&state, &runner, &id);
            }
        }
    });
    let _ = tokio::time::timeout(Wait::from_secs(MAX_WAIT_SECONDS as u64), creation).await;
    let workspace = find(&state, &repo, &user, &id).await?;
    Ok((StatusCode::CREATED, Json(view(&state, &workspace))))
}

async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let workspace = find(&state, &repo, &user, &id).await?;
    let mut value = view(&state, &workspace);
    let executions: Vec<Execution> = sqlx::query_as(
        "SELECT * FROM fullrepo_executions WHERE workspace_id=$1 ORDER BY created_at DESC LIMIT 10",
    )
    .bind(&id)
    .fetch_all(&state.pool)
    .await?;
    value["executions"] = executions.iter().map(Execution::view).collect();
    Ok(Json(value))
}

/// Removes a sandbox in the background. If that fails, the next reconciliation or the runner's own
/// expiry removes it.
pub(super) fn remove(state: &AppState, runner: &str, id: &str) {
    let (state, runner, id) = (state.clone(), runner.to_owned(), id.to_owned());
    tokio::spawn(async move {
        let _ = destroy_on_runner(&state, &runner, &id).await;
    });
}

async fn destroy_on_runner(state: &AppState, runner: &str, id: &str) -> Result<bool> {
    let job = json!({"workspace_id":id});
    if state
        .runners
        .call(runner, id, tool::DESTROY, job, JOB_SECONDS)
        .await
        .is_err()
    {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE fullrepo_workspaces SET status='destroyed',finished_at=$2 WHERE id=$1 AND status='destroying'",
    )
    .bind(id)
    .bind(now())
    .execute(&state.pool)
    .await?;
    Ok(true)
}

/// Read access is enough: giving up one's own workspace changes nothing for others.
async fn destroy(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let workspace = find(&state, &repo, &user, &id).await?;
    if matches!(
        workspace.status.as_str(),
        "creating" | "ready" | "destroying"
    ) {
        sqlx::query(
            "UPDATE fullrepo_workspaces SET status='destroying' WHERE id=$1 AND status IN ('creating','ready')",
        )
        .bind(&id)
        .execute(&state.pool)
        .await?;
        let running: Option<String> = sqlx::query_scalar(
            "UPDATE fullrepo_executions SET status='cancelled',error='The workspace was destroyed',finished_at=$2
             WHERE workspace_id=$1 AND status='running' RETURNING id",
        )
        .bind(&id)
        .bind(now())
        .fetch_optional(&state.pool)
        .await?;
        if let Some(job_id) = running {
            let job = JobRef { job_id, attempt: 1 };
            let _ = state
                .runners
                .send(&workspace.runner_id, Message::JobRevoked(job));
        }
        destroy_on_runner(&state, &workspace.runner_id, &id).await?;
        audit::allowed(
            &state.pool,
            &user,
            Some(repo.id),
            "workspace.destroy",
            &id,
            json!({"workspaceId":id}),
        )
        .await;
    }
    let workspace = find(&state, &repo, &user, &id).await?;
    Ok(Json(view(&state, &workspace)))
}

// ------------------------------------------------------------------ files

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadFile {
    path: String,
    start_line: Option<usize>,
    end_line: Option<usize>,
}

fn workspace_path(path: &str) -> Result<()> {
    check_path(path).map_err(|error| ApiError::new(400, "invalid_path", error.to_string()))
}

async fn read_file(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<ReadFile>,
) -> Result<Json<Value>> {
    use base64::Engine;
    workspace_path(&query.path)?;
    let (_, workspace) = usable(&state, &user, &key, &id, Access::Read).await?;
    let job = json!({"worktree_id":id,"path":query.path});
    let file = state
        .runners
        .call(&workspace.runner_id, &id, tool::READ, job, JOB_SECONDS)
        .await
        .map_err(refusal)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(file["content"].as_str().unwrap_or_default())
        .ok()
        .filter(|bytes| bytes.len() <= MAX_FILE_BYTES)
        .ok_or_else(|| {
            refusal(JobError::new(
                "runner_error",
                "The runner sent an invalid file",
            ))
        })?;
    // Computed here: the hash always belongs to the content returned.
    let hash = fullrepo_runner::protocol::sha256_hex(&bytes);
    let size = bytes.len();
    let Some(text) = String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
    else {
        return Ok(Json(
            json!({"path":query.path,"size":size,"hash":hash,"binary":true,"content":null}),
        ));
    };
    let mut value = json!({"path":query.path,"size":size,"hash":hash,"binary":false});
    if query.start_line.is_some() || query.end_line.is_some() {
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let start = query.start_line.unwrap_or(1).max(1);
        let end = query.end_line.unwrap_or(lines.len()).min(lines.len());
        value["startLine"] = json!(start);
        value["endLine"] = json!(end);
        value["totalLines"] = json!(lines.len());
        value["content"] = json!(lines.get(start - 1..end).unwrap_or_default().concat());
    } else {
        value["content"] = json!(text);
    }
    Ok(Json(value))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteFile {
    path: String,
    content: String,
    expected_hash: Option<String>,
}

async fn write_file(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(input): Input<WriteFile>,
) -> Result<Json<Value>> {
    workspace_path(&input.path)?;
    if input.content.len() > MAX_FILE_BYTES {
        return Err(ApiError::new(
            400,
            "file_too_large",
            format!("A file may have at most {MAX_FILE_BYTES} bytes"),
        ));
    }
    let (_, workspace) = usable(&state, &user, &key, &id, Access::Push).await?;
    let job = json!({"worktree_id":id,"path":input.path,"content":input.content,
        "expected_sha256":input.expected_hash});
    let result = state
        .runners
        .call(&workspace.runner_id, &id, tool::WRITE, job, JOB_SECONDS)
        .await
        .map_err(refusal)?;
    Ok(Json(
        json!({"path":input.path,"hash":result["sha256"].as_str(),"size":input.content.len(),
        "created":result["created"]==true}),
    ))
}

// ------------------------------------------------------------------ executions

#[derive(sqlx::FromRow)]
struct Execution {
    id: String,
    workspace_id: String,
    runner_id: String,
    command: String,
    status: String,
    exit_code: Option<i32>,
    error: Option<String>,
    duration_ms: Option<i64>,
    log_bytes: i64,
    log_truncated: bool,
    cancel_requested_at: Option<NaiveDateTime>,
    created_at: NaiveDateTime,
    finished_at: Option<NaiveDateTime>,
}

impl Execution {
    fn view(&self) -> Value {
        json!({"id":self.id,"workspaceId":self.workspace_id,"status":self.status,"exitCode":self.exit_code,
            "command":self.command.chars().take(500).collect::<String>(),"error":self.error,
            "durationMs":self.duration_ms,"logBytes":self.log_bytes,"logTruncated":self.log_truncated,
            "cancelRequested":self.cancel_requested_at.is_some(),
            "createdAt":api_date::format(self.created_at),"finishedAt":self.finished_at.map(api_date::format)})
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Start {
    command: String,
    timeout_seconds: Option<i32>,
    idempotency_key: Option<String>,
}

async fn start(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(input): Input<Start>,
) -> Result<(StatusCode, Json<Value>)> {
    check_key(input.idempotency_key.as_deref())?;
    if input.command.trim().is_empty()
        || input.command.len() > MAX_COMMAND_BYTES
        || input.command.contains('\0')
    {
        return Err(ApiError::validation("command", "Use 1 to 16384 bytes"));
    }
    let timeout = input.timeout_seconds.unwrap_or(120);
    if !(1..=MAX_TIMEOUT_SECONDS).contains(&timeout) {
        return Err(ApiError::validation(
            "timeoutSeconds",
            "Use 1 to 600 seconds",
        ));
    }
    let (repo, workspace) = usable(&state, &user, &key, &id, Access::Push).await?;
    let mut tx = state.pool.begin().await?;
    // One start of this user at a time, so that the rate below is exact under concurrent calls.
    crate::auth::lock_token_owner(&mut tx, user.user_id).await?;
    // Destroying, withdrawing or expiring the workspace waits for this row lock, and this waits
    // for them: an execution is only ever added to a workspace that is still ready.
    let open: Option<bool> = sqlx::query_scalar(
        "SELECT status='ready' AND expires_at>$2 FROM fullrepo_workspaces WHERE id=$1 FOR SHARE",
    )
    .bind(&id)
    .bind(now())
    .fetch_optional(&mut *tx)
    .await?;
    if open != Some(true) {
        return Err(ApiError::new(
            409,
            "workspace_not_ready",
            "The workspace is no longer ready",
        ));
    }
    let started: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_executions e JOIN fullrepo_workspaces w ON w.id=e.workspace_id
         WHERE w.user_id=$1 AND e.created_at > $2 - interval '1 minute'",
    )
    .bind(user.user_id)
    .bind(now())
    .fetch_one(&mut *tx)
    .await?;
    let rate = state.config.fullrepo.runners.max_executions_per_minute;
    // A repeated request is answered below with the execution it started; it starts nothing.
    let repeat: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_executions WHERE workspace_id=$1 AND idempotency_key=$2)",
    )
    .bind(&id)
    .bind(&input.idempotency_key)
    .fetch_one(&mut *tx)
    .await?;
    if started >= rate && !repeat {
        return Err(ApiError::new(
            429,
            "execution_rate_limited",
            format!("At most {rate} executions per minute; try again shortly"),
        ));
    }
    let execution = new_id("job");
    let inserted = sqlx::query(
        "INSERT INTO fullrepo_executions
           (id,workspace_id,runner_id,command,timeout_seconds,status,idempotency_key,lease_expires_at,created_at)
         VALUES ($1,$2,$3,$4,$5,'running',$6,$7,$8) ON CONFLICT DO NOTHING",
    )
    .bind(&execution)
    .bind(&id)
    .bind(&workspace.runner_id)
    // Shown later to people and models: known credential shapes are not kept. The runner gets the
    // command as given.
    .bind(crate::rules::redact_secrets(&input.command).as_ref())
    .bind(timeout)
    .bind(&input.idempotency_key)
    .bind(now() + Duration::seconds(LEASE_SECONDS))
    .bind(now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if inserted.rows_affected() == 0 {
        // The same request again, or another execution still running.
        let known: Option<Execution> = sqlx::query_as(
            "SELECT * FROM fullrepo_executions WHERE workspace_id=$1 AND idempotency_key=$2",
        )
        .bind(&id)
        .bind(&input.idempotency_key)
        .fetch_optional(&state.pool)
        .await?;
        return match known {
            Some(known) => Ok((StatusCode::OK, Json(known.view()))),
            None => Err(ApiError::new(
                409,
                "execution_running",
                "An execution is running in this workspace; wait for it or cancel it",
            )),
        };
    }
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "execution.start",
        &execution,
        json!({"workspaceId":id,"executionId":execution,"runnerId":workspace.runner_id}),
    )
    .await;
    let job = json!({"worktree_id":id,"command":input.command,"timeout_s":timeout});
    if let Err(error) = state.runners.assign(
        &workspace.runner_id,
        &id,
        &execution,
        tool::EXEC,
        job,
        JOB_SECONDS,
    ) {
        let failed = super::finish(
            &state,
            &workspace.runner_id,
            &execution,
            None,
            fullrepo_runner::protocol::Status::Failed,
            None,
            Some(error.clone()),
        );
        failed.await?;
        return Err(refusal(error));
    }
    let row = find_execution(&state, &repo, &user, &execution).await?;
    Ok((StatusCode::CREATED, Json(row.view())))
}

/// An execution in a workspace the caller may see.
async fn find_execution(
    state: &AppState,
    repo: &Repository,
    user: &User,
    id: &str,
) -> Result<Execution> {
    sqlx::query_as(
        "SELECT e.* FROM fullrepo_executions e JOIN fullrepo_workspaces w ON w.id=e.workspace_id
         WHERE w.repository_id=$1 AND w.user_id=$2 AND ($3::bigint IS NULL OR w.task_token_id=$3) AND e.id=$4",
    )
    .bind(repo.id)
    .bind(user.user_id)
    .bind(task_token(user))
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| ApiError::new(404, "execution_not_found", "Execution not found"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WaitFor {
    wait_seconds: Option<i64>,
}

async fn execution(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<WaitFor>,
) -> Result<Json<Value>> {
    let wait = query.wait_seconds.unwrap_or(0);
    if !(0..=MAX_WAIT_SECONDS).contains(&wait) {
        return Err(ApiError::validation("waitSeconds", "Use 0 to 20 seconds"));
    }
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let until = tokio::time::Instant::now() + Wait::from_secs(wait as u64);
    let row = loop {
        let row = find_execution(&state, &repo, &user, &id).await?;
        if row.status != "running" || tokio::time::Instant::now() >= until {
            break row;
        }
        tokio::time::sleep(Wait::from_millis(300)).await;
    };
    let mut chunks: Vec<String> = sqlx::query_scalar(
        "SELECT text FROM fullrepo_execution_logs WHERE execution_id=$1 ORDER BY seq DESC LIMIT 50",
    )
    .bind(&id)
    .fetch_all(&state.pool)
    .await?;
    chunks.reverse();
    let text = chunks.concat();
    let skip = text.chars().count().saturating_sub(TAIL_CHARS);
    let mut value = row.view();
    value["logTail"] = json!(text.chars().skip(skip).collect::<String>());
    Ok(Json(value))
}

#[derive(Deserialize)]
struct Logs {
    after: Option<i64>,
    limit: Option<i64>,
    stream: Option<String>,
}

async fn logs(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<Logs>,
) -> Result<Json<Value>> {
    let limit = query.limit.unwrap_or(10);
    if !(1..=20).contains(&limit) {
        return Err(ApiError::validation("limit", "Use 1 to 20 entries"));
    }
    if query
        .stream
        .as_deref()
        .is_some_and(|name| !matches!(name, "stdout" | "stderr"))
    {
        return Err(ApiError::validation("stream", "Use stdout or stderr"));
    }
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let execution = find_execution(&state, &repo, &user, &id).await?;
    let mut rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT seq,stream,text FROM fullrepo_execution_logs
         WHERE execution_id=$1 AND seq>$2 AND ($3::text IS NULL OR stream=$3) ORDER BY seq LIMIT $4",
    )
    .bind(&id)
    .bind(query.after.unwrap_or(0))
    .bind(&query.stream)
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    // While it runs, the last position is worth asking from again.
    let next = rows
        .last()
        .map(|(seq, ..)| *seq)
        .or(query.after)
        .filter(|_| more || execution.status == "running");
    let entries: Vec<Value> = rows
        .into_iter()
        .map(|(seq, stream, text)| json!({"seq":seq,"stream":stream,"text":text}))
        .collect();
    Ok(Json(
        json!({"executionId":id,"status":execution.status,"exitCode":execution.exit_code,
        "entries":entries,"nextAfter":next,"truncated":execution.log_truncated}),
    ))
}

async fn cancel(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let execution = find_execution(&state, &repo, &user, &id).await?;
    if execution.status == "running" {
        sqlx::query(
            "UPDATE fullrepo_executions SET cancel_requested_at=coalesce(cancel_requested_at,$2) WHERE id=$1",
        )
        .bind(&id)
        .bind(now())
        .execute(&state.pool)
        .await?;
        let job = JobRef {
            job_id: id.clone(),
            attempt: 1,
        };
        let message = Message::JobCancel { job, reason: None };
        state
            .runners
            .send(&execution.runner_id, message)
            .map_err(refusal)?;
        audit::allowed(
            &state.pool,
            &user,
            Some(repo.id),
            "execution.cancel",
            &id,
            json!({"workspaceId":execution.workspace_id,"executionId":id}),
        )
        .await;
    }
    // Stopping normally takes well under a second.
    for _ in 0..30 {
        let row = find_execution(&state, &repo, &user, &id).await?;
        if row.status != "running" {
            return Ok(Json(row.view()));
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    let row = find_execution(&state, &repo, &user, &id).await?;
    Ok(Json(row.view()))
}

/// What the image of a seed shows, for the person checking an AI's answer. An AI asking for it
/// would spoil the test.
async fn image_probe_answer(
    Extension(user): Extension<User>,
    Path(seed): Path<String>,
) -> Result<Json<Value>> {
    if user.actor_kind == ActorKind::Ai {
        return Err(ApiError::forbidden(
            "The expected answer is only for people",
        ));
    }
    let probe = crate::image_probe::probe(&seed);
    let [a, b, c, d] = probe
        .shapes
        .map(|(color, shape)| format!("{color} {shape}"));
    Ok(Json(json!({"seed":seed,"number":probe.number,
        "topLeft":a,"topRight":b,"bottomLeft":c,"bottomRight":d})))
}
