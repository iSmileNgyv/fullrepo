use super::{
    admin, audit_change,
    context::{self, Repo},
    cron::Cron,
    invalid, validate_text, Automation,
};
use crate::{
    api_date,
    auth::{now, User},
    error::{ApiError, Input, Params, Result},
    repositories::{authorized, Access},
    webhooks, AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};
use chrono::{Duration, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgConnection;
use std::collections::HashSet;
use tokio_util::sync::CancellationToken;

const STATUSES: &[&str] = &["pending", "running", "completed", "failed", "cancelled"];

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub(super) struct Run {
    pub(super) id: i64,
    automation_id: i64,
    repository_id: i64,
    pub(super) status: String,
    trigger: String,
    context: Value,
    dedup_key: Option<String>,
    #[serde(skip)]
    event_branch: Option<String>,
    attempts: i32,
    claimed_token_id: Option<i64>,
    #[serde(skip)]
    claimed_credential: Option<Vec<u8>>,
    claimed_actor: Option<Value>,
    #[serde(serialize_with = "api_date::optional")]
    claimed_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "api_date::optional")]
    lease_expires_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "api_date::optional")]
    finished_at: Option<NaiveDateTime>,
    summary: Option<String>,
    outputs: Option<Value>,
    error: Option<String>,
    #[serde(serialize_with = "api_date::required")]
    created_at: NaiveDateTime,
}

async fn announce(
    conn: &mut PgConnection,
    repo: &Repo,
    automation: &Automation,
    run: &Run,
) -> Result<()> {
    let pending = run.status == "pending";
    let mut payload = json!({
        "runId":run.id,"automationId":automation.id,"name":automation.name,"kind":automation.kind,
        "repository":{"key":repo.key,"name":repo.name},"trigger":run.trigger,
        "context":run.context,"status":run.status,"attempts":run.attempts
    });
    if pending {
        let mut chars = automation.instructions.chars();
        payload["instructions"] = json!(chars.by_ref().take(2000).collect::<String>());
        payload["truncated"] = json!(chars.next().is_some());
    } else {
        payload["error"] = json!(run.error);
        payload["outputs"] = json!(run.outputs);
    }
    webhooks::automation(
        conn,
        repo.id,
        if pending {
            "automation.run.pending"
        } else {
            "automation.run.finished"
        },
        run.event_branch.as_deref().unwrap_or(&repo.default_branch),
        payload,
    )
    .await
}

async fn announce_transition(conn: &mut PgConnection, run: &Run) -> Result<()> {
    let repo = Repo::load(conn, run.repository_id).await?;
    let automation = super::load(&mut *conn, repo.id, run.automation_id).await?;
    announce(conn, &repo, &automation, run).await
}

pub(super) async fn insert(
    conn: &mut PgConnection,
    repo: &Repo,
    automation: &Automation,
    trigger: &str,
    context: Value,
    event: Option<(&str, &str)>,
    at: NaiveDateTime,
) -> Result<Option<Run>> {
    let run: Option<Run> = sqlx::query_as(
        "INSERT INTO fullrepo_automation_runs (automation_id,repository_id,status,trigger,context,dedup_key,event_branch,created_at)
         VALUES ($1,$2,'pending',$3,$4,$5,$6,$7)
         ON CONFLICT (automation_id,dedup_key) WHERE dedup_key IS NOT NULL DO NOTHING RETURNING *",
    )
    .bind(automation.id).bind(repo.id).bind(trigger).bind(context)
    .bind(event.map(|(dedup, _)| dedup)).bind(event.map(|(_, branch)| branch)).bind(at)
    .fetch_optional(&mut *conn).await?;
    if let Some(run) = &run {
        sqlx::query(
            "UPDATE fullrepo_automations SET last_run_at=greatest(last_run_at,$2) WHERE id=$1",
        )
        .bind(automation.id)
        .bind(at)
        .execute(&mut *conn)
        .await?;
        announce(conn, repo, automation, run).await?;
    }
    Ok(run)
}

fn missing_run() -> ApiError {
    ApiError::new(404, "automation_run_not_found", "Automation run not found")
}

fn conflict(code: &'static str, message: &str) -> ApiError {
    ApiError::new(409, code, message)
}

