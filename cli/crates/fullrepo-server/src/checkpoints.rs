//! S5 development checkpoints: the handoff state of one task, so that another AI client, or the same
//! one later, continues the work without the old conversation (docs/AI-CODING-S5-REPORT.md).
//!
//! A checkpoint is private to its user, immutable and numbered per (repository, user, taskRef).
//! `verified` is taken by the server: branch and head, the workspace with its device and changed
//! files (hashes, not contents), executions as the runner gateway knows them. `summary` is what the
//! AI wrote: bounded fields with a fixed purpose, refused when they look like a secret. Reading one
//! compares it with the repository, the workspace and the executions as they are now
//! (`freshness`): a checkpoint is the point to compare with, never the current state.
//!
//! Nothing here changes a workspace or starts a command: no reset, no stash, no retry.

use crate::{
    api_date, audit,
    auth::{now, User},
    branches,
    commits::Graph,
    error::{ApiError, Input, Params, Result},
    repositories::{authorized, Access, Repository},
    runners, AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use chrono::{Duration, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::{BTreeMap, HashSet};

const RETENTION_DAYS: i64 = 90;
/// Items of one summary list.
const MAX_ITEMS: usize = 30;
const MAX_ITEM_CHARS: usize = 1000;
const MAX_OBJECTIVE_CHARS: usize = 4000;
const MAX_SUMMARY_BYTES: usize = 64 * 1024;
const MAX_EXECUTIONS: usize = 20;
const MAX_COMMITS: usize = 20;
const MAX_DIFFERENCES: usize = 100;

/// Creates the checkpoint table (idempotent).
pub async fn prepare(pool: &PgPool) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(12100315)")
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("checkpoints/schema.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/checkpoints", get(list).post(save))
        .route("/api/repositories/{key}/checkpoints/{task_ref}", get(read))
}

// ------------------------------------------------------------------ input

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Save {
    task_ref: Option<String>,
    /// The version this one continues: 0 for the first.
    expected_version: Option<i32>,
    branch: Option<String>,
    workspace_id: Option<String>,
    #[serde(default)]
    execution_ids: Vec<String>,
    /// The `changes.hash` the client last saw: refused if the workspace changed since.
    expected_changes_hash: Option<String>,
    summary: Summary,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Summary {
    objective: String,
    #[serde(default)]
    acceptance_criteria: Vec<String>,
    #[serde(default)]
    completed: Vec<String>,
    #[serde(default)]
    remaining: Vec<String>,
    #[serde(default)]
    decisions: Vec<Decision>,
    #[serde(default)]
    blockers: Vec<String>,
    #[serde(default)]
    evidence: Vec<Evidence>,
    next_action: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    decision: String,
    reason: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    label: String,
    /// A commit, pull request, finding, doc, execution or workspace path: a reference, not content.
    #[serde(rename = "ref")]
    reference: String,
}

fn check_text(field: &str, text: &str, max: usize, required: bool) -> Result<()> {
    if required && text.trim().is_empty() {
        return Err(ApiError::validation(field, "Required"));
    }
    if text.chars().count() > max {
        return Err(ApiError::validation(
            field,
            &format!("Use at most {max} characters; refer to docs, commits or files instead of copying them"),
        ));
    }
    if text
        .chars()
        .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
    {
        return Err(ApiError::validation(
            field,
            "Control characters are not allowed",
        ));
    }
    if crate::rules::builtin_secrets()
        .iter()
        .any(|pattern| pattern.is_match(text))
    {
        return Err(ApiError::new(
            422,
            "secret_in_checkpoint",
            format!("{field} looks like a secret (key, token or password): leave it out of the checkpoint"),
        ));
    }
    Ok(())
}

impl Summary {
    fn check(&self) -> Result<()> {
        check_text(
            "summary.objective",
            &self.objective,
            MAX_OBJECTIVE_CHARS,
            true,
        )?;
        check_text(
            "summary.nextAction",
            &self.next_action,
            MAX_ITEM_CHARS,
            true,
        )?;
        let lists: [(&str, Vec<&str>); 4] = [
            (
                "acceptanceCriteria",
                self.acceptance_criteria
                    .iter()
                    .map(String::as_str)
                    .collect(),
            ),
            (
                "completed",
                self.completed.iter().map(String::as_str).collect(),
            ),
            (
                "remaining",
                self.remaining.iter().map(String::as_str).collect(),
            ),
            (
                "blockers",
                self.blockers.iter().map(String::as_str).collect(),
            ),
        ];
        for (name, items) in lists {
            check_count(name, items.len())?;
            for (index, item) in items.iter().enumerate() {
                check_text(
                    &format!("summary.{name}[{index}]"),
                    item,
                    MAX_ITEM_CHARS,
                    true,
                )?;
            }
        }
        check_count("decisions", self.decisions.len())?;
        for (index, decision) in self.decisions.iter().enumerate() {
            check_text(
                &format!("summary.decisions[{index}].decision"),
                &decision.decision,
                MAX_ITEM_CHARS,
                true,
            )?;
            check_text(
                &format!("summary.decisions[{index}].reason"),
                &decision.reason,
                MAX_ITEM_CHARS,
                true,
            )?;
        }
        check_count("evidence", self.evidence.len())?;
        for (index, evidence) in self.evidence.iter().enumerate() {
            check_text(
                &format!("summary.evidence[{index}].label"),
                &evidence.label,
                200,
                true,
            )?;
            check_text(
                &format!("summary.evidence[{index}].ref"),
                &evidence.reference,
                500,
                true,
            )?;
        }
        if serde_json::to_vec(self).map_or(0, |bytes| bytes.len()) > MAX_SUMMARY_BYTES {
            return Err(ApiError::validation(
                "summary",
                "Keep the summary under 64 KiB: list references, not contents",
            ));
        }
        Ok(())
    }
}

fn check_count(name: &str, count: usize) -> Result<()> {
    if count > MAX_ITEMS {
        return Err(ApiError::validation(
            &format!("summary.{name}"),
            &format!("Use at most {MAX_ITEMS} items"),
        ));
    }
    Ok(())
}

/// The task of a task token, if it has one; naming another is answered like a missing checkpoint.
async fn bound_task(state: &AppState, user: &User, given: Option<&str>) -> Result<Option<String>> {
    let (Some(_), Some(token)) = (user.task_repository_id, user.token_id) else {
        return Ok(None);
    };
    let bound: Option<String> =
        sqlx::query_scalar("SELECT task_ref FROM fullrepo_user_tokens WHERE id=$1")
            .bind(token)
            .fetch_one(&state.pool)
            .await?;
    if bound
        .as_deref()
        .is_some_and(|bound| given.is_some_and(|given| given != bound))
    {
        return Err(not_found());
    }
    Ok(bound)
}

/// The task a request is about. A task token has its own and may name no other.
async fn task_of(state: &AppState, user: &User, given: Option<&str>) -> Result<String> {
    if let Some(bound) = bound_task(state, user, given).await? {
        return Ok(bound);
    }
    let task_ref = given.ok_or_else(|| {
        ApiError::validation(
            "taskRef",
            "Required: the reference of the task, such as an issue key",
        )
    })?;
    if !crate::task_tokens::valid_task_ref(task_ref) {
        return Err(ApiError::validation(
            "taskRef",
            "Use up to 100 letters, digits, '.', '_' or '-'",
        ));
    }
    Ok(task_ref.to_owned())
}

fn not_found() -> ApiError {
    ApiError::new(404, "checkpoint_not_found", "Checkpoint not found")
}

fn runners_off() -> ApiError {
    ApiError::new(
        400,
        "runners_disabled",
        "Workspaces and executions are not enabled on this server",
    )
}

// ------------------------------------------------------------------ rows

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    task_ref: String,
    version: i32,
    branch: Option<String>,
    head_commit: Option<String>,
    workspace_id: Option<String>,
    verified: Value,
    summary: Value,
    token_id: Option<i64>,
    actor_kind: String,
    agent: Option<String>,
    created_at: NaiveDateTime,
    expires_at: NaiveDateTime,
}

/// Who stands behind which part of a checkpoint, in every answer.
const PROVENANCE: &str = "verified: recorded by the server at save time. summary: written by the AI client; the server checked only its size and secrets, not its truth. freshness: computed by the server now.";

const COLUMNS: &str =
    "id,task_ref,version,branch,head_commit,workspace_id,verified,summary,token_id,
    actor_kind,agent,created_at,expires_at";

impl Row {
    fn author(&self) -> Value {
        json!({"actorKind":self.actor_kind,"agent":self.agent,"tokenId":self.token_id})
    }

    fn json(&self) -> Value {
        json!({"id":self.id,"taskRef":self.task_ref,"version":self.version,
            "previousVersion":(self.version > 1).then_some(self.version - 1),
            "createdAt":api_date::format(self.created_at),"expiresAt":api_date::format(self.expires_at),
            "author":self.author(),
            "provenance":PROVENANCE,
            "verified":self.verified,
            // Written by an AI client; the server checked only its size and secrets.
            "summary":self.summary})
    }

    fn brief(&self) -> Value {
        let summary = &self.summary;
        let next: String = summary["nextAction"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect();
        json!({"id":self.id,"taskRef":self.task_ref,"version":self.version,
            "createdAt":api_date::format(self.created_at),"author":self.author(),
            "branch":self.branch,"headCommit":self.head_commit,"workspaceId":self.workspace_id,
            "changedFiles":self.verified["workspace"]["changes"]["count"],
            "executions":self.verified["executions"].as_array().map_or(0, Vec::len),
            // From the AI-written summary.
            "summary":{"remaining":summary["remaining"].as_array().map_or(0, Vec::len),
                "nextAction":next}})
    }
}

// ------------------------------------------------------------------ save

async fn save(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Save>,
) -> Result<(StatusCode, Json<Value>)> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let task_ref = task_of(&state, &user, input.task_ref.as_deref()).await?;
    let expected = input.expected_version.ok_or_else(|| {
        ApiError::validation(
            "expectedVersion",
            "Required: the latest version you read (0 for the first checkpoint of the task)",
        )
    })?;
    if expected < 0 {
        return Err(ApiError::validation("expectedVersion", "Use 0 or more"));
    }
    input.summary.check()?;
    let mut ids: Vec<String> = Vec::new();
    for id in input.execution_ids {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.len() > MAX_EXECUTIONS {
        return Err(ApiError::validation(
            "executionIds",
            &format!("Use at most {MAX_EXECUTIONS}"),
        ));
    }
    let enabled = state.config.fullrepo.runners.enabled;
    if (input.workspace_id.is_some() || !ids.is_empty()) && !enabled {
        return Err(runners_off());
    }

    // What is true now, taken by the server.
    let workspace = match &input.workspace_id {
        Some(id) => Some(runners::handoff_workspace(&state, &repo, &user, id).await?),
        None => None,
    };
    if let Some(expected) = &input.expected_changes_hash {
        let current = workspace
            .as_ref()
            .and_then(|workspace| workspace["changes"]["hash"].as_str());
        if current != Some(expected.as_str()) {
            return Err(ApiError::new(
                409,
                "workspace_changed",
                "The workspace changed since you last looked (or cannot be read now): look at get_workspace_changes before saving",
            )
            .with_extra(json!({"currentChangesHash":current})));
        }
    }
    if let Some(running) = workspace
        .as_ref()
        .and_then(|workspace| workspace["runningExecution"].as_str())
    {
        if !ids.iter().any(|id| id == running) {
            ids.push(running.to_owned());
        }
    }
    let executions = if ids.is_empty() {
        Vec::new()
    } else {
        runners::handoff_executions(&state, &repo, &user, &ids, None).await?
    };

    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(12100315, hashtext($1))")
        .bind(format!("{}:{}:{task_ref}", repo.id, user.user_id))
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM fullrepo_checkpoints WHERE user_id=$1 AND expires_at<$2")
        .bind(user.user_id)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    let latest: Option<Row> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM fullrepo_checkpoints
         WHERE repository_id=$1 AND user_id=$2 AND task_ref=$3 ORDER BY version DESC LIMIT 1"
    ))
    .bind(repo.id)
    .bind(user.user_id)
    .bind(&task_ref)
    .fetch_optional(&mut *tx)
    .await?;
    let latest_version = latest.as_ref().map_or(0, |row| row.version);
    if latest_version != expected {
        let message = match &latest {
            Some(row) => format!(
                "Version {} of {task_ref} is the latest (saved {} by {}): read it with get_checkpoint, then save with expectedVersion {}",
                row.version,
                api_date::format(row.created_at),
                row.agent.as_deref().unwrap_or(&row.actor_kind),
                row.version
            ),
            None => format!("{task_ref} has no checkpoint yet: save with expectedVersion 0"),
        };
        return Err(ApiError::new(409, "checkpoint_conflict", message)
            .with_extra(json!({"currentVersion":latest_version})));
    }

    // The branch: named, the workspace's, the task token's, or the one the task used before.
    let branch = input
        .branch
        .clone()
        .or_else(|| {
            workspace
                .as_ref()
                .and_then(|workspace| workspace["source"]["branch"].as_str().map(str::to_owned))
        })
        .or_else(|| user.task_branch.clone())
        .or_else(|| latest.as_ref().and_then(|row| row.branch.clone()));
    if let Some(name) = &branch {
        crate::browse::branch_name(name)?;
    }
    let head = match &branch {
        Some(name) => branches::read(&mut *tx, repo.id, name)
            .await?
            .and_then(|row| row.head_commit_id),
        None => None,
    };
    let default_head = branches::read(&mut *tx, repo.id, &repo.default_branch)
        .await?
        .and_then(|row| row.head_commit_id);
    let verified = json!({
        "repository":{"key":repo.key,"defaultBranch":repo.default_branch,"defaultHead":default_head},
        "branch":branch.as_ref().map(|name| json!({"name":name,"head":head})),
        "workspace":workspace,
        "executions":executions,
    });
    let created = now();
    let row: Row = sqlx::query_as(&format!(
        "INSERT INTO fullrepo_checkpoints
         (id,repository_id,user_id,task_ref,version,branch,head_commit,workspace_id,verified,summary,
          token_id,actor_kind,agent,created_at,expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) RETURNING {COLUMNS}"
    ))
    .bind(runners::new_id("ckp"))
    .bind(repo.id)
    .bind(user.user_id)
    .bind(&task_ref)
    .bind(expected + 1)
    .bind(&branch)
    .bind(&head)
    .bind(&input.workspace_id)
    .bind(&verified)
    .bind(serde_json::to_value(&input.summary).map_err(ApiError::internal)?)
    .bind(user.token_id)
    .bind(user.actor_kind.as_str())
    .bind(&user.agent)
    .bind(created)
    .bind(created + Duration::days(RETENTION_DAYS))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "checkpoint.save",
        &row.id,
        json!({"checkpointId":row.id,"taskRef":row.task_ref,"version":row.version,
            "workspaceId":row.workspace_id}),
    )
    .await;
    Ok((StatusCode::CREATED, Json(row.json())))
}

