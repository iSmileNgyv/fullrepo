//! O1 batches (docs/optimization/O1-IMPLEMENTATION-PLAN.md): up to 20 shell commands that the server
//! starts one after another in one workspace. Each started step is an ordinary execution, admitted
//! by the same code as `start_execution` (`admit`, `dispatch`) after the caller, the workspace and
//! the device's capabilities are checked again. So a batch can do nothing a series of
//! `start_execution` calls by the same caller could not: every step counts against the execution
//! rate, and its logs, output, cancellation and recovery are those of any execution.
//!
//! Progress is durable: the batch row (`current_step`) and the step executions. A step is started at
//! most once (`executions_batch_step_idx`). A lost or interrupted step ends the batch
//! `interrupted`; nothing is ever started again. Values that are never stored (env values, commands
//! as given when they held a credential) live in this process only: after a restart a batch that
//! still needs them ends `interrupted` instead of running without them.

use super::{
    admit, check_key, dispatch, refusal, task_token, until_ended, usable, BatchStep, Execution,
    StartSpec, MAX_WAIT_SECONDS,
};
use crate::{
    api_date, audit,
    auth::{now, reload_user, ActorKind, User, Via},
    error::{ApiError, Input, Params, Result},
    repositories::{authorized, Access, Repository},
    runners::{lock, new_id, system_audit},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};
use chrono::NaiveDateTime;
use fullrepo_runner::protocol::{JobRef, Message};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::time::Duration as Wait;

pub(in crate::runners) const MAX_STEPS: usize = 20;
const MAX_COMMANDS_BYTES: usize = 64 * 1024;
const MAX_NAME_CHARS: usize = 80;
const DEFAULT_TAIL_LINES: i64 = 20;
const MAX_TAIL_LINES: i64 = 200;
const TAIL_CHARS: usize = 2000;
/// The whole batch view stays below this; longer tails are cut first.
const VIEW_BYTES: usize = 24 * 1024;
/// How long a step waits for the execution rate to allow it before the batch fails.
const RATE_WAIT: Wait = Wait::from_secs(60);
/// Steps that ended are detected within this; long-running steps once a second.
const POLL: Wait = Wait::from_millis(250);

/// What a running batch needs and the database never holds.
#[derive(Clone, Default)]
pub(in crate::runners) struct BatchMemory {
    env: Map<String, Value>,
    commands: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StepInput {
    name: Option<String>,
    command: String,
    working_directory: Option<String>,
    timeout_seconds: Option<i32>,
    continue_on_error: Option<bool>,
    tail_lines: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StartBatch {
    idempotency_key: String,
    steps: Vec<StepInput>,
    env: Option<Map<String, Value>>,
    max_output_bytes: Option<i64>,
    wait_seconds: Option<i64>,
}

/// A step as stored: the command with known credential shapes replaced (`sensitive` when that
/// changed it; the command as given is then only in memory).
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    name: String,
    command: String,
    sensitive: bool,
    working_directory: Option<String>,
    timeout_seconds: i32,
    continue_on_error: bool,
    tail_lines: i64,
}

#[derive(sqlx::FromRow)]
struct Batch {
    id: String,
    workspace_id: String,
    repository_id: i64,
    repo_key: String,
    user_id: i64,
    token_id: Option<i64>,
    auth_method: String,
    actor_kind: String,
    agent: Option<String>,
    status: String,
    steps: Value,
    env_names: Option<Vec<String>>,
    output_bytes: i32,
    current_step: i32,
    cancel_requested_at: Option<NaiveDateTime>,
    error: Option<String>,
    created_at: NaiveDateTime,
    finished_at: Option<NaiveDateTime>,
    deadline_at: NaiveDateTime,
    auth_expires_at: Option<NaiveDateTime>,
    session_id: Option<i64>,
}

const BATCH: &str = "SELECT b.id,b.workspace_id,w.repository_id,p.repo_key::text AS repo_key,b.user_id,b.token_id,
        b.auth_method,b.actor_kind,b.agent,b.status,b.steps,b.env_names,b.output_bytes,b.current_step,
        b.cancel_requested_at,b.error,b.created_at,b.finished_at,
        coalesce(b.deadline_at,b.created_at + interval '24 hours') AS deadline_at,b.auth_expires_at,b.session_id
     FROM fullrepo_execution_batches b JOIN fullrepo_workspaces w ON w.id=b.workspace_id
     JOIN fullrepo_repositories p ON p.id=w.repository_id";

impl Batch {
    fn steps(&self) -> Vec<Step> {
        serde_json::from_value(self.steps.clone()).unwrap_or_default()
    }

