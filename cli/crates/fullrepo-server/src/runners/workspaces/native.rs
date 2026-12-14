//! Native sessions (S3.1, docs/NATIVE-AGENT.md): workspaces on a device's own directory through
//! `fr agent`. The same workspace and execution records, tools and checks as sandboxes; what
//! differs is here: a session is opened on a shared project instead of copying a commit in, commands
//! may use a terminal and take input, and large output stays on the device and is read in ranges.

use super::{
    find, find_execution, refusal, source, usable, view, Create, JOB_SECONDS, MAX_WAIT_SECONDS,
};
use crate::{
    audit,
    auth::{now, User},
    error::{ApiError, Input, Params, Result},
    repositories::{authorized, Access, Repository},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::Duration;
use fullrepo_runner::protocol::{check_path, tool, ProjectCapability};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration as Wait;

pub(super) const PROFILE: &str = "native";
/// A native command may run for a day; sandboxes keep their 600 s.
pub(super) const MAX_TIMEOUT_SECONDS: i32 = 86_400;
const MAX_TTL_MINUTES: i64 = 7 * 24 * 60;
const MAX_SESSIONS_PER_USER: i64 = 16;
const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_RANGE_BYTES: u64 = 1024 * 1024;

pub(super) async fn create(
    state: AppState,
    user: User,
    repo: Repository,
    input: Create,
) -> Result<(StatusCode, Json<Value>)> {
    if !state.config.fullrepo.runners.native_enabled {
        return Err(ApiError::new(
            403,
            "native_disabled",
            "Native sessions are off on this server (FULLREPO_RUNNERS_NATIVE_ENABLED)",
        ));
    }
    let project = input
        .project
        .clone()
        .filter(|project| fullrepo_runner::protocol::valid_project_name(project))
        .ok_or_else(|| {
            ApiError::validation("project", "Name a project the device shares (list_runners)")
        })?;
    if input
        .profile
        .as_deref()
        .is_some_and(|profile| profile != PROFILE)
        || input.limits.is_some()
        || input
            .network
            .as_deref()
            .is_some_and(|network| network != "none")
    {
        return Err(ApiError::validation(
            "profile",
            "A native session runs on the device as it is: no profile, limits or network policy",
        ));
    }
    let ttl = input.ttl_minutes.unwrap_or(480);
    if !(1..=MAX_TTL_MINUTES).contains(&ttl) {
        return Err(ApiError::validation(
            "ttlMinutes",
            "Use 1 to 10080 minutes (7 days)",
        ));
    }
    // A ref that does not exist is refused now, not after the session opened.
    let given = match input.reference.as_deref() {
        Some(reference) => Some(source::resolve(&state, &repo, Some(reference)).await?),
        None => None,
    };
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
            "No such device for this repository",
        )
    })?;
    if !super::super::native(&capabilities) {
        return Err(ApiError::new(
            409,
            "runner_unsupported",
            "This runner is a sandbox runner; native sessions need a device set up with fr agent",
        ));
    }
    let shared: Vec<ProjectCapability> = super::super::projects(&capabilities);
    let Some(shared) = shared.iter().find(|shared| shared.name == project) else {
        return Err(ApiError::new(
            404,
            "project_not_found",
            format!("The device shares no project {project:?}"),
        ));
    };
    // A device's directory is reachable only through the repository its owner shared it for.
    if shared.repository != repo.key {
        return Err(ApiError::new(
            403,
            "project_not_allowed",
            "The device shares this project for another repository",
        ));
    }
    if paused {
        return Err(ApiError::new(
            409,
            "runner_paused",
            "The device's owner paused it; it takes no new session",
        ));
    }
    if !state.runners.online(&input.runner_id) {
        return Err(refusal(super::super::offline()));
    }
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_workspaces WHERE user_id=$1 AND status IN ('creating','ready')
           AND profile='native'",
    )
    .bind(user.user_id)
    .fetch_one(&mut *tx)
    .await?;
    if open >= MAX_SESSIONS_PER_USER {
        return Err(ApiError::new(
            409,
            "workspace_limit",
            format!("You have {open} open native sessions; end one first"),
        ));
    }
    let id = super::super::new_id("wsp");
    sqlx::query(
        "INSERT INTO fullrepo_workspaces
           (id,repository_id,user_id,task_token_id,runner_id,profile,status,idempotency_key,created_at,expires_at,
            network,project)
         VALUES ($1,$2,$3,$4,$5,'native','creating',$6,$7,$8,'none',$9)",
    )
    .bind(&id)
    .bind(repo.id)
    .bind(user.user_id)
    .bind(super::task_token(&user))
    .bind(&input.runner_id)
    .bind(&input.idempotency_key)
    .bind(now())
    .bind(now() + Duration::minutes(ttl))
    .bind(&project)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "workspace.create",
        &id,
        json!({"workspaceId":id,"runnerId":input.runner_id,"backend":"native","project":project}),
    )
    .await;
    let creation = tokio::spawn({
        let (state, id, runner, repo) = (state.clone(), id.clone(), input.runner_id, repo.clone());
        async move {
            let job =
                json!({"workspace_id":id,"project":project,"repository":repo.key,"ttl_s":ttl*60});
            let result = match state
                .runners
                .call(&runner, &id, tool::CREATE, job, JOB_SECONDS)
                .await
            {
                // Changes are compared with the commit the checkout is on, if the server has it;
                // otherwise with the ref asked for or the default branch.
                Ok(created) => {
                    let local = created["localHead"].as_str().map(str::to_owned);
                    let origin = match (given, &local) {
                        (Some(given), _) => Some(given),
                        (None, Some(local)) => {
                            source::resolve(&state, &repo, Some(local)).await.ok()
                        }
                        (None, None) => None,
                    };
                    let origin = match origin {
                        Some(origin) => Ok(origin),
                        None => source::resolve(&state, &repo, None).await,
                    };
                    origin
                        .map(|origin| {
                            (
                                origin,
                                json!({"localHead":local,"project":created["project"]}),
                            )
                        })
                        .map_err(|error| error.message().to_owned())
                }
                Err(error) => Err(error.to_string()),
            };
            let (status, origin, source, error) = match result {
                Ok((origin, source)) => ("ready", Some(origin), Some(source), None),
                Err(error) => (
                    "failed",
                    None,
                    None,
                    Some(super::super::clipped(error.as_str(), 600)),
                ),
            };
            let updated = sqlx::query(
                "UPDATE fullrepo_workspaces SET status=$2,limits='{}',error=$3,source=$5,source_ref=$6,branch=$7,
                        base_commit=$8,finished_at=CASE WHEN $2='failed' THEN $4 END
                 WHERE id=$1 AND status='creating'",
            )
            .bind(&id)
            .bind(status)
            .bind(error)
            .bind(now())
            .bind(source)
            .bind(origin.as_ref().map(|origin| &origin.reference))
            .bind(origin.as_ref().and_then(|origin| origin.branch.as_ref()))
            .bind(origin.as_ref().and_then(|origin| origin.commit.as_ref()))
            .execute(&state.pool)
            .await;
            if status == "failed" || !updated.is_ok_and(|rows| rows.rows_affected() == 1) {
                super::remove(&state, &runner, &id);
            }
        }
    });
    let _ = tokio::time::timeout(Wait::from_secs(MAX_WAIT_SECONDS as u64), creation).await;
    let workspace = find(&state, &repo, &user, &id).await?;
    Ok((StatusCode::CREATED, Json(view(&state, &workspace))))
}