// ------------------------------------------------------------------ history

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    task_ref: Option<String>,
    before: Option<i32>,
    limit: Option<i64>,
}

/// With taskRef: its versions, newest first. Without: the latest checkpoint of each task.
async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<ListQuery>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let limit = query.limit.unwrap_or(20);
    if !(1..=50).contains(&limit) {
        return Err(ApiError::validation("limit", "Use 1 to 50"));
    }
    let bound = bound_task(&state, &user, query.task_ref.as_deref()).await?;
    let task_ref = bound.or(query.task_ref);
    let rows: Vec<Row> = match &task_ref {
        Some(task_ref) => {
            sqlx::query_as(&format!(
                "SELECT {COLUMNS} FROM fullrepo_checkpoints
                 WHERE repository_id=$1 AND user_id=$2 AND task_ref=$3 AND expires_at>$4
                   AND ($5::integer IS NULL OR version<$5)
                 ORDER BY version DESC LIMIT $6"
            ))
            .bind(repo.id)
            .bind(user.user_id)
            .bind(task_ref)
            .bind(now())
            .bind(query.before)
            .bind(limit + 1)
            .fetch_all(&state.pool)
            .await?
        }
        None => {
            sqlx::query_as(&format!(
                "SELECT * FROM (SELECT DISTINCT ON (task_ref) {COLUMNS} FROM fullrepo_checkpoints
                     WHERE repository_id=$1 AND user_id=$2 AND expires_at>$3
                     ORDER BY task_ref,version DESC) latest
                 ORDER BY created_at DESC LIMIT $4"
            ))
            .bind(repo.id)
            .bind(user.user_id)
            .bind(now())
            .bind(limit + 1)
            .fetch_all(&state.pool)
            .await?
        }
    };
    let more = rows.len() > limit as usize;
    let rows = &rows[..rows.len().min(limit as usize)];
    let next_before = (more && task_ref.is_some())
        .then(|| rows.last().map(|row| row.version))
        .flatten();
    Ok(Json(json!({"taskRef":task_ref,
        "provenance":PROVENANCE,
        "checkpoints":rows.iter().map(Row::brief).collect::<Vec<_>>(),
        "nextBefore":next_before,"more":more})))
}