async fn load(conn: &mut PgConnection, repo: i64, id: i64, lock: bool) -> Result<Run> {
    let suffix = if lock { " FOR UPDATE" } else { "" };
    sqlx::query_as(&format!(
        "SELECT * FROM fullrepo_automation_runs WHERE repository_id=$1 AND id=$2{suffix}"
    ))
    .bind(repo)
    .bind(id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(missing_run)
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Filters {
    status: Option<String>,
    automation_id: Option<i64>,
    limit: Option<i64>,
    offset: Option<i64>,
}

impl Filters {
    fn validate(&self) -> Result<()> {
        if self
            .status
            .as_deref()
            .is_some_and(|status| !STATUSES.contains(&status))
        {
            return Err(invalid("status", "Unknown automation run status"));
        }
        if self.limit.is_some_and(|limit| !(1..=100).contains(&limit)) {
            return Err(invalid("limit", "Use a limit between 1 and 100"));
        }
        if self.offset.is_some_and(|offset| offset < 0) {
            return Err(invalid("offset", "Use a nonnegative offset"));
        }
        Ok(())
    }
}

async fn list_for(
    state: &AppState,
    repos: &[i64],
    query: Filters,
    oldest_first: bool,
) -> Result<Json<Value>> {
    let order = if oldest_first { "ASC" } else { "DESC" };
    let rows = sqlx::query_as::<_, Run>(&format!(
        "SELECT * FROM fullrepo_automation_runs WHERE repository_id=ANY($1)
         AND ($2::text IS NULL OR status=$2) AND ($3::bigint IS NULL OR automation_id=$3)
         ORDER BY id {order} LIMIT $4 OFFSET $5",
    ))
    .bind(repos)
    .bind(query.status)
    .bind(query.automation_id)
    .bind(query.limit.unwrap_or(50))
    .bind(query.offset.unwrap_or(0))
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(json!({"runs":rows})))
}

pub(super) async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<Filters>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    query.validate()?;
    list_for(&state, &[repo.id], query, false).await
}

pub(super) async fn global(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Params(mut query): Params<Filters>,
) -> Result<Json<Value>> {
    let status = query.status.get_or_insert_with(|| "pending".into()).clone();
    query.validate()?;
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT r.repo_key FROM fullrepo_repositories r WHERE ($2::bigint IS NULL OR r.id=$2)
         AND EXISTS (SELECT FROM fullrepo_automation_runs a WHERE a.repository_id=r.id AND a.status=$1
                     AND ($3::bigint IS NULL OR a.automation_id=$3))",
    ).bind(&status).bind(user.task_repository_id).bind(query.automation_id).fetch_all(&state.pool).await?;
    let mut visible = Vec::new();
    for key in keys {
        match authorized(&state.pool, &user, &key, Access::Read).await {
            Ok(repo) => visible.push(repo.id),
            Err(error) if matches!(error.code(), "permission_denied" | "repository_not_found") => {}
            Err(error) => return Err(error),
        }
    }
    list_for(&state, &visible, query, status == "pending").await
}

pub(super) async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Run>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    Ok(Json(
        load(&mut *state.pool.acquire().await?, repo.id, id, false).await?,
    ))
}