/// What the device's owner allowed for the session's project, as the device last reported it.
/// The device checks again before it runs anything.
pub(super) async fn check_exec(
    state: &AppState,
    workspace: &super::Workspace,
    pty: bool,
) -> Result<()> {
    let capabilities: Value =
        sqlx::query_scalar("SELECT capabilities FROM fullrepo_runners WHERE id=$1")
            .bind(&workspace.runner_id)
            .fetch_one(&state.pool)
            .await?;
    let project = super::super::projects(&capabilities)
        .into_iter()
        .find(|project| Some(&project.name) == workspace.project.as_ref());
    match project {
        None => Err(ApiError::new(
            409,
            "project_missing",
            "The device no longer shares this project",
        )),
        Some(project) if !project.exec => Err(ApiError::new(
            403,
            "not_authorized",
            "Native commands are off for this project; the device's owner allows them with fr agent share --allow-exec",
        )),
        Some(project) if pty && !project.pty => Err(ApiError::new(
            403,
            "not_authorized",
            "Terminals are off for this project; the device's owner allows them with fr agent share --allow-pty",
        )),
        Some(_) => Ok(()),
    }
}

/// Text when the bytes are UTF-8 (known credential shapes replaced, as in logs), Base64 otherwise.
pub(super) fn content(mut value: Value) -> Value {
    let bytes = value["content"]
        .as_str()
        .and_then(|text| STANDARD.decode(text).ok())
        .unwrap_or_default();
    match String::from_utf8(bytes) {
        Ok(text) => {
            value["text"] = json!(crate::rules::redact_secrets(&text));
            value["encoding"] = json!("text");
            value.as_object_mut().map(|map| map.remove("content"));
        }
        Err(_) => value["encoding"] = json!("base64"),
    }
    value
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SendInput {
    data: Option<String>,
    signal: Option<String>,
}

/// Input for a command running in a terminal, or a signal for any running command.
pub(super) async fn input(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(input): Input<SendInput>,
) -> Result<Json<Value>> {
    let data = input.data.unwrap_or_default();
    if data.len() > MAX_INPUT_BYTES || data.contains('\0') {
        return Err(ApiError::validation("data", "At most 65536 bytes, no NUL"));
    }
    if let Some(signal) = &input.signal {
        if !matches!(signal.as_str(), "interrupt" | "eof" | "terminate" | "kill") {
            return Err(ApiError::validation(
                "signal",
                "Use interrupt, eof, terminate or kill",
            ));
        }
    }
    if data.is_empty() && input.signal.is_none() {
        return Err(ApiError::validation("data", "Send data, a signal or both"));
    }
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let execution = find_execution(&state, &repo, &user, &id).await?;
    let (_, workspace) = usable(&state, &user, &key, &execution.workspace_id, Access::Push).await?;
    if workspace.profile != PROFILE {
        return Err(ApiError::new(
            409,
            "not_native",
            "Input and signals reach commands of native sessions only; use cancel_execution",
        ));
    }
    if execution.status != "running" {
        return Err(ApiError::new(
            409,
            "not_running",
            format!("The execution is {}", execution.status),
        ));
    }
    let job =
        json!({"worktree_id":workspace.id,"execution_id":id,"data":data,"signal":input.signal});
    let answer = state
        .runners
        .call(
            &workspace.runner_id,
            &workspace.id,
            tool::INPUT,
            job,
            JOB_SECONDS,
        )
        .await
        .map_err(refusal)?;
    // What was typed may be a secret: only its size is recorded.
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "execution.input",
        &id,
        json!({"workspaceId":workspace.id,"executionId":id,"bytes":data.len(),"signal":input.signal}),
    )
    .await;
    Ok(Json(answer))
}

