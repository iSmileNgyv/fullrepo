//! Repository automation definitions, run queue and scheduler.
mod context;
mod cron;
mod queue;

use crate::{
    api_date, audit,
    auth::{now, ActorKind, User},
    error::{ApiError, Input, Result},
    repositories::{authorized, lock, Access, Repository},
    rules, AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::NaiveDateTime;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgExecutor};

pub(crate) use context::{pull_opened, pushed, PullContext};
pub use queue::{run, tick};

const EVENTS: &[&str] = &["pull.opened", "pull.updated", "push"];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/repositories/{key}/automations",
            get(list).post(create),
        )
        .route(
            "/api/repositories/{key}/automations/templates",
            get(templates),
        )
        .route(
            "/api/repositories/{key}/automations/{id}",
            get(read).patch(update),
        )
        .route(
            "/api/repositories/{key}/automations/{id}/run",
            post(queue::manual),
        )
        .route("/api/repositories/{key}/automation-runs", get(queue::list))
        .route(
            "/api/repositories/{key}/automation-runs/{id}",
            get(queue::read),
        )
        .route(
            "/api/repositories/{key}/automation-runs/{id}/cancel",
            post(queue::cancel),
        )
        .route(
            "/api/repositories/{key}/automation-runs/{id}/claim",
            post(queue::claim),
        )
        .route(
            "/api/repositories/{key}/automation-runs/{id}/heartbeat",
            post(queue::heartbeat),
        )
        .route(
            "/api/repositories/{key}/automation-runs/{id}/complete",
            post(queue::complete),
        )
        .route("/api/automation-runs", get(queue::global))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Template {
    kind: &'static str,
    name: &'static str,
    trigger_type: &'static str,
    schedule: Option<&'static str>,
    events: &'static [&'static str],
    instructions: &'static str,
}

const fn scheduled(
    kind: &'static str,
    name: &'static str,
    schedule: &'static str,
    instructions: &'static str,
) -> Template {
    Template {
        kind,
        name,
        trigger_type: "schedule",
        schedule: Some(schedule),
        events: &[],
        instructions,
    }
}

const TEMPLATES: &[Template] = &[
    scheduled("repo_analysis", "Morning repository analysis", "0 8 * * *",
        "Use search, compare, and read_file to review recent changes; when the context has since, get_changes_since with it lists only what changed since the last completed run. Use report_finding for reproducible problems."),
    Template {
        kind: "pr_review",
        name: "Pull request review",
        trigger_type: "event",
        schedule: None,
        events: &["pull.opened", "pull.updated"],
        instructions: "Use compare and read_file to review the pull request. Use report_finding for problems tied to the pull request head. Never approve or merge.",
    },
    scheduled("weekly_report", "Weekly report", "0 9 * * 1",
        "Call get_repo_stats for the context period and use write_report to save commentary. Use only server-computed numbers."),
    scheduled("docs_freshness", "Documentation freshness", "0 8 * * *",
        "Use read_doc and compare to verify bound docs against code. Use mark_doc_outdated or write_doc to record the result."),
    scheduled("security_review", "Security review", "0 9 * * 1",
        "Use search, compare, and read_file to review repository changes for security issues; when the context has since, get_changes_since with it lists only what changed since the last completed run. Use report_finding to record defensive findings."),
    scheduled("performance_review", "Performance review", "0 9 * * 1",
        "Use compare and read_file to review performance-sensitive changes; when the context has since, get_changes_since with it lists only what changed since the last completed run. Use report_finding to record evidence-based observations."),
    scheduled("custom", "Custom workflow", "0 9 * * 1",
        "Use get_project_context and the tools needed for the repository task. Summarize the work and link the outputs you created."),
];

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Automation {
    id: i64,
    repository_id: i64,
    name: String,
    kind: String,
    trigger_type: String,
    schedule: Option<String>,
    timezone: String,
    events: Vec<String>,
    branch_filter: Option<String>,
    path_filter: Option<String>,
    instructions: String,
    enabled: bool,
    #[serde(serialize_with = "api_date::optional")]
    next_run_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "api_date::optional")]
    last_run_at: Option<NaiveDateTime>,
    skipped_runs: i32,
    // Only the list query selects it; single-row reads leave it null.
    #[sqlx(default)]
    last_run_status: Option<String>,
    created_by: Option<i64>,
    #[serde(serialize_with = "api_date::required")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "api_date::required")]
    updated_at: NaiveDateTime,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edit {
    kind: Option<String>,
    trigger_type: Option<String>,
    name: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    schedule: Option<Option<String>>,
    timezone: Option<String>,
    events: Option<Vec<String>>,
    #[serde(default, deserialize_with = "nullable")]
    branch_filter: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    path_filter: Option<Option<String>>,
    instructions: Option<String>,
    enabled: Option<bool>,
}