// ------------------------------------------------------------------ read and freshness

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadQuery {
    version: Option<i32>,
    /// Compare with this workspace instead of the checkpoint's (a new session after the old ended).
    workspace_id: Option<String>,
}

async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, task_ref)): Path<(String, String)>,
    Params(query): Params<ReadQuery>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let task_ref = task_of(&state, &user, Some(&task_ref)).await?;
    let row: Row = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM fullrepo_checkpoints
         WHERE repository_id=$1 AND user_id=$2 AND task_ref=$3 AND expires_at>$4
           AND ($5::integer IS NULL OR version=$5)
         ORDER BY version DESC LIMIT 1"
    ))
    .bind(repo.id)
    .bind(user.user_id)
    .bind(&task_ref)
    .bind(now())
    .bind(query.version)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(not_found)?;
    let latest: (i32, Option<String>, String) = sqlx::query_as(
        "SELECT version,agent,actor_kind FROM fullrepo_checkpoints
         WHERE repository_id=$1 AND user_id=$2 AND task_ref=$3 ORDER BY version DESC LIMIT 1",
    )
    .bind(repo.id)
    .bind(user.user_id)
    .bind(&task_ref)
    .fetch_one(&state.pool)
    .await?;
    if query.workspace_id.is_some() && !state.config.fullrepo.runners.enabled {
        return Err(runners_off());
    }
    let freshness = freshness(&state, &repo, &user, &row, latest, query.workspace_id).await?;
    let mut value = row.json();
    value["freshness"] = freshness;
    Ok(Json(value))
}