    fn needs_memory(&self, step: &Step) -> bool {
        step.sensitive
            || self
                .env_names
                .as_ref()
                .is_some_and(|names| !names.is_empty())
    }
}

fn via_name(via: Via) -> &'static str {
    match via {
        Via::Bearer => "bearer",
        Via::Session => "session",
        Via::Pat => "pat",
    }
}

fn via_from(name: &str) -> Via {
    match name {
        "bearer" => Via::Bearer,
        "session" => Via::Session,
        _ => Via::Pat,
    }
}

/// A batch of the caller's own workspaces (a task token: only those it created).
async fn find_batch(state: &AppState, repo: &Repository, user: &User, id: &str) -> Result<Batch> {
    sqlx::query_as(&format!(
        "{BATCH} WHERE b.id=$1 AND w.repository_id=$2 AND w.user_id=$3 AND ($4::bigint IS NULL OR w.task_token_id=$4)"
    ))
    .bind(id)
    .bind(repo.id)
    .bind(user.user_id)
    .bind(task_token(user))
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| ApiError::new(404, "batch_not_found", "Batch not found"))
}

async fn load(state: &AppState, id: &str) -> sqlx::Result<Option<Batch>> {
    sqlx::query_as(&format!("{BATCH} WHERE b.id=$1"))
        .bind(id)
        .fetch_optional(&state.pool)
        .await
}

async fn step_executions(state: &AppState, id: &str) -> sqlx::Result<Vec<Execution>> {
    sqlx::query_as("SELECT * FROM fullrepo_executions WHERE batch_id=$1 ORDER BY batch_step")
        .bind(id)
        .fetch_all(&state.pool)
        .await
}

// ------------------------------------------------------------------ REST