fn nullable<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::validation(field, message).with_extra(json!({"field":field}))
}

fn validate_text(field: &str, value: &str, min: usize, max: usize) -> Result<()> {
    if value.contains('\0') || !(min..=max).contains(&value.chars().count()) {
        return Err(invalid(
            field,
            &format!("Expected {min}–{max} characters without NUL"),
        ));
    }
    Ok(())
}

async fn admin(state: &AppState, user: &User, key: &str) -> Result<Repository> {
    if user.actor_kind == ActorKind::Ai {
        return Err(ApiError::forbidden("AI tokens cannot manage automations"));
    }
    authorized(&state.pool, user, key, Access::Manage).await
}

async fn load<'a>(conn: impl PgExecutor<'a>, repo: i64, id: i64) -> Result<Automation> {
    sqlx::query_as("SELECT * FROM fullrepo_automations WHERE repository_id=$1 AND id=$2")
        .bind(repo)
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| ApiError::new(404, "automation_not_found", "Automation not found"))
}

impl Automation {
    fn from_template(template: &Template, repo: i64, user_id: i64, at: NaiveDateTime) -> Self {
        Self {
            id: 0,
            repository_id: repo,
            name: template.name.into(),
            kind: template.kind.into(),
            trigger_type: template.trigger_type.into(),
            schedule: template.schedule.map(str::to_owned),
            timezone: "UTC".into(),
            events: template.events.iter().map(|s| (*s).into()).collect(),
            branch_filter: None,
            path_filter: None,
            instructions: template.instructions.into(),
            enabled: true,
            next_run_at: None,
            last_run_at: None,
            skipped_runs: 0,
            last_run_status: None,
            created_by: Some(user_id),
            created_at: at,
            updated_at: at,
        }
    }

    async fn apply(
        &mut self,
        conn: &mut PgConnection,
        edit: Edit,
        at: NaiveDateTime,
    ) -> Result<()> {
        let zone_changed = edit
            .timezone
            .as_ref()
            .is_some_and(|zone| zone != &self.timezone);
        let recalculate = self.next_run_at.is_none()
            || edit
                .schedule
                .as_ref()
                .is_some_and(|schedule| schedule != &self.schedule)
            || zone_changed;
        if let Some(name) = edit.name {
            self.name = name.trim().into();
        }
        if let Some(schedule) = edit.schedule {
            self.schedule = schedule;
        }
        if let Some(timezone) = edit.timezone {
            self.timezone = timezone;
        }
        if let Some(events) = edit.events {
            self.events = events;
        }
        if let Some(branch) = edit.branch_filter {
            self.branch_filter = branch;
        }
        if let Some(path) = edit.path_filter {
            self.path_filter = path;
        }
        if let Some(instructions) = edit.instructions {
            self.instructions = instructions;
        }
        if let Some(enabled) = edit.enabled {
            self.enabled = enabled;
        }

        validate_text("name", &self.name, 1, 200)?;
        if self.instructions.trim().is_empty() {
            return Err(invalid("instructions", "Instructions are required"));
        }
        validate_text("instructions", &self.instructions, 1, 20000)?;
        validate_text("timezone", &self.timezone, 1, 64)?;
        if self.id == 0 || zone_changed {
            cron::validate_zone(conn, &self.timezone).await?;
        }
        for (field, filter, max) in [
            ("branchFilter", self.branch_filter.as_deref(), 255),
            ("pathFilter", self.path_filter.as_deref(), 1024),
        ] {
            if let Some(filter) = filter {
                validate_text(field, filter, 1, max)?;
                rules::validate_glob_with_limit(filter, max)
                    .map_err(|message| invalid(field, &message))?;
            }
        }
        if self
            .events
            .iter()
            .any(|event| !EVENTS.contains(&event.as_str()))
        {
            return Err(invalid("events", "Use pull.opened, pull.updated, or push"));
        }
        self.events.sort_unstable();
        self.events.dedup();
        match self.trigger_type.as_str() {
            "schedule" => {
                if !self.events.is_empty() {
                    return Err(invalid(
                        "events",
                        "Schedule triggers cannot subscribe to events",
                    ));
                }
                let schedule = self
                    .schedule
                    .as_deref()
                    .ok_or_else(|| invalid("schedule", "Schedule is required"))?;
                validate_text("schedule", schedule, 1, 100)?;
                let cron = cron::Cron::parse(schedule)?;
                if recalculate {
                    let next = cron.next(conn, &self.timezone, at).await?;
                    self.next_run_at = self.enabled.then_some(next);
                } else if !self.enabled {
                    self.next_run_at = None;
                }
            }
            "event" => {
                if self.events.is_empty() {
                    return Err(invalid("events", "Select at least one event"));
                }
                if self.schedule.is_some() {
                    return Err(invalid("schedule", "Event triggers cannot have a schedule"));
                }
            }
            _ => return Err(invalid("triggerType", "Use schedule or event")),
        }
        self.updated_at = at;
        Ok(())
    }
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let rows = sqlx::query_as::<_, Automation>(
        "SELECT a.*, (SELECT r.status FROM fullrepo_automation_runs r WHERE r.automation_id=a.id
                      ORDER BY r.id DESC LIMIT 1) AS last_run_status
         FROM fullrepo_automations a WHERE a.repository_id=$1 ORDER BY a.id",
    )
    .bind(repo.id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(json!({"automations":rows})))
}

