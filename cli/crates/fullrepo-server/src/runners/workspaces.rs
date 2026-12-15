//! Workspaces and executions as callers see them. A workspace belongs to one user, one repository
//! and one runner; every request checks all three again. MCP tools go through these handlers.
//!
//! S3: a workspace starts from a repository ref (its files written in by the runner), its files can
//! be listed, searched, edited and deleted, and its changes against that commit are committed back
//! through the same checks as any commit (`source`).

mod batch;
mod browser;
mod bulk;
mod listing;
mod native;
mod patch;
mod source;

pub(super) use batch::{resume_batches, BatchMemory};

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
        .route(
            "/api/repositories/{key}/workspaces",
            get(listing::repository_workspaces).post(create),
        )
        .route(
            "/api/repositories/{key}/executions",
            get(listing::repository_executions),
        )
        .route("/api/workspaces", get(listing::own_workspaces))
        .route("/api/executions", get(listing::own_executions))
        .route(WORKSPACE, get(read))
        .route(
            &format!("{WORKSPACE}/files"),
            get(read_file).post(write_file),
        )
        .route(&format!("{WORKSPACE}/files/edit"), post(edit_file))
        .route(&format!("{WORKSPACE}/files/delete"), post(delete_file))
        .route(&format!("{WORKSPACE}/files/read"), post(bulk::read))
        .route(&format!("{WORKSPACE}/files/apply"), post(bulk::apply))
        .route(&format!("{WORKSPACE}/tree"), get(tree))
        .route(&format!("{WORKSPACE}/search"), get(search))
        .route(&format!("{WORKSPACE}/artifact"), get(artifact))
        .route(&format!("{WORKSPACE}/changes"), get(source::changes))
        .route(&format!("{WORKSPACE}/commit"), post(source::commit))
        .route(&format!("{WORKSPACE}/executions"), post(start))
        .route(&format!("{WORKSPACE}/batches"), post(batch::start))
        .route("/api/repositories/{key}/batches/{id}", get(batch::read))
        .route(
            "/api/repositories/{key}/batches/{id}/cancel",
            post(batch::cancel),
        )
        .route(&format!("{WORKSPACE}/destroy"), post(destroy))
        .route(EXECUTION, get(execution))
        .route(&format!("{EXECUTION}/logs"), get(logs))
        .route(&format!("{EXECUTION}/cancel"), post(cancel))
        .route(&format!("{EXECUTION}/input"), post(native::input))
        .route(&format!("{EXECUTION}/output"), get(native::output))
        .route(&format!("{WORKSPACE}/files/range"), get(native::file_range))
        .route(
            &format!("{WORKSPACE}/browser/{{op}}"),
            post(browser::operate),
        )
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
    source_ref: Option<String>,
    branch: Option<String>,
    base_commit: Option<String>,
    source: Option<Value>,
    project: Option<String>,
}

/// The caller's own workspaces. A task token reaches only those it created itself.
const WORKSPACE: &str = "SELECT w.id,w.runner_id,r.name AS runner_name,w.profile,w.network,w.status,w.limits,w.error,
        w.created_at,w.expires_at,w.source_ref,w.branch,w.base_commit,w.source,w.project,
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
        "invalid_working_directory" => (400, "invalid_working_directory"),
        "invalid_query" => (400, "invalid_query"),
        "invalid_glob" => (400, "invalid_glob"),
        "invalid_input" => (400, "invalid_input"),
        "network_not_allowed" => (403, "network_not_allowed"),
        "network_policy_unsupported" => (409, "network_policy_unsupported"),
        "image_unsupported" => (409, "image_unsupported"),
        "runner_full" => (409, "runner_full"),
        "runner_offline" => (409, "runner_offline"),
        "no_space" => (409, "no_space"),
        "symlink_refused" => (400, "symlink_refused"),
        // O2/O3: a move whose destination appeared meanwhile; a file system without no-replace renames.
        "already_exists" => (409, "already_exists"),
        "move_unsupported" => (409, "move_unsupported"),
        "invalid_path" => (400, "invalid_path"),
        "file_too_large" => (400, "file_too_large"),
        "unknown_profile" => (400, "unknown_profile"),
        "runner_timeout" => (504, "runner_timeout"),
        "isolation_failed" => (502, "isolation_failed"),
        "image_missing" => (409, "image_missing"),
        // Native sessions (S3.1).
        "not_authorized" => (403, "not_authorized"),
        "unknown_project" => (404, "project_not_found"),
        "workspace_missing" => (409, "project_missing"),
        "not_running" => (409, "not_running"),
        "no_terminal" => (409, "no_terminal"),
        "output_not_found" => (404, "output_not_found"),
        "workspace_busy" => (409, "execution_running"),
        // Browser (S4).
        "browser_not_installed" => (409, "browser_not_installed"),
        "browser_busy" => (409, "browser_busy"),
        "browser_unavailable" => (409, "browser_unavailable"),
        "browser_closed" => (409, "browser_closed"),
        "browser_timeout" => (504, "browser_timeout"),
        "action_timeout" => (422, "action_timeout"),
        "browser_error" => (422, "browser_error"),
        "origin_not_allowed" => (403, "origin_not_allowed"),
        // Browser handoff.
        "handoff_active" => (409, "handoff_active"),
        "handoff_unavailable" => (409, "handoff_unavailable"),
        "not_found" => (404, "not_found"),
        _ => (502, "runner_error"),
    };
    ApiError::new(status, code, super::clipped(&error.message, 500))
}