/// The checkpoint against the repository, workspace and executions now.
async fn freshness(
    state: &AppState,
    repo: &Repository,
    user: &User,
    row: &Row,
    (latest, latest_agent, latest_kind): (i32, Option<String>, String),
    other_workspace: Option<String>,
) -> Result<Value> {
    let mut warnings: Vec<String> = Vec::new();
    let mut changed = false;
    let mut unknown = false;
    if latest > row.version {
        changed = true;
        warnings.push(format!(
            "Version {latest} (by {}) is newer than this one: continue from it unless you are recovering this version",
            latest_agent.as_deref().unwrap_or(&latest_kind)
        ));
    }

    // Branch and default branch.
    let mut conn = state.pool.acquire().await?;
    let branch = match &row.branch {
        Some(name) => {
            let current = branches::read(&mut *conn, repo.id, name).await?;
            let exists = current.is_some();
            let current = current.and_then(|row| row.head_commit_id);
            let (status, since) = match (&row.head_commit, &current) {
                (Some(old), Some(new)) if old == new => ("same", Vec::new()),
                (old, Some(new)) => {
                    let graph = Graph::load(&mut conn, repo.id).await?;
                    let after = graph.ancestors([new.as_str()]);
                    let before = match old {
                        Some(old) => graph.ancestors([old.as_str()]),
                        None => HashSet::new(),
                    };
                    let status = match old {
                        None => "created",
                        Some(old) if after.contains(old.as_str()) => "advanced",
                        Some(_) => "diverged",
                    };
                    let ids: Vec<String> = after
                        .difference(&before)
                        .map(|id| (*id).to_owned())
                        .collect();
                    (status, ids)
                }
                (Some(_), None) if !exists => ("deleted", Vec::new()),
                (Some(_), None) => ("diverged", Vec::new()),
                (None, None) => ("same", Vec::new()),
            };
            if status != "same" {
                changed = true;
                warnings.push(match status {
                    "advanced" => format!("{name} has {} commit(s) after the checkpoint: read them before continuing", since.len()),
                    "created" => format!("{name} has commits now that it did not have at the checkpoint"),
                    "deleted" => format!("{name} no longer exists"),
                    _ => format!("{name} was rewritten or reset: the checkpoint's head is no longer in its history"),
                });
            }
            let commits: Vec<(String, Option<String>, Option<String>, NaiveDateTime)> =
                sqlx::query_as(
                    "SELECT commit_id,message,author_uid,created_at FROM fullrepo_commits
                     WHERE repository_id=$1 AND commit_id=ANY($2) ORDER BY created_at DESC LIMIT $3",
                )
                .bind(repo.id)
                .bind(&since)
                .bind(MAX_COMMITS as i64)
                .fetch_all(&mut *conn)
                .await?;
            json!({"name":name,"checkpointHead":row.head_commit,"currentHead":current,
                "status":status,"commitsSince":since.len(),
                "commits":commits.into_iter().map(|(id, message, author, at)| json!({"id":id,
                    "message":message.unwrap_or_default().lines().next().unwrap_or_default().chars().take(200).collect::<String>(),
                    "authorUid":author,"createdAt":api_date::format(at)})).collect::<Vec<_>>()})
        }
        None => Value::Null,
    };
    let default_head = branches::read(&mut *conn, repo.id, &repo.default_branch)
        .await?
        .and_then(|row| row.head_commit_id);
    drop(conn);
    let checkpoint_default = row.verified["repository"]["defaultHead"].as_str();
    let default_branch = json!({"name":repo.default_branch,"checkpointHead":checkpoint_default,
        "currentHead":default_head,"moved":checkpoint_default != default_head.as_deref()});

    // Workspace: the same changed files (by hash) as at the checkpoint?
    let workspace_id = other_workspace.clone().or_else(|| row.workspace_id.clone());
    let workspace = match &workspace_id {
        None => Value::Null,
        Some(_) if !state.config.fullrepo.runners.enabled => {
            unknown = true;
            json!({"id":workspace_id,"changes":"unknown","reason":"workspaces are not enabled on this server"})
        }
        Some(id) => match runners::handoff_workspace(state, repo, user, id).await {
            Ok(now) => {
                let (mut status, differences, mut reason) =
                    compare_changes(&row.verified["workspace"]["changes"], &now["changes"]);
                // Changes are relative to a workspace's base commit: equal lists over different
                // bases are not the same files.
                let base_before = &row.verified["workspace"]["source"]["commit"];
                let base_changed =
                    !row.verified["workspace"].is_null() && base_before != &now["source"]["commit"];
                if base_changed && status == "same" {
                    status = "changed";
                    reason = Some(format!(
                        "the workspace starts from commit {} instead of {}: compare the files themselves",
                        now["source"]["commit"], base_before
                    ));
                }
                match status {
                    "same" => {}
                    "changed" => {
                        changed = true;
                        warnings.push(match &reason {
                            Some(reason) if differences.is_empty() => format!(
                                "The workspace's uncommitted changes cannot be matched with the checkpoint: {reason}"
                            ),
                            _ => format!(
                                "The workspace's uncommitted changes differ from the checkpoint ({} path(s)): keep them, read them with get_workspace_changes",
                                differences.len()
                            ),
                        });
                    }
                    _ => {
                        unknown = true;
                        warnings.push(format!(
                            "The workspace's changes cannot be compared now: {}",
                            reason.as_deref().unwrap_or("unknown")
                        ));
                    }
                }
                json!({"id":id,"compared":if other_workspace.is_some() {"other"} else {"checkpoint"},
                    "status":now["status"],"device":now["device"],"source":now["source"],
                    "expiresAt":now["expiresAt"],"changes":status,"reason":reason,
                    "baseCommitChanged":base_changed,
                    "checkpointChangesHash":row.verified["workspace"]["changes"]["hash"],
                    "currentChangesHash":now["changes"]["hash"],
                    "differences":differences})
            }
            Err(error) if error.code() == "workspace_not_found" => {
                unknown = true;
                warnings.push(
                    "The checkpoint's workspace is not reachable with this credential".into(),
                );
                json!({"id":id,"changes":"unknown","reason":"workspace not found"})
            }
            Err(error) => return Err(error),
        },
    };

    // Executions: as the runner gateway knows them now, and those started after the checkpoint.
    let mut executions = Vec::new();
    if !state.config.fullrepo.runners.enabled
        && row.verified["executions"]
            .as_array()
            .is_some_and(|list| !list.is_empty())
    {
        unknown = true;
        warnings.push(
            "Executions cannot be checked: workspaces are not enabled on this server now".into(),
        );
    }
    if state.config.fullrepo.runners.enabled {
        for before in row.verified["executions"].as_array().into_iter().flatten() {
            let Some(id) = before["id"].as_str() else {
                continue;
            };
            let now = match runners::handoff_executions(state, repo, user, &[id.to_owned()], None)
                .await
            {
                Ok(mut found) => found.remove(0),
                Err(error) if error.code() == "execution_not_found" => {
                    json!({"id":id,"status":"not_found"})
                }
                Err(error) => return Err(error),
            };
            if now["status"] != before["status"] {
                changed = true;
            }
            executions.push(execution_view(&now, Some(&before["status"]), &mut warnings));
        }
        if let Some(workspace) = &workspace_id {
            let later = runners::handoff_executions(
                state,
                repo,
                user,
                &[],
                Some((workspace.as_str(), row.created_at)),
            )
            .await?;
            for now in later {
                changed = true;
                if now["status"] == "running" {
                    warnings.push(format!(
                        "{} started after the checkpoint and is still running: another client may be working in this workspace",
                        now["id"].as_str().unwrap_or_default()
                    ));
                }
                executions.push(execution_view(&now, None, &mut warnings));
            }
        }
    }

    let verdict = if changed {
        "changed"
    } else if unknown {
        "unknown"
    } else {
        "current"
    };
    let mut guidance = vec![
        "A checkpoint is where the work was, not where it is: trust the repository, workspace and executions as reported here.".to_owned(),
        "Never reset, stash, overwrite or discard uncommitted changes to match a checkpoint, and never repeat a lost or interrupted command automatically.".to_owned(),
    ];
    if verdict != "current" {
        guidance.push(
            "Read what changed (compare, get_changes_since, get_workspace_changes, get_execution) before continuing."
                .to_owned(),
        );
    }
    guidance.push(format!(
        "After your next milestone, save_checkpoint with expectedVersion {latest}."
    ));
    Ok(
        json!({"verdict":verdict,"checkedAt":api_date::format(now()),"latestVersion":latest,
        "superseded":latest > row.version,"branch":branch,"defaultBranch":default_branch,
        "workspace":workspace,"executions":executions,"warnings":warnings,"guidance":guidance}),
    )
}