pub(super) async fn manual(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<(StatusCode, Json<Run>)> {
    let repo = admin(&state, &user, &key).await?;
    let mut tx = state.pool.begin().await?;
    let automation: Automation = sqlx::query_as(
        "SELECT * FROM fullrepo_automations WHERE repository_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(repo.id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::new(404, "automation_not_found", "Automation not found"))?;
    // Lock any pending rows as well: a concurrent claim must linearize before or after this check.
    let statuses: Vec<String> = sqlx::query_scalar(
        "SELECT status FROM fullrepo_automation_runs WHERE automation_id=$1
         AND status IN ('pending','running') ORDER BY id FOR UPDATE",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    if statuses.iter().any(|status| status == "running") {
        return Err(conflict(
            "run_already_claimed",
            "An agent is already running this automation",
        ));
    }
    let repo = Repo::load(&mut tx, repo.id).await?;
    let at = now();
    let context = context::build(&mut tx, &repo, &automation, None, at).await?;
    let run = insert(&mut tx, &repo, &automation, "manual", context, None, at)
        .await?
        .ok_or_else(|| ApiError::internal("Manual run was not inserted"))?;
    tx.commit().await?;
    audit_change(&state, &user, repo.id, "automation.run", id, Some(&run)).await;
    Ok((StatusCode::CREATED, Json(run)))
}

pub(super) async fn cancel(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Run>> {
    let repo = admin(&state, &user, &key).await?;
    let mut tx = state.pool.begin().await?;
    let run = load(&mut tx, repo.id, id, true).await?;
    if !matches!(run.status.as_str(), "pending" | "running") {
        return Err(conflict("run_not_open", "Run is already finished"));
    }
    let run: Run = sqlx::query_as(
        "UPDATE fullrepo_automation_runs SET status='cancelled',finished_at=$2,lease_expires_at=NULL
         WHERE id=$1 RETURNING *",
    ).bind(id).bind(now()).fetch_one(&mut *tx).await?;
    announce_transition(&mut tx, &run).await?;
    tx.commit().await?;
    audit_change(
        &state,
        &user,
        repo.id,
        "automation.cancel",
        run.automation_id,
        Some(&run),
    )
    .await;
    Ok(Json(run))
}

fn lease(state: &AppState) -> Duration {
    Duration::minutes(i64::from(state.config.fullrepo.automations.lease_minutes))
}

pub(super) async fn claim(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut tx = state.pool.begin().await?;
    let actor = json!({"userId":user.user_id,"kind":user.actor_kind.as_str(),"agent":user.agent});
    let run: Option<Run> = sqlx::query_as(
        "UPDATE fullrepo_automation_runs SET status='running',claimed_token_id=$3,claimed_actor=$4,claimed_credential=$6,
           claimed_at=clock_timestamp() AT TIME ZONE 'UTC',
           lease_expires_at=(clock_timestamp() AT TIME ZONE 'UTC')+$5::bigint * interval '1 minute'
         WHERE repository_id=$1 AND id=$2 AND status='pending' RETURNING *",
    )
    .bind(repo.id)
    .bind(id)
    .bind(user.token_id)
    .bind(actor)
    .bind(i64::from(state.config.fullrepo.automations.lease_minutes))
    .bind(user.credential_fingerprint.as_deref())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(run) = run else {
        load(&mut tx, repo.id, id, false).await?;
        return Err(conflict("run_not_pending", "Run is not pending"));
    };
    let automation = super::load(&mut *tx, repo.id, run.automation_id).await?;
    tx.commit().await?;
    audit_change(
        &state,
        &user,
        repo.id,
        "automation.claim",
        run.automation_id,
        Some(&run),
    )
    .await;
    let mut result = json!(run);
    result["instructions"] = json!(automation.instructions);
    Ok(Json(result))
}

fn require_claim(run: &Run, user: &User, at: NaiveDateTime) -> Result<NaiveDateTime> {
    if run.status != "running" {
        return Err(conflict("run_not_running", "Run is not running"));
    }
    if run.claimed_token_id != user.token_id
        || run.claimed_credential != user.credential_fingerprint
        || run
            .claimed_actor
            .as_ref()
            .and_then(|actor| actor["userId"].as_i64())
            != Some(user.user_id)
    {
        return Err(ApiError::forbidden(
            "Only the claiming token can update the run",
        ));
    }
    if run.lease_expires_at.is_none_or(|expiry| expiry <= at) {
        return Err(conflict("run_lease_expired", "The run lease has expired"));
    }
    run.claimed_at
        .ok_or_else(|| ApiError::internal("Running automation has no claim timestamp"))
}

pub(super) async fn heartbeat(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Run>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut tx = state.pool.begin().await?;
    let run = load(&mut tx, repo.id, id, true).await?;
    let at = now();
    require_claim(&run, &user, at)?;
    let run = sqlx::query_as(
        "UPDATE fullrepo_automation_runs SET lease_expires_at=greatest(lease_expires_at,$2)
         WHERE id=$1 RETURNING *",
    )
    .bind(id)
    .bind(at + lease(&state))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(run))
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Outputs {
    findings: Vec<i64>,
    docs: Vec<i64>,
    reports: Vec<i64>,
}

#[derive(Deserialize)]
pub(super) struct Completion {
    status: String,
    summary: String,
    #[serde(default)]
    outputs: Outputs,
    error: Option<String>,
    retry: Option<bool>,
}

async fn validate_outputs(
    conn: &mut PgConnection,
    run: &Run,
    user: &User,
    since: NaiveDateTime,
    outputs: &Outputs,
) -> Result<()> {
    let mut invalid = json!({});
    for (field, ids, query) in [
        ("findings", &outputs.findings,
         "SELECT DISTINCT f.id FROM fullrepo_findings f JOIN fullrepo_finding_reporters r ON r.finding_id=f.id
          WHERE f.repository_id=$1 AND f.id=ANY($2) AND r.token_id IS NOT DISTINCT FROM $3 AND r.user_id=$4 AND r.created_at>$5
          AND r.credential_fingerprint IS NOT DISTINCT FROM $6"),
        ("docs", &outputs.docs,
         "SELECT DISTINCT p.id FROM fullrepo_doc_pages p JOIN fullrepo_doc_versions v ON v.page_id=p.id
          WHERE p.repository_id=$1 AND p.id=ANY($2) AND v.token_id IS NOT DISTINCT FROM $3 AND v.user_id=$4 AND v.created_at>$5
          AND v.credential_fingerprint IS NOT DISTINCT FROM $6
          AND p.section<>'reports'"),
        ("reports", &outputs.reports,
         "SELECT DISTINCT p.id FROM fullrepo_doc_pages p JOIN fullrepo_doc_versions v ON v.page_id=p.id
          WHERE p.repository_id=$1 AND p.id=ANY($2) AND v.token_id IS NOT DISTINCT FROM $3 AND v.user_id=$4 AND v.created_at>$5
          AND v.credential_fingerprint IS NOT DISTINCT FROM $6
          AND p.section='reports'"),
    ] {
        if ids.is_empty() { continue; }
        let allowed: HashSet<_> = sqlx::query_scalar::<_, i64>(query)
            .bind(run.repository_id).bind(ids).bind(user.token_id).bind(user.user_id).bind(since)
            .bind(user.credential_fingerprint.as_deref())
            .fetch_all(&mut *conn).await?.into_iter().collect();
        let bad: Vec<_> = ids.iter().copied().filter(|id| !allowed.contains(id)).collect();
        if !bad.is_empty() { invalid[field] = json!(bad); }
    }
    if invalid.as_object().is_some_and(|bad| !bad.is_empty()) {
        return Err(ApiError::validation("outputs", "Output ids must belong to this repository and be written by the claiming token after claim")
            .with_extra(json!({"field":"outputs","invalidOutputs":invalid})));
    }
    Ok(())
}

/// Record one failed attempt and clear the claim if another agent can try it.
async fn fail(
    conn: &mut PgConnection,
    run: &Run,
    at: NaiveDateTime,
    retry: bool,
    summary: Option<&str>,
    outputs: Option<Value>,
    error: Option<&str>,
) -> Result<Run> {
    Ok(sqlx::query_as(
        "UPDATE fullrepo_automation_runs SET attempts=attempts+1,
           status=CASE WHEN $3 THEN 'pending' ELSE 'failed' END,
           claimed_token_id=CASE WHEN $3 THEN NULL ELSE claimed_token_id END,
           claimed_actor=CASE WHEN $3 THEN NULL ELSE claimed_actor END,
           claimed_credential=CASE WHEN $3 THEN NULL ELSE claimed_credential END,
           claimed_at=CASE WHEN $3 THEN NULL ELSE claimed_at END, lease_expires_at=NULL,
           finished_at=CASE WHEN $3 THEN NULL ELSE $2::timestamp END,
           summary=CASE WHEN $3 THEN NULL ELSE $4 END,
           outputs=CASE WHEN $3 THEN NULL ELSE $5::jsonb END,
           error=CASE WHEN $3 THEN NULL ELSE $6 END
         WHERE id=$1 RETURNING *",
    )
    .bind(run.id)
    .bind(at)
    .bind(retry)
    .bind(summary)
    .bind(outputs)
    .bind(error)
    .fetch_one(conn)
    .await?)
}

pub(super) async fn complete(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(input): Input<Completion>,
) -> Result<Json<Run>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut tx = state.pool.begin().await?;
    let run = load(&mut tx, repo.id, id, true).await?;
    let at = now();
    let claimed_at = require_claim(&run, &user, at)?;
    if !matches!(input.status.as_str(), "completed" | "failed") {
        return Err(invalid("status", "Use completed or failed"));
    }
    validate_text("summary", &input.summary, 0, 20000)?;
    if let Some(error) = &input.error {
        validate_text("error", error, 0, 20000)?;
    }
    validate_outputs(&mut tx, &run, &user, claimed_at, &input.outputs).await?;
    let outputs = json!(input.outputs);
    let run: Run = if input.status == "failed" {
        let retry = input.retry.unwrap_or(true)
            && run.attempts + 1 < state.config.fullrepo.automations.max_attempts;
        fail(
            &mut tx,
            &run,
            at,
            retry,
            Some(&input.summary),
            Some(outputs),
            input.error.as_deref(),
        )
        .await?
    } else {
        sqlx::query_as(
            "UPDATE fullrepo_automation_runs SET status='completed',finished_at=$2,lease_expires_at=NULL,
             summary=$3,outputs=$4 WHERE id=$1 RETURNING *",
        ).bind(id).bind(at).bind(input.summary).bind(outputs).fetch_one(&mut *tx).await?
    };
    announce_transition(&mut tx, &run).await?;
    tx.commit().await?;
    audit_change(
        &state,
        &user,
        repo.id,
        "automation.complete",
        run.automation_id,
        Some(&run),
    )
    .await;
    Ok(Json(run))
}

pub async fn run(state: AppState, stop: CancellationToken) -> anyhow::Result<()> {
    if !state.config.fullrepo.automations.enabled {
        return Ok(());
    }
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(
        state.config.fullrepo.automations.tick_seconds,
    ));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            _ = interval.tick() => {}
        }
        if let Err(error) = tick(&state, now()).await {
            tracing::warn!(code = error.code(), "automation tick failed");
        }
    }
}

const EXPIRED: &str =
    "((status='pending' AND created_at <= $2) OR (status='running' AND lease_expires_at <= $3))";

async fn expire(state: &AppState, id: i64, cutoff: NaiveDateTime, at: NaiveDateTime) -> Result<()> {
    let mut tx = state.pool.begin().await?;
    let run: Option<Run> = sqlx::query_as(&format!(
        "SELECT * FROM fullrepo_automation_runs WHERE id=$1 AND {EXPIRED} FOR UPDATE SKIP LOCKED"
    ))
    .bind(id)
    .bind(cutoff)
    .bind(at)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(run) = run else {
        return Ok(());
    };
    let run: Run =
        if run.status == "pending" {
            sqlx::query_as(
            "UPDATE fullrepo_automation_runs SET status='failed',error='no_agent',finished_at=$2
             WHERE id=$1 RETURNING *",
        ).bind(id).bind(at).fetch_one(&mut *tx).await?
        } else {
            let retry = run.attempts + 1 < state.config.fullrepo.automations.max_attempts;
            fail(&mut tx, &run, at, retry, None, None, Some("timeout")).await?
        };
    announce_transition(&mut tx, &run).await?;
    tx.commit().await?;
    Ok(())
}

const DUE: &str = "enabled AND trigger_type='schedule' AND next_run_at <= $1";

async fn schedule(state: &AppState, id: i64, at: NaiveDateTime) -> Result<()> {
    let mut tx = state.pool.begin().await?;
    let automation: Option<Automation> = sqlx::query_as(&format!(
        "SELECT * FROM fullrepo_automations WHERE {DUE} AND id=$2 FOR UPDATE SKIP LOCKED"
    ))
    .bind(at)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(automation) = automation else {
        return Ok(());
    };
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_automation_runs WHERE automation_id=$1 AND status IN ('pending','running'))",
    ).bind(id).fetch_one(&mut *tx).await?;
    let next = Cron::parse(automation.schedule.as_deref().unwrap_or_default())?
        .next(&mut tx, &automation.timezone, at)
        .await?;
    if !open {
        let repo = Repo::load(&mut tx, automation.repository_id).await?;
        let context = context::build(&mut tx, &repo, &automation, None, at).await?;
        insert(&mut tx, &repo, &automation, "schedule", context, None, at).await?;
    }
    sqlx::query(
        "UPDATE fullrepo_automations SET next_run_at=$2,skipped_runs=skipped_runs+$3 WHERE id=$1",
    )
    .bind(id)
    .bind(next)
    .bind(i32::from(open))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Process due definitions and expired runs using the caller's UTC clock.
pub async fn tick(state: &AppState, at: NaiveDateTime) -> Result<()> {
    if !state.config.fullrepo.automations.enabled {
        return Ok(());
    }
    let cutoff = at - Duration::hours(i64::from(state.config.fullrepo.automations.queue_ttl_hours));
    let expired: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM fullrepo_automation_runs WHERE ((status='pending' AND created_at <= $1)
                    OR (status='running' AND lease_expires_at <= $2)) ORDER BY id",
    )
    .bind(cutoff)
    .bind(at)
    .fetch_all(&state.pool)
    .await?;
    let mut result = Ok(());
    for id in expired {
        if let Err(error) = expire(state, id, cutoff, at).await {
            tracing::warn!(
                run_id = id,
                code = error.code(),
                "could not expire automation run"
            );
            result = Err(error);
        }
    }
    let due: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT id FROM fullrepo_automations WHERE {DUE} ORDER BY id"
    ))
    .bind(at)
    .fetch_all(&state.pool)
    .await?;
    for id in due {
        if let Err(error) = schedule(state, id, at).await {
            tracing::warn!(
                automation_id = id,
                code = error.code(),
                "could not schedule automation"
            );
            result = Err(error);
        }
    }
    result
}