#[derive(Deserialize)]
pub(super) struct Range {
    stream: Option<String>,
    offset: Option<u64>,
    length: Option<u64>,
}

/// Any part of an execution's full output, which stays on the device (up to 256 MiB per stream,
/// for 24 hours), while the server keeps at most 1 MiB of log.
pub(super) async fn output(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<Range>,
) -> Result<Json<Value>> {
    let stream = query.stream.unwrap_or_else(|| "stdout".into());
    if !matches!(stream.as_str(), "stdout" | "stderr") {
        return Err(ApiError::validation("stream", "Use stdout or stderr"));
    }
    let length = query.length.unwrap_or(64 * 1024);
    if !(1..=MAX_RANGE_BYTES).contains(&length) {
        return Err(ApiError::validation("length", "Use 1 to 1048576 bytes"));
    }
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let execution = find_execution(&state, &repo, &user, &id).await?;
    let (_, workspace) = usable(&state, &user, &key, &execution.workspace_id, Access::Read).await?;
    if workspace.profile != PROFILE {
        return Err(ApiError::new(
            409,
            "not_native",
            "Sandbox output is in get_execution_logs",
        ));
    }
    let job = json!({"worktree_id":workspace.id,"execution_id":id,"stream":stream,
        "offset":query.offset.unwrap_or(0),"length":length});
    let answer = state
        .runners
        .call(
            &workspace.runner_id,
            &workspace.id,
            tool::OUTPUT,
            job,
            JOB_SECONDS,
        )
        .await
        .map_err(refusal)?;
    let mut value = content(answer);
    value["status"] = json!(execution.status);
    Ok(Json(value))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileRange {
    path: String,
    offset: Option<u64>,
    length: Option<u64>,
    whole_hash: Option<bool>,
}

/// A part of a file of any size in a native session: large local files are read where they are,
/// in parts, instead of being transferred whole.
pub(super) async fn file_range(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<FileRange>,
) -> Result<Json<Value>> {
    check_path(&query.path)
        .map_err(|error| ApiError::new(400, "invalid_path", error.to_string()))?;
    let length = query.length.unwrap_or(64 * 1024);
    if !(1..=MAX_RANGE_BYTES).contains(&length) {
        return Err(ApiError::validation("length", "Use 1 to 1048576 bytes"));
    }
    let (_, workspace) = usable(&state, &user, &key, &id, Access::Read).await?;
    if workspace.profile != PROFILE {
        return Err(ApiError::new(
            409,
            "not_native",
            "Ranged reads are for native sessions; use read_workspace_file",
        ));
    }
    let job = json!({"worktree_id":id,"path":query.path,"offset":query.offset.unwrap_or(0),
        "length":length,"whole_hash":query.whole_hash == Some(true)});
    let answer = state
        .runners
        .call(
            &workspace.runner_id,
            &id,
            tool::READ_RANGE,
            job,
            JOB_SECONDS,
        )
        .await
        .map_err(refusal)?;
    let mut value = content(answer);
    value["path"] = json!(query.path);
    Ok(Json(value))
}