async fn templates(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    authorized(&state.pool, &user, &key, Access::Read).await?;
    Ok(Json(json!({"templates":TEMPLATES})))
}

async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Automation>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    Ok(Json(load(&state.pool, repo.id, id).await?))
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(edit): Input<Edit>,
) -> Result<(StatusCode, Json<Automation>)> {
    let repo = admin(&state, &user, &key).await?;
    let template = TEMPLATES
        .iter()
        .find(|template| Some(template.kind) == edit.kind.as_deref())
        .ok_or_else(|| invalid("kind", "Expected an automation kind"))?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM fullrepo_automations WHERE repository_id=$1")
            .bind(repo.id)
            .fetch_one(&mut *tx)
            .await?;
    if count >= 20 {
        return Err(invalid(
            "automations",
            "Maximum of 20 automations per repository",
        ));
    }
    let at = now();
    let mut automation = Automation::from_template(template, repo.id, user.user_id, at);
    if let Some(trigger) = &edit.trigger_type {
        if trigger != &automation.trigger_type {
            automation.trigger_type.clone_from(trigger);
            automation.events.clear();
            automation.schedule = None;
        }
    }
    automation.apply(&mut tx, edit, at).await?;
    let automation: Automation = sqlx::query_as(
        "INSERT INTO fullrepo_automations (repository_id,name,kind,trigger_type,schedule,timezone,
         events,branch_filter,path_filter,instructions,enabled,next_run_at,created_by,created_at,updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$14) RETURNING *",
    )
    .bind(repo.id).bind(automation.name).bind(automation.kind).bind(automation.trigger_type)
    .bind(automation.schedule).bind(automation.timezone).bind(automation.events).bind(automation.branch_filter)
    .bind(automation.path_filter).bind(automation.instructions).bind(automation.enabled).bind(automation.next_run_at)
    .bind(user.user_id).bind(at).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    audit_change(
        &state,
        &user,
        repo.id,
        "automation.create",
        automation.id,
        None,
    )
    .await;
    Ok((StatusCode::CREATED, Json(automation)))
}

async fn update(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(edit): Input<Edit>,
) -> Result<Json<Automation>> {
    let repo = admin(&state, &user, &key).await?;
    if edit.kind.is_some() {
        return Err(invalid("kind", "Kind cannot be changed"));
    }
    if edit.trigger_type.is_some() {
        return Err(invalid("triggerType", "Trigger type cannot be changed"));
    }
    let mut tx = state.pool.begin().await?;
    let mut automation: Automation = sqlx::query_as(
        "SELECT * FROM fullrepo_automations WHERE repository_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(repo.id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::new(404, "automation_not_found", "Automation not found"))?;
    automation.apply(&mut tx, edit, now()).await?;
    sqlx::query(
        "UPDATE fullrepo_automations SET name=$2,schedule=$3,timezone=$4,events=$5,branch_filter=$6,
         path_filter=$7,instructions=$8,enabled=$9,next_run_at=$10,updated_at=$11 WHERE id=$1",
    )
    .bind(id).bind(&automation.name).bind(&automation.schedule).bind(&automation.timezone)
    .bind(&automation.events).bind(&automation.branch_filter).bind(&automation.path_filter)
    .bind(&automation.instructions).bind(automation.enabled).bind(automation.next_run_at).bind(automation.updated_at)
    .execute(&mut *tx).await?;
    tx.commit().await?;
    audit_change(&state, &user, repo.id, "automation.update", id, None).await;
    Ok(Json(automation))
}

async fn audit_change(
    state: &AppState,
    user: &User,
    repo: i64,
    action: &'static str,
    automation_id: i64,
    run: Option<&queue::Run>,
) {
    let details = run.map_or_else(
        || json!({"automationId":automation_id}),
        |run| json!({"automationId":automation_id,"runId":run.id,"status":run.status}),
    );
    audit::allowed(
        &state.pool,
        user,
        Some(repo),
        action,
        &run.map_or(automation_id, |run| run.id).to_string(),
        details,
    )
    .await;
}