pub(super) async fn start(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(input): Input<StartBatch>,
) -> Result<(StatusCode, Json<Value>)> {
    if input.idempotency_key.is_empty() {
        return Err(ApiError::validation(
            "idempotencyKey",
            "Use 1-100 characters",
        ));
    }
    check_key(Some(&input.idempotency_key))?;
    let wait = input.wait_seconds.unwrap_or(0);
    if !(0..=MAX_WAIT_SECONDS).contains(&wait) {
        return Err(ApiError::validation("waitSeconds", "Use 0 to 20 seconds"));
    }
    if input.steps.is_empty() || input.steps.len() > MAX_STEPS {
        return Err(ApiError::validation("steps", "Use 1 to 20 steps"));
    }
    if input
        .steps
        .iter()
        .map(|step| step.command.len())
        .sum::<usize>()
        > MAX_COMMANDS_BYTES
    {
        return Err(ApiError::validation(
            "steps",
            "At most 64 KiB of commands in total",
        ));
    }
    let env = input.env.unwrap_or_default();
    let mut specs = Vec::with_capacity(input.steps.len());
    let mut steps = Vec::with_capacity(input.steps.len());
    for (index, step) in input.steps.into_iter().enumerate() {
        let name = step.name.unwrap_or_else(|| format!("step {}", index + 1));
        if name.trim().is_empty()
            || name.chars().count() > MAX_NAME_CHARS
            || name.chars().any(char::is_control)
        {
            return Err(ApiError::validation(
                "steps.name",
                "Use 1 to 80 characters without control characters",
            ));
        }
        let tail_lines = step.tail_lines.unwrap_or(DEFAULT_TAIL_LINES);
        if !(0..=MAX_TAIL_LINES).contains(&tail_lines) {
            return Err(ApiError::validation("steps.tailLines", "Use 0 to 200"));
        }
        // Exactly the checks of start_execution, per step.
        let spec = StartSpec::check(super::Start {
            command: step.command,
            timeout_seconds: step.timeout_seconds,
            working_directory: step.working_directory,
            env: Some(env.clone()),
            max_output_bytes: input.max_output_bytes,
            ..Default::default()
        })?;
        let stored = crate::rules::redact_secrets(&spec.command).into_owned();
        steps.push(Step {
            name,
            sensitive: stored != spec.command,
            command: stored,
            working_directory: (!spec.directory.is_empty()).then(|| spec.directory.clone()),
            timeout_seconds: spec.timeout,
            continue_on_error: step.continue_on_error == Some(true),
            tail_lines,
        });
        specs.push(spec);
    }
    let (repo, workspace) = usable(&state, &user, &key, &id, Access::Push).await?;
    for spec in &specs {
        spec.check_workspace(&state, &workspace).await?;
    }
    let batch_id = new_id("bat");
    let env_names: Vec<String> = env.keys().cloned().collect();
    let mut first = specs.remove(0);
    first.idempotency_key = Some(format!("{batch_id}#0"));

    let mut tx = state.pool.begin().await?;
    crate::auth::lock_token_owner(&mut tx, user.user_id).await?;
    let known: Option<String> = sqlx::query_scalar(
        "SELECT id FROM fullrepo_execution_batches WHERE workspace_id=$1 AND idempotency_key=$2",
    )
    .bind(&id)
    .bind(&input.idempotency_key)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(known) = known {
        // The same request again: its batch, nothing started.
        drop(tx);
        let batch = waited(&state, &repo, &user, &known, wait).await?;
        return Ok((StatusCode::OK, Json(batch)));
    }
    let created = now();
    let lifetime = state
        .config
        .fullrepo
        .runners
        .batch_max_lifetime_seconds
        .max(1);
    let inserted = sqlx::query(
        "INSERT INTO fullrepo_execution_batches
           (id,workspace_id,user_id,token_id,auth_method,actor_kind,agent,status,steps,env_names,output_bytes,
            idempotency_key,created_at,deadline_at,auth_expires_at,session_id)
         VALUES ($1,$2,$3,$4,$5,$6,$7,'running',$8,$9,$10,$11,$12,$13,$14,$15) ON CONFLICT DO NOTHING",
    )
    .bind(&batch_id)
    .bind(&id)
    .bind(user.user_id)
    .bind(user.token_id)
    .bind(via_name(user.auth_method))
    .bind(user.actor_kind.as_str())
    .bind(&user.agent)
    .bind(json!(steps))
    .bind(&env_names)
    .bind(first.output_bytes as i32)
    .bind(&input.idempotency_key)
    .bind(created)
    .bind(created + chrono::Duration::seconds(lifetime))
    .bind(user.auth_expires_at)
    .bind(user.session_id)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(ApiError::new(
            409,
            "execution_running",
            "A batch is running in this workspace; wait for it or cancel it",
        ));
    }
    let step = BatchStep {
        id: &batch_id,
        index: 0,
    };
    // The first step is admitted with the batch: a batch the rate or the workspace refuses is not
    // created at all.
    let Some(execution) = admit(&mut tx, &state, &user, &workspace, &first, Some(step)).await?
    else {
        return Err(ApiError::new(
            409,
            "execution_running",
            "An execution is running in this workspace; wait for it or cancel it",
        ));
    };
    tx.commit().await?;
    let commands: Vec<String> = std::iter::once(first.command.clone())
        .chain(specs.iter().map(|spec| spec.command.clone()))
        .collect();
    lock(&state.runners.batches).insert(
        batch_id.clone(),
        BatchMemory {
            env: env.clone(),
            commands,
        },
    );
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "batch.start",
        &batch_id,
        json!({"workspaceId":id,"batchId":batch_id,"steps":steps.len(),"envNames":env_names}),
    )
    .await;
    // A runner that cannot take it ends the step `failed`; the batch view says so.
    let _ = dispatch(
        &state,
        &user,
        &repo,
        &workspace,
        &execution,
        &first,
        Some(step),
    )
    .await;
    spawn_driver(state.clone(), batch_id.clone());
    let batch = waited(&state, &repo, &user, &batch_id, wait).await?;
    Ok((StatusCode::CREATED, Json(batch)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WaitFor {
    wait_seconds: Option<i64>,
}

pub(super) async fn read(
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
    Ok(Json(waited(&state, &repo, &user, &id, wait).await?))
}

/// Stops a batch: no further step starts, and the running one is cancelled like
/// `cancel_execution` cancels it. Its files stay. Does nothing when the batch already ended.
pub(super) async fn cancel(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let batch = find_batch(&state, &repo, &user, &id).await?;
    if batch.status == "running" {
        sqlx::query(
            "UPDATE fullrepo_execution_batches SET cancel_requested_at=coalesce(cancel_requested_at,$2)
             WHERE id=$1 AND status='running'",
        )
        .bind(&id)
        .bind(now())
        .execute(&state.pool)
        .await?;
        let running: Option<(String, String)> = sqlx::query_as(
            "SELECT id,runner_id FROM fullrepo_executions WHERE batch_id=$1 AND status='running'",
        )
        .bind(&id)
        .fetch_optional(&state.pool)
        .await?;
        if let Some((execution, runner)) = &running {
            sqlx::query(
                "UPDATE fullrepo_executions SET cancel_requested_at=coalesce(cancel_requested_at,$2) WHERE id=$1",
            )
            .bind(execution)
            .bind(now())
            .execute(&state.pool)
            .await?;
            let job = JobRef {
                job_id: execution.clone(),
                attempt: 1,
            };
            state
                .runners
                .send(runner, Message::JobCancel { job, reason: None })
                .map_err(refusal)?;
        }
        audit::allowed(
            &state.pool,
            &user,
            Some(repo.id),
            "batch.cancel",
            &id,
            json!({"workspaceId":batch.workspace_id,"batchId":id,
                "cancelledExecution":running.as_ref().map(|(execution, _)| execution)}),
        )
        .await;
        // A driver that is gone (another process, a restart) is replaced by the supervisor; this
        // one ends it now when no step runs.
        spawn_driver(state.clone(), id.clone());
    }
    // Stopping normally takes well under a second.
    for _ in 0..30 {
        let batch = find_batch(&state, &repo, &user, &id).await?;
        if batch.status != "running" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(200)).await;
    }
    Ok(Json(waited(&state, &repo, &user, &id, 0).await?))
}

/// The batch's view after waiting up to `wait` seconds for its end.
async fn waited(
    state: &AppState,
    repo: &Repository,
    user: &User,
    id: &str,
    wait: i64,
) -> Result<Value> {
    let until = tokio::time::Instant::now() + Wait::from_secs(wait as u64);
    loop {
        let ended = state.runners.finished.notified();
        tokio::pin!(ended);
        ended.as_mut().enable();
        let batch = find_batch(state, repo, user, id).await?;
        if batch.status != "running" || tokio::time::Instant::now() >= until {
            return Ok(view(state, &batch).await?);
        }
        // A step's end wakes this; the batch itself ends a moment later, after its driver.
        until_ended(ended, until).await;
    }
}

/// A step as callers see it: `pending`, `running`, `completed` (exit 0), `failed` (non-zero exit,
/// refused, timed out), `cancelled`, `interrupted` (lost or interrupted: it may have run partly)
/// or `skipped` (never started because the batch stopped).
fn step_status(execution: &Execution) -> (&'static str, Option<&'static str>) {
    match execution.status.as_str() {
        "running" => ("running", None),
        "completed" if execution.exit_code == Some(0) => ("completed", None),
        "completed" => ("failed", Some("exit_code")),
        "timed_out" => ("failed", Some("timed_out")),
        "cancelled" => ("cancelled", None),
        "lost" | "interrupted" => ("interrupted", None),
        _ => ("failed", Some("not_run")),
    }
}

async fn tail(state: &AppState, execution: &str, lines: i64) -> sqlx::Result<String> {
    if lines == 0 {
        return Ok(String::new());
    }
    let mut chunks: Vec<String> = sqlx::query_scalar(
        "SELECT text FROM fullrepo_execution_logs WHERE execution_id=$1 ORDER BY seq DESC LIMIT 50",
    )
    .bind(execution)
    .fetch_all(&state.pool)
    .await?;
    chunks.reverse();
    let text = chunks.concat();
    let trimmed = text.strip_suffix('\n').unwrap_or(&text);
    let kept: Vec<&str> = trimmed.rsplit('\n').take(lines as usize).collect();
    let text: String = kept.into_iter().rev().collect::<Vec<_>>().join("\n");
    let skip = text.chars().count().saturating_sub(TAIL_CHARS);
    Ok(text.chars().skip(skip).collect())
}

/// The code a batch ended with when it did not finish its steps: the leading word of `error`
/// (`batch_expired`, `authorization_expired`, `authorization_revoked`, `step_not_allowed`, ...).
fn end_reason(batch: &Batch) -> Option<&str> {
    let error = batch.error.as_deref()?;
    let code = error.split(':').next()?;
    (!code.is_empty() && code.chars().all(|c| c.is_ascii_lowercase() || c == '_')).then_some(code)
}

async fn view(state: &AppState, batch: &Batch) -> sqlx::Result<Value> {
    let steps = batch.steps();
    let executions = step_executions(state, &batch.id).await?;
    let mut failed = 0;
    let mut list = Vec::with_capacity(steps.len());
    for (index, step) in steps.iter().enumerate() {
        let execution = executions
            .iter()
            .find(|execution| execution.batch_step == Some(index as i32));
        let mut item = json!({"index":index,"name":step.name,"command":step.command,
            "continueOnError":step.continue_on_error});
        match execution {
            Some(execution) => {
                let (status, reason) = step_status(execution);
                if status == "failed" {
                    failed += 1;
                }
                item["status"] = json!(status);
                item["reason"] = json!(reason);
                item["executionId"] = json!(execution.id);
                item["exitCode"] = json!(execution.exit_code);
                item["durationMs"] = json!(execution.duration_ms);
                item["error"] = json!(execution.error);
                item["logBytes"] = json!(execution.log_bytes);
                item["logTruncated"] = json!(execution.log_truncated);
                if step.tail_lines > 0 {
                    item["tail"] = json!(tail(state, &execution.id, step.tail_lines).await?);
                }
            }
            None if batch.status == "running" => item["status"] = json!("pending"),
            None => item["status"] = json!("skipped"),
        }
        list.push(item);
    }
    let mut value = json!({"id":batch.id,"workspaceId":batch.workspace_id,"status":batch.status,
        "currentStep":batch.current_step,"stepCount":steps.len(),"failedSteps":failed,"error":batch.error,
        "envNames":batch.env_names,"cancelRequested":batch.cancel_requested_at.is_some(),
        "endReason":end_reason(batch),"deadlineAt":api_date::format(batch.deadline_at),
        "createdAt":api_date::format(batch.created_at),"finishedAt":batch.finished_at.map(api_date::format),
        "durationMs":batch.finished_at.map(|end| (end - batch.created_at).num_milliseconds()),
        "steps":list,"truncated":false});
    // Bounded: halve the longest tail until the view fits.
    while value.to_string().len() > VIEW_BYTES {
        let longest = value["steps"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .max_by_key(|(_, step)| step["tail"].as_str().map_or(0, str::len))
            .filter(|(_, step)| step["tail"].as_str().is_some_and(|tail| !tail.is_empty()))
            .map(|(index, _)| index);
        let Some(index) = longest else { break };
        let tail = value["steps"][index]["tail"].as_str().unwrap().to_owned();
        let chars: Vec<char> = tail.chars().collect();
        let kept: String = chars[chars.len() / 2..].iter().collect();
        value["steps"][index]["tail"] = json!(kept);
        value["truncated"] = json!(true);
    }
    Ok(value)
}

// ------------------------------------------------------------------ driver

/// Starts driving a batch in this process unless it already is.
fn spawn_driver(state: AppState, id: String) {
    if !lock(&state.runners.drivers).insert(id.clone()) {
        return;
    }
    tokio::spawn(async move {
        if let Err(error) = drive(&state, &id).await {
            tracing::warn!(%error, batch = %id, "batch driver stopped; the supervisor resumes it");
        }
        lock(&state.runners.drivers).remove(&id);
    });
}

/// Running batches without a driver in this process (after a restart, or a driver that stopped on
/// a database error) get one. Called by the runner supervisor every few seconds.
pub(in crate::runners) async fn resume_batches(state: &AppState) -> sqlx::Result<()> {
    let running: Vec<String> =
        sqlx::query_scalar("SELECT id FROM fullrepo_execution_batches WHERE status='running'")
            .fetch_all(&state.pool)
            .await?;
    for id in running {
        spawn_driver(state.clone(), id);
    }
    Ok(())
}

enum Refusal {
    /// Nothing was started and the reason passes by itself: the execution rate
    /// (`execution_rate_limited`) or a runner that is reconnecting (`runner_offline`). The step
    /// waits up to [`RATE_WAIT`], then the batch fails.
    Wait(&'static str),
    /// The caller, the workspace or the device no longer allows this step.
    NotAllowed(String),
    /// Values that were only in memory are gone (the server restarted).
    MemoryLost,
    /// The batch's lifetime or the caller's credential ended: no new step, ever (`batch_expired`,
    /// `authorization_expired`, `authorization_revoked`).
    Over(&'static str),
}

async fn drive(state: &AppState, id: &str) -> sqlx::Result<()> {
    let mut rate_limited_since: Option<tokio::time::Instant> = None;
    loop {
        let ended = state.runners.finished.notified();
        tokio::pin!(ended);
        ended.as_mut().enable();
        let Some(batch) = load(state, id).await? else {
            return Ok(());
        };
        if batch.status != "running" {
            lock(&state.runners.batches).remove(id);
            return Ok(());
        }
        let steps = batch.steps();
        let index = batch.current_step;
        let execution: Option<Execution> =
            sqlx::query_as("SELECT * FROM fullrepo_executions WHERE batch_id=$1 AND batch_step=$2")
                .bind(id)
                .bind(index)
                .fetch_optional(&state.pool)
                .await?;
        match execution {
            Some(execution) if execution.status == "running" => {
                // Short steps are followed closely, long ones (builds) once a second.
                let running = now() - execution.created_at;
                let pause = if running < chrono::Duration::seconds(10) {
                    POLL
                } else {
                    Wait::from_secs(1)
                };
                tokio::select! {
                    () = ended => {}
                    () = tokio::time::sleep(pause) => {}
                }
            }
            Some(execution) => {
                let step = &steps[index as usize];
                let (status, reason) = step_status(&execution);
                let last = index as usize + 1 >= steps.len();
                let proceed = status == "completed"
                    || (reason == Some("exit_code") && step.continue_on_error);
                if batch.cancel_requested_at.is_some() || status == "cancelled" {
                    // Cancelled by the caller, or by the supervisor (access withdrawn, workspace expired).
                    let error = (status == "cancelled" && batch.cancel_requested_at.is_none())
                        .then(|| {
                            format!(
                                "Step {} was cancelled: {}",
                                index + 1,
                                execution
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| "cancel_execution".into())
                            )
                        });
                    end(state, &batch, "cancelled", error).await?;
                } else if status == "interrupted" {
                    let error = format!(
                        "Step {} was {}: it may have run partly and is never started again",
                        index + 1,
                        execution.status
                    );
                    end(state, &batch, "interrupted", Some(error)).await?;
                } else if proceed && last {
                    end(state, &batch, "completed", None).await?;
                } else if proceed {
                    sqlx::query(
                        "UPDATE fullrepo_execution_batches SET current_step=$3
                         WHERE id=$1 AND status='running' AND current_step=$2",
                    )
                    .bind(id)
                    .bind(index)
                    .bind(index + 1)
                    .execute(&state.pool)
                    .await?;
                } else {
                    let error = format!(
                        "Step {} ({}) {}",
                        index + 1,
                        step.name,
                        match reason {
                            Some("exit_code") =>
                                format!("exited with {}", execution.exit_code.unwrap_or_default()),
                            Some("timed_out") => "timed out".into(),
                            _ => "did not run".into(),
                        }
                    );
                    end(state, &batch, "failed", Some(error)).await?;
                }
            }
            None if batch.cancel_requested_at.is_some() => {
                end(state, &batch, "cancelled", None).await?;
            }
            None => match start_step(state, &batch, &steps, index).await? {
                Ok(()) => rate_limited_since = None,
                Err(Refusal::Wait(code)) => {
                    let since = *rate_limited_since.get_or_insert_with(tokio::time::Instant::now);
                    if since.elapsed() >= RATE_WAIT {
                        let error = if code == "execution_rate_limited" {
                            format!(
                                "execution_rate_limited: step {} could not start within {} s; at most {} executions per minute",
                                index + 1,
                                RATE_WAIT.as_secs(),
                                state.config.fullrepo.runners.max_executions_per_minute
                            )
                        } else {
                            format!(
                                "runner_offline: step {} could not start within {} s; the runner is not connected",
                                index + 1,
                                RATE_WAIT.as_secs()
                            )
                        };
                        end(state, &batch, "failed", Some(error)).await?;
                    } else {
                        tokio::time::sleep(Wait::from_secs(1)).await;
                    }
                }
                Err(Refusal::NotAllowed(reason)) => {
                    let error = format!("step_not_allowed: step {}: {reason}", index + 1);
                    end(state, &batch, "failed", Some(error)).await?;
                }
                Err(Refusal::Over(code)) => {
                    let error = format!(
                        "{code}: {}; step {} was not started",
                        match code {
                            "batch_expired" => "the batch reached its maximum lifetime",
                            "authorization_expired" => "the caller's credential expired",
                            _ => "the caller's credential was revoked",
                        },
                        index + 1
                    );
                    end(state, &batch, "failed", Some(error)).await?;
                }
                Err(Refusal::MemoryLost) => {
                    let error = format!(
                        "Step {} needs environment values or a command that are never stored, and the server restarted; it was not started",
                        index + 1
                    );
                    end(state, &batch, "interrupted", Some(error)).await?;
                }
            },
        }
    }
}

/// Starts step `index` as an ordinary execution, after checking the caller, the workspace and the
/// device again exactly as `start_execution` does.
async fn start_step(
    state: &AppState,
    batch: &Batch,
    steps: &[Step],
    index: i32,
) -> sqlx::Result<std::result::Result<(), Refusal>> {
    let step = &steps[index as usize];
    // The batch's row lock is taken first and held until the step is admitted: a cancellation waits
    // for it and is seen by the check below, and the lifetime, the credential and the permissions
    // are judged under it, immediately before the step is started.
    let mut tx = state.pool.begin().await?;
    let open: Option<bool> = sqlx::query_scalar(
        "SELECT status='running' AND cancel_requested_at IS NULL AND current_step=$2
         FROM fullrepo_execution_batches WHERE id=$1 FOR UPDATE",
    )
    .bind(&batch.id)
    .bind(index)
    .fetch_optional(&mut *tx)
    .await?;
    if open != Some(true) {
        return Ok(Ok(()));
    }
    if now() >= batch.deadline_at {
        return Ok(Err(Refusal::Over("batch_expired")));
    }
    if let Some(code) = crate::auth::credential_ended(
        &state.pool,
        via_from(&batch.auth_method),
        batch.auth_expires_at,
        batch.session_id,
    )
    .await?
    {
        return Ok(Err(Refusal::Over(code)));
    }
    let memory = lock(&state.runners.batches).get(&batch.id).cloned();
    let (command, env) = match memory {
        Some(memory) => (memory.commands[index as usize].clone(), memory.env),
        None if batch.needs_memory(step) => return Ok(Err(Refusal::MemoryLost)),
        None => (step.command.clone(), Map::new()),
    };
    let actor = if batch.actor_kind == "ai" {
        ActorKind::Ai
    } else {
        ActorKind::Human
    };
    let user = reload_user(
        &state.pool,
        batch.user_id,
        batch.token_id,
        via_from(&batch.auth_method),
        actor,
        batch.agent.clone(),
    )
    .await?;
    let Some(user) = user else {
        // The account was disabled or the PAT/task token revoked, expired or orphaned.
        return Ok(Err(Refusal::Over("authorization_revoked")));
    };
    let refused = |error: ApiError| -> sqlx::Result<std::result::Result<(), Refusal>> {
        if error.code() == "internal_error" {
            return Err(sqlx::Error::Protocol(error.message().into()));
        }
        if error.code() == "runner_offline" {
            return Ok(Err(Refusal::Wait("runner_offline")));
        }
        Ok(Err(Refusal::NotAllowed(format!(
            "{}: {}",
            error.code(),
            error.message()
        ))))
    };
    let (repo, workspace) = match usable(
        state,
        &user,
        &batch.repo_key,
        &batch.workspace_id,
        Access::Push,
    )
    .await
    {
        Ok(found) => found,
        Err(error) => return refused(error),
    };
    let spec = StartSpec {
        command,
        timeout: step.timeout_seconds,
        directory: step.working_directory.clone().unwrap_or_default(),
        env,
        network: "none".into(),
        output_bytes: i64::from(batch.output_bytes),
        pty: false,
        idempotency_key: Some(format!("{}#{index}", batch.id)),
    };
    if let Err(error) = spec.check_workspace(state, &workspace).await {
        return refused(error);
    }
    let step_ref = BatchStep {
        id: &batch.id,
        index,
    };
    let admitted = match admit(&mut tx, state, &user, &workspace, &spec, Some(step_ref)).await {
        Ok(admitted) => admitted,
        Err(error) if error.code() == "execution_rate_limited" => {
            return Ok(Err(Refusal::Wait("execution_rate_limited")))
        }
        Err(error) => return refused(error),
    };
    let Some(execution) = admitted else {
        drop(tx);
        // Already started (by an earlier driver): the loop follows it. Otherwise something else runs.
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM fullrepo_executions WHERE batch_id=$1 AND batch_step=$2)",
        )
        .bind(&batch.id)
        .bind(index)
        .fetch_one(&state.pool)
        .await?;
        if exists {
            return Ok(Ok(()));
        }
        return Ok(Err(Refusal::NotAllowed(
            "execution_running: another execution is running in this workspace".into(),
        )));
    };
    tx.commit().await?;
    let _ = dispatch(
        state,
        &user,
        &repo,
        &workspace,
        &execution,
        &spec,
        Some(step_ref),
    )
    .await;
    // A cancellation that came after the step was recorded but before its job was assigned found
    // a job the runner did not know yet: send it again now that it does.
    let cancelled: Option<bool> = sqlx::query_scalar(
        "SELECT cancel_requested_at IS NOT NULL FROM fullrepo_execution_batches WHERE id=$1",
    )
    .bind(&batch.id)
    .fetch_optional(&state.pool)
    .await?;
    if cancelled == Some(true) {
        let job = JobRef {
            job_id: execution.clone(),
            attempt: 1,
        };
        let _ = state.runners.send(
            &workspace.runner_id,
            Message::JobCancel { job, reason: None },
        );
    }
    Ok(Ok(()))
}

/// Ends the batch (once) and forgets what it kept in memory.
async fn end(
    state: &AppState,
    batch: &Batch,
    status: &str,
    error: Option<String>,
) -> sqlx::Result<()> {
    let error =
        error.map(|error| super::super::clipped(&crate::rules::redact_secrets(&error), 600));
    let ended = sqlx::query(
        "UPDATE fullrepo_execution_batches SET status=$2,error=$3,finished_at=$4 WHERE id=$1 AND status='running'",
    )
    .bind(&batch.id)
    .bind(status)
    .bind(&error)
    .bind(now())
    .execute(&state.pool)
    .await?;
    lock(&state.runners.batches).remove(&batch.id);
    if ended.rows_affected() == 1 {
        // Calls waiting for the batch answer now.
        state.runners.finished.notify_waiters();
        let started: i64 =
            sqlx::query_scalar("SELECT count(*) FROM fullrepo_executions WHERE batch_id=$1")
                .bind(&batch.id)
                .fetch_one(&state.pool)
                .await?;
        system_audit(
            &state.pool,
            Some(batch.user_id),
            Some(batch.repository_id),
            "batch.finish",
            &batch.id,
            "allowed",
            json!({"workspaceId":batch.workspace_id,"batchId":batch.id,"status":status,
                "stepsStarted":started,"error":error}),
        )
        .await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_never_reach_the_stored_steps_and_auth_methods_round_trip() {
        for via in [Via::Bearer, Via::Session, Via::Pat] {
            assert_eq!(via_from(via_name(via)), via);
        }
        let command = "curl -u me:AKIAIOSFODNN7EXAMPLE http://127.0.0.1/";
        let stored = crate::rules::redact_secrets(command);
        assert!(!stored.contains("AKIAIOSFODNN7EXAMPLE"));
        assert_ne!(stored, command, "a step like this is marked sensitive");
    }
}