/// An execution now, with what the next client should do about it.
fn execution_view(now: &Value, before: Option<&Value>, warnings: &mut Vec<String>) -> Value {
    let id = now["id"].as_str().unwrap_or_default();
    let status = now["status"].as_str().unwrap_or_default();
    let online = now["runnerOnline"] == true;
    let advice = match status {
        "running" if online => "Still running: follow it with get_execution or get_execution_logs; do not start it again.".to_owned(),
        "running" => "Running, but the device is offline: its outcome is settled when the device reconnects or its lease ends. Do not start it again.".to_owned(),
        "lost" | "interrupted" => {
            warnings.push(format!(
                "{id} was {status}: its effect is unknown and it was not repeated"
            ));
            format!("{}: never repeated automatically. Check its output and the files before deciding whether to run it again.",
                if status == "lost" { "Lost (the device disappeared)" } else { "Interrupted (the agent stopped)" })
        }
        "completed" => format!("Completed with exit code {}.", now["exitCode"]),
        "not_found" => "Not reachable with this credential, or removed by retention.".to_owned(),
        other => format!("Ended: {other}."),
    };
    let mut value = now.clone();
    value["checkpointStatus"] = before.cloned().unwrap_or(Value::Null);
    value["startedAfterCheckpoint"] = json!(before.is_none());
    value["advice"] = json!(advice);
    value
}