fn view(state: &AppState, workspace: &Workspace) -> Value {
    let native = workspace.profile == native::PROFILE;
    json!({"id":workspace.id,"status":current_status(workspace),"profile":workspace.profile,
        "backend":if native {"native"} else {"sandbox"},"project":workspace.project,
        "runner":{"id":workspace.runner_id,"name":workspace.runner_name,
            "status":if state.runners.online(&workspace.runner_id) {"online"} else {"offline"}},
        "limits":workspace.limits,"error":workspace.error,"network":workspace.network,
        "source":{"ref":workspace.source_ref,"branch":workspace.branch,"commit":workspace.base_commit,
            "files":workspace.source.as_ref().map(|source| &source["files"]),
            "bytes":workspace.source.as_ref().map(|source| &source["bytes"])},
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
    /// `none` (default) or `registries`: executions may then ask for HTTPS to the package
    /// registries the runner's owner allows.
    network: Option<String>,
    /// Branch, tag or commit whose files the workspace starts with; default: the default branch.
    #[serde(rename = "ref")]
    reference: Option<String>,
    limits: Option<Wish>,
    /// Native runners (S3.1): the shared directory the session works in.
    project: Option<String>,
}

/// Limits the caller asks for; the runner never gives more than its owner allows.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Wish {
    cpus: Option<f64>,
    memory_mb: Option<u64>,
    pids: Option<u64>,
    disk_mb: Option<u64>,
    tmp_mb: Option<u64>,
}

impl Wish {
    fn job(&self) -> Result<Value> {
        let range = |name: &str, value: Option<u64>, low: u64, high: u64| match value {
            Some(value) if !(low..=high).contains(&value) => Err(ApiError::validation(
                &format!("limits.{name}"),
                &format!("Use {low} to {high}"),
            )),
            value => Ok(value.unwrap_or(0)),
        };
        if self.cpus.is_some_and(|cpus| !(0.1..=64.0).contains(&cpus)) {
            return Err(ApiError::validation("limits.cpus", "Use 0.1 to 64"));
        }
        Ok(json!({"cpus":self.cpus.unwrap_or(0.0),
            "memory_mb":range("memoryMb", self.memory_mb, 64, 1 << 20)?,
            "pids":range("pids", self.pids, 16, 1 << 20)?,
            "disk_mb":range("diskMb", self.disk_mb, 1, 1 << 20)?,
            "tmp_mb":range("tmpMb", self.tmp_mb, 1, 1 << 20)?}))
    }
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Create>,
) -> Result<(StatusCode, Json<Value>)> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    check_key(input.idempotency_key.as_deref())?;
    let runner_capabilities: Option<Value> = sqlx::query_scalar(
        "SELECT capabilities FROM fullrepo_runners WHERE id=$1 AND user_id=$2 AND revoked_at IS NULL",
    )
    .bind(&input.runner_id)
    .bind(user.user_id)
    .fetch_optional(&state.pool)
    .await?;
    if input.project.is_some()
        || input.profile.as_deref() == Some(native::PROFILE)
        || runner_capabilities.as_ref().is_some_and(super::native)
    {
        return native::create(state, user, repo, input).await;
    }
    let profile = input.profile.unwrap_or_else(|| "python".into());
    if profile.is_empty() || profile.len() > 50 || profile.contains('\0') {
        return Err(ApiError::validation("profile", "Unknown profile"));
    }
    let network = input.network.unwrap_or_else(|| "none".into());
    if !matches!(network.as_str(), "none" | "registries") {
        return Err(ApiError::new(
            400,
            "network_policy_unsupported",
            "Use the network policy \"none\" (default) or \"registries\"",
        ));
    }
    let ttl = input.ttl_minutes.unwrap_or(60);
    if !(1..=MAX_TTL_MINUTES).contains(&ttl) {
        return Err(ApiError::validation("ttlMinutes", "Use 1 to 240 minutes"));
    }
    let wish = match &input.limits {
        Some(wish) => wish.job()?,
        None => json!({}),
    };
    let origin = source::resolve(&state, &repo, input.reference.as_deref()).await?;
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
    let profiles = super::profiles(&capabilities);
    if !profiles.is_empty() && !profiles.contains(&profile.as_str()) {
        return Err(ApiError::new(
            400,
            "unknown_profile",
            format!("This runner has the profiles {}", profiles.join(", ")),
        ));
    }
    if network == "registries"
        && !capabilities
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item == "network:registries"))
    {
        return Err(ApiError::new(
            409,
            "network_policy_unsupported",
            "The runner's owner does not allow network access for package registries on this runner",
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
        "SELECT count(*) FROM fullrepo_workspaces WHERE user_id=$1 AND status IN ('creating','ready')
           AND profile<>'native'",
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
           (id,repository_id,user_id,task_token_id,runner_id,profile,status,idempotency_key,created_at,expires_at,network,
            source_ref,branch,base_commit)
         VALUES ($1,$2,$3,$4,$5,$6,'creating',$7,$8,$9,$10,$11,$12,$13)",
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
    .bind(&origin.reference)
    .bind(&origin.branch)
    .bind(&origin.commit)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "workspace.create",
        &id,
        json!({"workspaceId":id,"runnerId":input.runner_id,"profile":profile,"network":network,
            "baseCommit":origin.commit}),
    )
    .await;
    // Survives a caller that gives up waiting.
    let creation = tokio::spawn({
        let (state, id, runner, repository) = (state.clone(), id.clone(), input.runner_id, repo.id);
        async move {
            let job = json!({"workspace_id":id,"profile":profile,"ttl_s":ttl*60,"limits":wish,
                "network":network});
            let result = match state
                .runners
                .call(&runner, &id, tool::CREATE, job, 60)
                .await
            {
                Ok(created) => {
                    let limits = created["limits"].clone();
                    let disk = limits["disk_mb"].as_u64().unwrap_or(0);
                    source::materialize(&state, &runner, &id, repository, origin.files, disk)
                        .await
                        .map(|source| (limits, source))
                }
                Err(error) => Err(error),
            };
            let (status, limits, source, error) = match result {
                Ok((limits, source)) => ("ready", Some(limits), Some(source), None),
                Err(error) => (
                    "failed",
                    None,
                    None,
                    Some(super::clipped(&error.to_string(), 600)),
                ),
            };
            let updated = sqlx::query(
                "UPDATE fullrepo_workspaces SET status=$2,limits=$3,error=$4,source=$6,
                        finished_at=CASE WHEN $2='failed' THEN $5 END
                 WHERE id=$1 AND status='creating'",
            )
            .bind(&id)
            .bind(status)
            .bind(limits)
            .bind(error)
            .bind(now())
            .bind(source)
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
    /// `base64`: binary content too, up to [`BASE64_BYTES`].
    encoding: Option<String>,
}

/// Binary files returned in Base64 stay within the MCP response limit.
const BASE64_BYTES: usize = 128 * 1024;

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
    let base64 = query.encoding.as_deref() == Some("base64");
    if query
        .encoding
        .as_deref()
        .is_some_and(|encoding| !matches!(encoding, "base64" | "text"))
    {
        return Err(ApiError::validation("encoding", "Use text or base64"));
    }
    let Some(text) = std::str::from_utf8(&bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
    else {
        let mut value =
            json!({"path":query.path,"size":size,"hash":hash,"binary":true,"content":null});
        if base64 && size <= BASE64_BYTES {
            value["contentBase64"] =
                json!(base64::engine::general_purpose::STANDARD.encode(&bytes));
        } else if base64 {
            value["message"] = json!(format!(
                "Larger than {BASE64_BYTES} bytes: download it from GET /api/repositories/{key}/workspaces/{id}/artifact?path=..."
            ));
        }
        return Ok(Json(value));
    };
    let text = text.to_owned();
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditFile {
    path: String,
    edits: Vec<Edit>,
    expected_hash: Option<String>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Edit {
    old_text: String,
    new_text: String,
}

/// Replaces `oldText`, which must occur exactly once, by `newText`, edit after edit.
fn apply_edits(text: &mut String, edits: &[Edit]) -> Result<()> {
    for (number, edit) in edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(ApiError::validation("edits.oldText", "Must not be empty"));
        }
        match crate::authoring::unique(text, &edit.old_text) {
            Ok(at) => text.replace_range(at..at + edit.old_text.len(), &edit.new_text),
            Err(0) => {
                return Err(ApiError::new(
                    400,
                    "edit_not_found",
                    format!(
                    "Edit {}: oldText is not in the file; read it again and copy the text exactly",
                    number + 1
                ),
                ))
            }
            Err(_) => {
                return Err(ApiError::new(
                    400,
                    "edit_ambiguous",
                    format!(
                        "Edit {}: oldText occurs more than once; add surrounding lines",
                        number + 1
                    ),
                ))
            }
        }
    }
    Ok(())
}

/// Replaces text that occurs exactly once, edit after edit, then writes the file only if nobody
/// changed it since it was read: no whole file needs to travel for a small change.
async fn edit_file(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(input): Input<EditFile>,
) -> Result<Json<Value>> {
    use base64::Engine;
    workspace_path(&input.path)?;
    if input.edits.is_empty() || input.edits.len() > 100 {
        return Err(ApiError::validation("edits", "Use 1 to 100 edits"));
    }
    let (_, workspace) = usable(&state, &user, &key, &id, Access::Push).await?;
    let file = state
        .runners
        .call(
            &workspace.runner_id,
            &id,
            tool::READ,
            json!({"worktree_id":id,"path":input.path}),
            JOB_SECONDS,
        )
        .await
        .map_err(refusal)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(file["content"].as_str().unwrap_or_default())
        .map_err(|_| {
            refusal(JobError::new(
                "runner_error",
                "The runner sent an invalid file",
            ))
        })?;
    let hash = fullrepo_runner::protocol::sha256_hex(&bytes);
    if input
        .expected_hash
        .as_deref()
        .is_some_and(|expected| expected != hash)
    {
        return Err(ApiError::new(
            409,
            "conflict",
            format!("The file changed: its hash is {hash}"),
        ));
    }
    let mut text = String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
        .ok_or_else(|| ApiError::new(400, "binary_file", "Not a text file"))?;
    apply_edits(&mut text, &input.edits)?;
    if text.len() > MAX_FILE_BYTES {
        return Err(ApiError::new(
            400,
            "file_too_large",
            format!("A file may have at most {MAX_FILE_BYTES} bytes"),
        ));
    }
    let job = json!({"worktree_id":id,"path":input.path,"content":text,"expected_sha256":hash});
    let written = state
        .runners
        .call(&workspace.runner_id, &id, tool::WRITE, job, JOB_SECONDS)
        .await
        .map_err(refusal)?;
    Ok(Json(
        json!({"path":input.path,"hash":written["sha256"],"previousHash":hash,"size":text.len(),
            "edits":input.edits.len()}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteFile {
    path: String,
    expected_hash: Option<String>,
}

async fn delete_file(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(input): Input<DeleteFile>,
) -> Result<Json<Value>> {
    workspace_path(&input.path)?;
    let (_, workspace) = usable(&state, &user, &key, &id, Access::Push).await?;
    let job = json!({"worktree_id":id,"path":input.path,"expected_sha256":input.expected_hash});
    let result = state
        .runners
        .call(&workspace.runner_id, &id, tool::DELETE, job, JOB_SECONDS)
        .await
        .map_err(refusal)?;
    Ok(Json(result))
}

#[derive(Deserialize)]
struct Tree {
    path: Option<String>,
    depth: Option<u64>,
    limit: Option<u64>,
}

async fn tree(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<Tree>,
) -> Result<Json<Value>> {
    let path = query.path.unwrap_or_default();
    if !path.is_empty() {
        workspace_path(&path)?;
    }
    if query.depth.is_some_and(|depth| !(1..=20).contains(&depth)) {
        return Err(ApiError::validation("depth", "Use 1 to 20"));
    }
    if query
        .limit
        .is_some_and(|limit| !(1..=2000).contains(&limit))
    {
        return Err(ApiError::validation("limit", "Use 1 to 2000"));
    }
    let (_, workspace) = usable(&state, &user, &key, &id, Access::Read).await?;
    let job = json!({"worktree_id":id,"path":path,"depth":query.depth.unwrap_or(2),
        "max_entries":query.limit.unwrap_or(500)});
    let result = state
        .runners
        .call(&workspace.runner_id, &id, tool::LIST, job, JOB_SECONDS)
        .await
        .map_err(refusal)?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Search {
    query: String,
    regex: Option<bool>,
    ignore_case: Option<bool>,
    path: Option<String>,
    glob: Option<String>,
    limit: Option<u64>,
}

async fn search(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<Search>,
) -> Result<Json<Value>> {
    if query.query.is_empty() || query.query.len() > 1000 {
        return Err(ApiError::validation("query", "Use 1 to 1000 characters"));
    }
    let path = query.path.unwrap_or_default();
    if !path.is_empty() {
        workspace_path(&path)?;
    }
    if query.limit.is_some_and(|limit| !(1..=500).contains(&limit)) {
        return Err(ApiError::validation("limit", "Use 1 to 500"));
    }
    if query.glob.as_ref().is_some_and(|glob| glob.len() > 200) {
        return Err(ApiError::validation("glob", "Use at most 200 characters"));
    }
    let (_, workspace) = usable(&state, &user, &key, &id, Access::Read).await?;
    let job = json!({"worktree_id":id,"query":query.query,"regex":query.regex.unwrap_or(false),
        "ignore_case":query.ignore_case.unwrap_or(false),"path":path,"glob":query.glob,
        "max_results":query.limit.unwrap_or(100)});
    let result = state
        .runners
        .call(&workspace.runner_id, &id, tool::SEARCH, job, JOB_SECONDS)
        .await
        .map_err(refusal)?;
    Ok(Json(result))
}

#[derive(Deserialize)]
struct Artifact {
    path: String,
}

/// One workspace file as it is, up to [`BATCH_BYTES`]: build output, reports, images.
async fn artifact(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<Artifact>,
) -> Result<axum::response::Response> {
    use axum::response::IntoResponse;
    workspace_path(&query.path)?;
    let (_, workspace) = usable(&state, &user, &key, &id, Access::Read).await?;
    let (bytes, hash) = source::read_file(&state, &workspace, &id, &query.path).await?;
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/octet-stream".to_owned(),
            ),
            (
                axum::http::header::HeaderName::from_static("x-content-sha256"),
                hash,
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment".to_owned(),
            ),
        ],
        bytes,
    )
        .into_response())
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
    working_directory: Option<String>,
    network: String,
    env_names: Option<Vec<String>>,
    network_usage: Option<Value>,
    pty: bool,
    recovered_at: Option<NaiveDateTime>,
    output: Option<Value>,
    /// O1: the batch this execution is a step of, and which step.
    batch_id: Option<String>,
    batch_step: Option<i32>,
}

impl Execution {
    fn view(&self) -> Value {
        json!({"id":self.id,"workspaceId":self.workspace_id,"status":self.status,"exitCode":self.exit_code,
            "command":self.command.chars().take(500).collect::<String>(),"error":self.error,
            "durationMs":self.duration_ms,"logBytes":self.log_bytes,"logTruncated":self.log_truncated,
            "cancelRequested":self.cancel_requested_at.is_some(),
            "workingDirectory":self.working_directory,"network":self.network,
            "envNames":self.env_names,"networkUsage":self.network_usage,
            "pty":self.pty,"recovered":self.recovered_at.is_some(),"outputOnDevice":self.output,
            "createdAt":api_date::format(self.created_at),"finishedAt":self.finished_at.map(api_date::format),
            "batchId":self.batch_id,"batchStep":self.batch_step})
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Start {
    command: String,
    timeout_seconds: Option<i32>,
    idempotency_key: Option<String>,
    /// Relative to the workspace root.
    working_directory: Option<String>,
    /// Extra environment variables; their values are passed to the runner and never stored.
    env: Option<serde_json::Map<String, Value>>,
    /// `registries`: HTTPS to the package registries the runner's owner allows, for this command.
    network: Option<String>,
    max_output_bytes: Option<i64>,
    /// Native sessions: run in a terminal that takes input (`send_execution_input`).
    pty: Option<bool>,
    /// O1: wait up to this many seconds (0-20) for the end and answer with its result.
    wait_seconds: Option<i64>,
}

const MAX_ENV: usize = 64;
const MAX_ENV_VALUE: usize = 8 * 1024;
const MAX_ENV_BYTES: usize = 64 * 1024;

/// Names a command may set: not FullRepo's own and not the proxy settings of the network policy.
fn check_env(env: &serde_json::Map<String, Value>) -> Result<()> {
    if env.len() > MAX_ENV {
        return Err(ApiError::validation("env", "Use at most 64 variables"));
    }
    let mut total = 0;
    for (name, value) in env {
        let valid = (1..=128).contains(&name.len())
            && name.bytes().enumerate().all(|(index, byte)| {
                byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
            });
        if !valid {
            return Err(ApiError::validation(
                "env",
                "Names are letters, digits and underscores, not starting with a digit",
            ));
        }
        if name.to_ascii_uppercase().starts_with("FULLREPO_")
            || fullrepo_runner::protocol::PROXY_VARIABLES.contains(&name.as_str())
            || name.eq_ignore_ascii_case("ALL_PROXY")
        {
            return Err(ApiError::validation(
                "env",
                &format!("{name} is set by FullRepo"),
            ));
        }
        let Some(value) = value.as_str() else {
            return Err(ApiError::validation("env", "Values are strings"));
        };
        if value.len() > MAX_ENV_VALUE || value.contains('\0') {
            return Err(ApiError::validation(
                "env",
                "A value has at most 8192 bytes and no NUL",
            ));
        }
        total += name.len() + value.len();
    }
    if total > MAX_ENV_BYTES {
        return Err(ApiError::validation("env", "At most 64 KiB in total"));
    }
    Ok(())
}

/// A command to start, checked against everything that does not depend on the workspace.
struct StartSpec {
    pub command: String,
    pub timeout: i32,
    pub directory: String,
    /// Values go to the runner only; never stored.
    pub env: serde_json::Map<String, Value>,
    pub network: String,
    pub output_bytes: i64,
    pub pty: bool,
    pub idempotency_key: Option<String>,
}

impl StartSpec {
    /// The same checks, in the same order, as `start_execution` always made before it looked at
    /// the workspace.
    fn check(input: Start) -> Result<Self> {
        let Start {
            command,
            timeout_seconds: timeout,
            idempotency_key,
            working_directory,
            env,
            network,
            max_output_bytes,
            pty,
            wait_seconds: _,
        } = input;
        check_key(idempotency_key.as_deref())?;
        if command.trim().is_empty() || command.len() > MAX_COMMAND_BYTES || command.contains('\0')
        {
            return Err(ApiError::validation("command", "Use 1 to 16384 bytes"));
        }
        let timeout = timeout.unwrap_or(120);
        if !(1..=native::MAX_TIMEOUT_SECONDS).contains(&timeout) {
            return Err(ApiError::validation(
                "timeoutSeconds",
                "Use 1 to 600 seconds (86400 in a native session)",
            ));
        }
        let directory = working_directory.unwrap_or_default();
        if !directory.is_empty() {
            check_path(&directory).map_err(|error| {
                ApiError::new(400, "invalid_working_directory", error.to_string())
            })?;
        }
        let env = env.unwrap_or_default();
        check_env(&env)?;
        let network = network.unwrap_or_else(|| "none".into());
        if !matches!(network.as_str(), "none" | "registries") {
            return Err(ApiError::validation("network", "Use none or registries"));
        }
        let output_bytes = max_output_bytes.unwrap_or(1 << 20);
        if !(1024..=1 << 20).contains(&output_bytes) {
            return Err(ApiError::validation(
                "maxOutputBytes",
                "Use 1024 to 1048576",
            ));
        }
        Ok(Self {
            command,
            timeout,
            directory,
            env,
            network,
            output_bytes,
            pty: pty == Some(true),
            idempotency_key,
        })
    }

    /// What the workspace allows: its backend, the device's project capabilities, its network.
    async fn check_workspace(&self, state: &AppState, workspace: &Workspace) -> Result<()> {
        if workspace.profile == native::PROFILE {
            native::check_exec(state, workspace, self.pty).await?;
            if self.network != "none" {
                return Err(ApiError::validation(
                    "network",
                    "A native session uses the device's own network; leave network out",
                ));
            }
        } else {
            if self.timeout > MAX_TIMEOUT_SECONDS {
                return Err(ApiError::validation(
                    "timeoutSeconds",
                    "Use 1 to 600 seconds",
                ));
            }
            if self.pty {
                return Err(ApiError::validation(
                    "pty",
                    "Terminals exist only in native sessions",
                ));
            }
        }
        if self.network == "registries" && workspace.network != "registries" {
            return Err(ApiError::new(
                403,
                "network_not_allowed",
                "This workspace was created without network access; create one with network \"registries\"",
            ));
        }
        Ok(())
    }
}

/// A step of a batch (O1): which batch and which position.
#[derive(Clone, Copy)]
struct BatchStep<'a> {
    pub id: &'a str,
    pub index: i32,
}

/// Records a new execution inside the caller's transaction: one start of this user at a time, the
/// workspace still ready, the execution rate, the idempotency key, one running execution (or
/// batch) per workspace. `Ok(None)`: not inserted (a repeat of the same request, or another
/// execution running); the caller tells them apart after committing.
async fn admit(
    tx: &mut sqlx::PgConnection,
    state: &AppState,
    user: &User,
    workspace: &Workspace,
    spec: &StartSpec,
    batch: Option<BatchStep<'_>>,
) -> Result<Option<String>> {
    let id = &workspace.id;
    // One start of this user at a time, so that the rate below is exact under concurrent calls.
    crate::auth::lock_token_owner(&mut *tx, user.user_id).await?;
    // Destroying, withdrawing or expiring the workspace waits for this row lock, and this waits
    // for them: an execution is only ever added to a workspace that is still ready.
    let open: Option<bool> = sqlx::query_scalar(
        "SELECT status='ready' AND expires_at>$2 FROM fullrepo_workspaces WHERE id=$1 FOR SHARE",
    )
    .bind(id)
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
    .bind(id)
    .bind(&spec.idempotency_key)
    .fetch_one(&mut *tx)
    .await?;
    if started >= rate && !repeat {
        return Err(ApiError::new(
            429,
            "execution_rate_limited",
            format!("At most {rate} executions per minute; try again shortly"),
        ));
    }
    // O1: between two steps of a batch nothing else starts in its workspace.
    let batch_running: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_execution_batches
                        WHERE workspace_id=$1 AND status='running' AND id IS DISTINCT FROM $2)",
    )
    .bind(id)
    .bind(batch.map(|step| step.id))
    .fetch_one(&mut *tx)
    .await?;
    if batch_running && !repeat {
        return Err(ApiError::new(
            409,
            "execution_running",
            "A batch is running in this workspace; wait for it or cancel it",
        ));
    }
    let execution = new_id("job");
    let inserted = sqlx::query(
        "INSERT INTO fullrepo_executions
           (id,workspace_id,runner_id,command,timeout_seconds,status,idempotency_key,lease_expires_at,created_at,
            working_directory,network,env_names,pty,batch_id,batch_step)
         VALUES ($1,$2,$3,$4,$5,'running',$6,$7,$8,$9,$10,$11,$12,$13,$14) ON CONFLICT DO NOTHING",
    )
    .bind(&execution)
    .bind(id)
    .bind(&workspace.runner_id)
    // Shown later to people and models: known credential shapes are not kept. The runner gets the
    // command as given.
    .bind(crate::rules::redact_secrets(&spec.command).as_ref())
    .bind(spec.timeout)
    .bind(&spec.idempotency_key)
    .bind(now() + Duration::seconds(LEASE_SECONDS))
    .bind(now())
    .bind((!spec.directory.is_empty()).then_some(&spec.directory))
    .bind(&spec.network)
    .bind(spec.env.keys().cloned().collect::<Vec<String>>())
    .bind(spec.pty)
    .bind(batch.map(|step| step.id))
    .bind(batch.map(|step| step.index))
    .execute(&mut *tx)
    .await?;
    Ok((inserted.rows_affected() == 1).then_some(execution))
}

/// After the admission is committed: audit and hand the job to the runner. A runner that cannot
/// take it ends the execution `failed` (it did not run).
async fn dispatch(
    state: &AppState,
    user: &User,
    repo: &Repository,
    workspace: &Workspace,
    execution: &str,
    spec: &StartSpec,
    batch: Option<BatchStep<'_>>,
) -> Result<()> {
    let env_names: Vec<&String> = spec.env.keys().collect();
    let mut details = json!({"workspaceId":workspace.id,"executionId":execution,"runnerId":workspace.runner_id,
        "network":spec.network,"envNames":env_names,"pty":spec.pty});
    if let Some(step) = batch {
        details["batchId"] = json!(step.id);
        details["batchStep"] = json!(step.index);
    }
    audit::allowed(
        &state.pool,
        user,
        Some(repo.id),
        "execution.start",
        execution,
        details,
    )
    .await;
    let job = json!({"worktree_id":workspace.id,"command":spec.command,"timeout_s":spec.timeout,
        "cwd":spec.directory,"env":spec.env,"network":spec.network,"log_bytes":spec.output_bytes,"pty":spec.pty});
    if let Err(error) = state.runners.assign(
        &workspace.runner_id,
        &workspace.id,
        execution,
        tool::EXEC,
        job,
        JOB_SECONDS,
    ) {
        let failed = super::finish(
            state,
            &workspace.runner_id,
            execution,
            None,
            fullrepo_runner::protocol::Status::Failed,
            None,
            Some(error.clone()),
        );
        failed.await?;
        return Err(refusal(error));
    }
    Ok(())
}

async fn start(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(input): Input<Start>,
) -> Result<(StatusCode, Json<Value>)> {
    let wait = input.wait_seconds.unwrap_or(0);
    if !(0..=MAX_WAIT_SECONDS).contains(&wait) {
        return Err(ApiError::validation("waitSeconds", "Use 0 to 20 seconds"));
    }
    let spec = StartSpec::check(input)?;
    let (repo, workspace) = usable(&state, &user, &key, &id, Access::Push).await?;
    spec.check_workspace(&state, &workspace).await?;
    let mut tx = state.pool.begin().await?;
    let admitted = admit(&mut tx, &state, &user, &workspace, &spec, None).await?;
    tx.commit().await?;
    let Some(execution) = admitted else {
        // The same request again, or another execution still running.
        let known: Option<Execution> = sqlx::query_as(
            "SELECT * FROM fullrepo_executions WHERE workspace_id=$1 AND idempotency_key=$2",
        )
        .bind(&id)
        .bind(&spec.idempotency_key)
        .fetch_optional(&state.pool)
        .await?;
        return match known {
            Some(known) => Ok((
                StatusCode::OK,
                Json(waited(&state, &repo, &user, known.id, wait).await?),
            )),
            None => Err(ApiError::new(
                409,
                "execution_running",
                "An execution is running in this workspace; wait for it or cancel it",
            )),
        };
    };
    dispatch(&state, &user, &repo, &workspace, &execution, &spec, None).await?;
    Ok((
        StatusCode::CREATED,
        Json(waited(&state, &repo, &user, execution, wait).await?),
    ))
}

/// The execution's view, after waiting up to `wait` seconds for it to end (O1): a short command
/// answers in the call that started it. With 0 it is the view as it is, as before.
async fn waited(
    state: &AppState,
    repo: &Repository,
    user: &User,
    id: String,
    wait: i64,
) -> Result<Value> {
    if wait == 0 {
        return Ok(find_execution(state, repo, user, &id).await?.view());
    }
    let row = wait_for(state, repo, user, &id, wait).await?;
    Ok(with_tail(state, row).await?)
}

/// Polls until the execution ends or `wait` seconds pass.
async fn wait_for(
    state: &AppState,
    repo: &Repository,
    user: &User,
    id: &str,
    wait: i64,
) -> Result<Execution> {
    let until = tokio::time::Instant::now() + Wait::from_secs(wait as u64);
    loop {
        // Registered before looking, so an end between the look and the wait is not missed.
        let ended = state.runners.finished.notified();
        tokio::pin!(ended);
        ended.as_mut().enable();
        let row = find_execution(state, repo, user, id).await?;
        if row.status != "running" || tokio::time::Instant::now() >= until {
            return Ok(row);
        }
        until_ended(ended, until).await;
    }
}

/// Waits for an execution to end here, at most 300 ms and never past `until`.
async fn until_ended(
    ended: std::pin::Pin<&mut tokio::sync::futures::Notified<'_>>,
    until: tokio::time::Instant,
) {
    let pause = (tokio::time::Instant::now() + Wait::from_millis(300)).min(until);
    tokio::select! {
        () = ended => {}
        () = tokio::time::sleep_until(pause) => {}
    }
}

/// The execution's view with the end of its output (`logTail`).
async fn with_tail(state: &AppState, row: Execution) -> sqlx::Result<Value> {
    let mut chunks: Vec<String> = sqlx::query_scalar(
        "SELECT text FROM fullrepo_execution_logs WHERE execution_id=$1 ORDER BY seq DESC LIMIT 50",
    )
    .bind(&row.id)
    .fetch_all(&state.pool)
    .await?;
    chunks.reverse();
    let text = chunks.concat();
    let skip = text.chars().count().saturating_sub(TAIL_CHARS);
    let mut value = row.view();
    value["logTail"] = json!(text.chars().skip(skip).collect::<String>());
    Ok(value)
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
    let row = wait_for(&state, &repo, &user, &id, wait).await?;
    Ok(Json(with_tail(&state, row).await?))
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

// ------------------------------------------------------------------ S5 handoff

/// Changed files a checkpoint lists; `count` and `hash` always cover all of them.
const HANDOFF_FILES: usize = 500;

/// The order-independent fingerprint of a workspace's changes: what a later read compares.
fn changes_hash(changes: &[(String, &str, Option<String>)]) -> String {
    let mut text = String::new();
    for (path, status, hash) in changes {
        text.push_str(&format!(
            "{status}\t{path}\t{}\n",
            hash.as_deref().unwrap_or("-")
        ));
    }
    fullrepo_runner::protocol::sha256_hex(text.as_bytes())
}

/// S5: one of the caller's workspaces as a checkpoint records it and a later read compares it:
/// where it is (device, project, base commit) and its changed files with their hashes, taken now.
/// The files are taken only when the workspace can be reached; `changes.state` says why not.
/// Errors only for a workspace that is not the caller's (404, as everywhere).
pub(crate) async fn handoff_workspace(
    state: &AppState,
    repo: &Repository,
    user: &User,
    id: &str,
) -> Result<Value> {
    let workspace = find(state, repo, user, id).await?;
    let (kind, host): (String, Value) =
        sqlx::query_as("SELECT kind,host FROM fullrepo_runners WHERE id=$1")
            .bind(&workspace.runner_id)
            .fetch_one(&state.pool)
            .await?;
    let running: Option<String> = sqlx::query_scalar(
        "SELECT id FROM fullrepo_executions WHERE workspace_id=$1 AND status='running'",
    )
    .bind(&workspace.id)
    .fetch_optional(&state.pool)
    .await?;
    let online = state.runners.online(&workspace.runner_id);
    let status = current_status(&workspace);
    let unavailable = |reason: &str| json!({"state":"unavailable","reason":reason});
    let changes = if !workspace.runner_allowed {
        unavailable("the runner may no longer run code of this repository")
    } else if status != "ready" {
        unavailable(&format!("the workspace is {status}"))
    } else if !online {
        unavailable("the device is offline")
    } else {
        match source::change_list(state, repo, &workspace).await {
            Ok(list) => {
                let count = |wanted: &str| {
                    list.iter()
                        .filter(|(_, status, _)| *status == wanted)
                        .count()
                };
                json!({"state":"captured","hash":changes_hash(&list),"count":list.len(),
                    "counts":{"added":count("added"),"modified":count("modified"),"deleted":count("deleted")},
                    "files":list.iter().take(HANDOFF_FILES)
                        .map(|(path, status, hash)| json!({"path":path,"status":status,"hash":hash}))
                        .collect::<Vec<_>>(),
                    "truncated":list.len() > HANDOFF_FILES,
                    // Files may still be changing while a command runs.
                    "whileRunning":running.is_some()})
            }
            Err(error) => unavailable(error.message()),
        }
    };
    let native = workspace.profile == native::PROFILE;
    Ok(
        json!({"id":workspace.id,"status":status,"backend":if native {"native"} else {"sandbox"},
        "profile":workspace.profile,"project":workspace.project,
        "device":{"runnerId":workspace.runner_id,"name":workspace.runner_name,"kind":kind,
            "os":host["os"],"arch":host["arch"],"online":online},
        "source":{"ref":workspace.source_ref,"branch":workspace.branch,"commit":workspace.base_commit},
        "expiresAt":api_date::format(workspace.expires_at),"runningExecution":running,
        "changes":changes}),
    )
}

/// S5: executions as a checkpoint records them, from the rows the runner gateway keeps current
/// (a lost device ends them `lost`, a restarted agent reports `interrupted` or recovers them).
/// `ids` must all be the caller's (404 otherwise); with `after`, also every execution of the
/// workspace started since then.
pub(crate) async fn handoff_executions(
    state: &AppState,
    repo: &Repository,
    user: &User,
    ids: &[String],
    after: Option<(&str, NaiveDateTime)>,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for id in ids {
        rows.push(find_execution(state, repo, user, id).await?);
    }
    if let Some((workspace, since)) = after {
        let later: Vec<Execution> = sqlx::query_as(
            "SELECT e.* FROM fullrepo_executions e JOIN fullrepo_workspaces w ON w.id=e.workspace_id
             WHERE w.repository_id=$1 AND w.user_id=$2 AND ($3::bigint IS NULL OR w.task_token_id=$3)
               AND e.workspace_id=$4 AND e.created_at>$5 ORDER BY e.created_at LIMIT 20",
        )
        .bind(repo.id)
        .bind(user.user_id)
        .bind(task_token(user))
        .bind(workspace)
        .bind(since)
        .fetch_all(&state.pool)
        .await?;
        rows.extend(later.into_iter().filter(|row| !ids.contains(&row.id)));
    }
    Ok(rows
        .iter()
        .map(|row| {
            let command = crate::rules::redact_secrets(&row.command);
            json!({"id":row.id,"workspaceId":row.workspace_id,
                "command":command.chars().take(300).collect::<String>(),
                "status":row.status,"exitCode":row.exit_code,"durationMs":row.duration_ms,
                "recovered":row.recovered_at.is_some(),"runnerOnline":state.runners.online(&row.runner_id),
                "createdAt":api_date::format(row.created_at),"finishedAt":row.finished_at.map(api_date::format)})
        })
        .collect())
}