/// Compares two `changes` records of a workspace by their hashes and file lists.
fn compare_changes(before: &Value, now: &Value) -> (&'static str, Vec<Value>, Option<String>) {
    if now["state"] != "captured" {
        return (
            "unknown",
            Vec::new(),
            now["reason"].as_str().map(str::to_owned),
        );
    }
    if before["state"] != "captured" {
        return (
            "unknown",
            Vec::new(),
            Some("the checkpoint could not read the workspace's changes".into()),
        );
    }
    if before["hash"] == now["hash"] {
        return ("same", Vec::new(), None);
    }
    let files = |value: &Value| -> BTreeMap<String, (Value, Value)> {
        value["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| {
                Some((
                    file["path"].as_str()?.to_owned(),
                    (file["status"].clone(), file["hash"].clone()),
                ))
            })
            .collect()
    };
    let (old, new) = (files(before), files(now));
    let paths: std::collections::BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut differences = Vec::new();
    for path in paths {
        let (a, b) = (old.get(path), new.get(path));
        if a == b {
            continue;
        }
        if differences.len() == MAX_DIFFERENCES {
            break;
        }
        let side = |entry: Option<&(Value, Value)>| {
            entry.map_or(
                json!({"status":"unchanged"}),
                |(status, hash)| json!({"status":status,"hash":hash}),
            )
        };
        differences.push(json!({"path":path,"atCheckpoint":side(a),"now":side(b)}));
    }
    let reason = (before["truncated"] == true || now["truncated"] == true)
        .then(|| "more files changed than a checkpoint lists: differences are partial".to_owned());
    ("changed", differences, reason)
}

/// The caller's latest checkpoint of a task, for the task view.
pub(crate) async fn latest_for_task(
    pool: &PgPool,
    repo: i64,
    user: i64,
    task_ref: &str,
) -> Result<Value> {
    let found: Option<(String, i32, NaiveDateTime)> = sqlx::query_as(
        "SELECT id,version,created_at FROM fullrepo_checkpoints
         WHERE repository_id=$1 AND user_id=$2 AND task_ref=$3 AND expires_at>$4
         ORDER BY version DESC LIMIT 1",
    )
    .bind(repo)
    .bind(user)
    .bind(task_ref)
    .bind(now())
    .fetch_optional(pool)
    .await?;
    Ok(found.map_or(
        Value::Null,
        |(id, version, at)| json!({"id":id,"version":version,"createdAt":api_date::format(at)}),
    ))
}
