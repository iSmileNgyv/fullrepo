//! Findings: concrete issues reported by humans and AI agents, deduplicated by a server-computed
//! fingerprint. Storage is simple (append-only history); trust is enforced here: reporter identity
//! comes from the authenticated user, and an AI actor can never close a blocking finding.
use crate::{
    api_date, audit,
    auth::{now, ActorKind, User},
    browse::{branch_tip, load_commit, path_name, resolve_ref},
    error::{ApiError, Input, Params, Result},
    files::read_blob,
    repositories::{authorized, Access},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::{Duration, NaiveDateTime};
use fullrepo_core::line_merge::{is_binary, line_changes, LineChange};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::BTreeMap;

const CATEGORIES: [&str; 6] = [
    "security",
    "bug",
    "performance",
    "quality",
    "documentation",
    "other",
];
const SEVERITIES: [&str; 5] = ["info", "low", "medium", "high", "critical"];
const STATUSES: [&str; 6] = [
    "open",
    "confirmed",
    "dismissed",
    "false_positive",
    "fixed",
    "needs_recheck",
];
const CLOSED: [&str; 3] = ["dismissed", "false_positive", "fixed"];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/findings", get(list).post(create))
        .route("/api/repositories/{key}/findings/stats", get(stats))
        .route("/api/repositories/{key}/findings/{id}", get(detail))
        .route(
            "/api/repositories/{key}/findings/{id}/confirm",
            post(confirm),
        )
        .route(
            "/api/repositories/{key}/findings/{id}/status",
            post(set_status),
        )
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn fingerprint(
    path: &str,
    category: &str,
    rule: Option<&str>,
    title: &str,
    snippet: &str,
) -> String {
    let snippet = snippet
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let snippet_hash = if snippet.is_empty() {
        String::new()
    } else {
        hex(Sha256::digest(snippet.as_bytes()))
    };
    let rule = rule.map_or_else(|| title.trim().to_lowercase(), str::to_owned);
    hex(Sha256::digest(
        format!("{path}\n{category}\n{rule}\n{snippet_hash}").as_bytes(),
    ))
}

fn blocking(severity: &str, status: &str) -> bool {
    matches!(severity, "high" | "critical")
        && matches!(status, "open" | "confirmed" | "needs_recheck")
}

fn not_found(id: i64) -> ApiError {
    ApiError::new(404, "finding_not_found", format!("Finding not found: {id}"))
}

fn chars(text: &str) -> usize {
    text.chars().count()
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    branch: String,
    commit_id: String,
    pull_id: Option<i64>,
    path: String,
    line_start: Option<i32>,
    line_end: Option<i32>,
    category: String,
    severity: String,
    rule: Option<String>,
    title: String,
    description: Option<String>,
    fingerprint: String,
    status: String,
    status_reason: Option<String>,
    status_changed_at: Option<NaiveDateTime>,
    created_at: NaiveDateTime,
    email: String,
    actor_kind: String,
    agent: Option<String>,
    token_name: Option<String>,
    reporter_count: i64,
}

const SELECT: &str = "SELECT f.id,f.branch,f.commit_id,f.pull_id,f.path,f.line_start,f.line_end,f.category,
    f.severity,f.rule,f.title,f.description,f.fingerprint,f.status,f.status_reason,f.status_changed_at,
    f.created_at,u.email,f.actor_kind,f.agent,f.token_name,
    (SELECT count(*) FROM fullrepo_finding_reporters r WHERE r.finding_id=f.id) AS reporter_count
    FROM fullrepo_findings f JOIN fullrepo_users u ON u.id=f.created_by";

impl Row {
    fn json(&self) -> Value {
        json!({"id":self.id,"branch":self.branch,"commitId":self.commit_id,"pullId":self.pull_id,
            "path":self.path,"lineStart":self.line_start,"lineEnd":self.line_end,
            "category":self.category,"severity":self.severity,"rule":self.rule,"title":self.title,
            "description":self.description,"fingerprint":self.fingerprint,"status":self.status,
            "statusReason":self.status_reason,
            "statusChangedAt":self.status_changed_at.map(api_date::format),
            "blocking":blocking(&self.severity,&self.status),
            "createdAt":api_date::format(self.created_at),
            "createdBy":{"email":self.email,"actorKind":self.actor_kind,"agent":self.agent,"tokenName":self.token_name},
            "reporterCount":self.reporter_count})
    }
}

async fn load(conn: &mut PgConnection, repo: i64, id: i64) -> Result<Row> {
    sqlx::query_as(&format!("{SELECT} WHERE f.repository_id=$1 AND f.id=$2"))
        .bind(repo)
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| not_found(id))
}

async fn add_reporter(
    conn: &mut PgConnection,
    finding: i64,
    user: &User,
    commit: &str,
) -> Result<()> {
    let key = format!(
        "{}:{}:{}",
        user.actor_kind.as_str(),
        user.agent.as_deref().unwrap_or_default(),
        user.user_id
    );
    sqlx::query(
        "INSERT INTO fullrepo_finding_reporters
         (finding_id,user_id,token_id,actor_kind,agent,commit_id,created_at,reporter_key,credential_fingerprint)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT (finding_id,reporter_key) DO NOTHING",
    )
    .bind(finding)
    .bind(user.user_id)
    .bind(user.token_id)
    .bind(user.actor_kind.as_str())
    .bind(&user.agent)
    .bind(commit)
    .bind(now())
    .bind(key)
    .bind(user.credential_fingerprint.as_deref())
    .execute(conn)
    .await?;
    Ok(())
}

async fn add_event(
    conn: &mut PgConnection,
    finding: i64,
    from: Option<&str>,
    to: &str,
    reason: &str,
    user: Option<&User>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO fullrepo_finding_events
         (finding_id,from_status,to_status,reason,user_id,token_id,actor_kind,agent,created_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(finding)
    .bind(from)
    .bind(to)
    .bind(reason)
    .bind(user.map(|user| user.user_id))
    .bind(user.and_then(|user| user.token_id))
    .bind(user.map(|user| user.actor_kind.as_str()))
    .bind(user.and_then(|user| user.agent.as_deref()))
    .bind(now())
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    #[serde(rename = "ref")]
    reference: Option<String>,
    path: Option<String>,
    line_start: Option<i64>,
    line_end: Option<i64>,
    category: Option<String>,
    severity: Option<String>,
    rule: Option<String>,
    title: Option<String>,
    description: Option<String>,
    pull_id: Option<i64>,
}

fn choice(field: &str, value: Option<String>, allowed: &[&str]) -> Result<String> {
    value
        .filter(|value| allowed.contains(&value.as_str()))
        .ok_or_else(|| ApiError::validation(field, &format!("Use one of {}", allowed.join(", "))))
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Create>,
) -> Result<(StatusCode, Json<Value>)> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let category = choice("category", input.category, &CATEGORIES)?;
    let severity = choice("severity", input.severity, &SEVERITIES)?;
    let title = input
        .title
        .map(|title| title.trim().to_owned())
        .unwrap_or_default();
    if !(1..=200).contains(&chars(&title)) {
        return Err(ApiError::validation("title", "Use 1–200 characters"));
    }
    let rule = input
        .rule
        .map(|rule| rule.trim().to_owned())
        .filter(|rule| !rule.is_empty());
    if rule.as_deref().is_some_and(|rule| chars(rule) > 128) {
        return Err(ApiError::validation("rule", "Use at most 128 characters"));
    }
    if input
        .description
        .as_deref()
        .is_some_and(|text| chars(text) > 10_000)
    {
        return Err(ApiError::validation(
            "description",
            "Use at most 10000 characters",
        ));
    }
    let path = input.path.unwrap_or_default();
    path_name(&path).map_err(|_| ApiError::validation("path", "Invalid repository path"))?;
    let lines = match (input.line_start, input.line_end) {
        (None, None) => None,
        (Some(start), end) => {
            let end = end.unwrap_or(start);
            if start < 1 || end < start || end > i64::from(i32::MAX) {
                return Err(ApiError::validation(
                    "lineStart",
                    "Use 1-based lines with lineEnd >= lineStart",
                ));
            }
            Some((start as usize, end as usize))
        }
        (None, Some(_)) => {
            return Err(ApiError::validation(
                "lineStart",
                "lineStart is required with lineEnd",
            ))
        }
    };
    let reference = input
        .reference
        .map(|value| value.trim().to_owned())
        .unwrap_or_default();
    if reference.is_empty() {
        return Err(ApiError::validation("ref", "Reference is required"));
    }
    if let Some(pull) = input.pull_id {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM fullrepo_pull_requests WHERE id=$1 AND repository_id=$2)",
        )
        .bind(pull)
        .bind(repo.id)
        .fetch_one(&state.pool)
        .await?;
        if !exists {
            return Err(ApiError::validation(
                "pullId",
                "Pull request not found in this repository",
            ));
        }
    }
    let commit_id = resolve_ref(&state.pool, repo.id, &reference)
        .await
        .map_err(|error| {
            if error.code() == "ref_not_found" {
                ApiError::validation("ref", &format!("Reference not found: {reference}"))
            } else {
                error
            }
        })?
        .ok_or_else(|| ApiError::validation("ref", "Branch has no commits"))?;
    let branch = if branch_tip(&state.pool, repo.id, &reference)
        .await?
        .is_some()
    {
        reference
    } else {
        repo.default_branch.clone()
    };
    let commit = load_commit(&state.pool, repo.id, &commit_id)
        .await?
        .ok_or_else(|| ApiError::internal("finding commit is missing"))?;
    let hash = commit
        .files
        .get(&path)
        .and_then(Option::as_ref)
        .ok_or_else(|| ApiError::validation("path", "File not found at this ref"))?;
    let bytes = read_blob(&state, repo.id, hash).await?;
    let snippet = match lines {
        None => String::new(),
        Some((start, end)) => {
            if is_binary(&bytes) {
                return Err(ApiError::validation(
                    "lineStart",
                    "Lines are not supported for binary files",
                ));
            }
            let text = String::from_utf8_lossy(&bytes);
            let all: Vec<&str> = text.lines().collect();
            if end > all.len() {
                return Err(ApiError::validation(
                    "lineEnd",
                    &format!("File has only {} lines", all.len()),
                ));
            }
            all[start - 1..end].join("\n")
        }
    };
    let fingerprint = fingerprint(&path, &category, rule.as_deref(), &title, &snippet);
    let mut tx = state.pool.begin().await?;
    let inserted: Option<i64> = sqlx::query_scalar(
        "INSERT INTO fullrepo_findings
         (repository_id,branch,commit_id,pull_id,path,line_start,line_end,category,severity,rule,title,
          description,fingerprint,created_at,created_by,token_id,token_name,token_prefix,actor_kind,agent)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)
         ON CONFLICT (repository_id,fingerprint) DO NOTHING RETURNING id",
    )
    .bind(repo.id).bind(&branch).bind(&commit_id).bind(input.pull_id).bind(&path)
    .bind(lines.map(|(start, _)| start as i32)).bind(lines.map(|(_, end)| end as i32))
    .bind(&category).bind(&severity).bind(&rule).bind(&title).bind(&input.description)
    .bind(&fingerprint).bind(now()).bind(user.user_id).bind(user.token_id)
    .bind(&user.token_name).bind(&user.token_prefix).bind(user.actor_kind.as_str()).bind(&user.agent)
    .fetch_optional(&mut *tx).await?;
    let created = inserted.is_some();
    let id = match inserted {
        Some(id) => {
            add_event(&mut tx, id, None, "open", "reported", Some(&user)).await?;
            id
        }
        None => {
            sqlx::query_scalar(
                "SELECT id FROM fullrepo_findings WHERE repository_id=$1 AND fingerprint=$2",
            )
            .bind(repo.id)
            .bind(&fingerprint)
            .fetch_one(&mut *tx)
            .await?
        }
    };
    add_reporter(&mut tx, id, &user, &commit_id).await?;
    let finding = load(&mut tx, repo.id, id).await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "finding.create",
        &path,
        json!({"findingId":id,"severity":finding.severity,"category":finding.category,"created":created}),
    )
    .await;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(json!({"finding":finding.json(),"created":created})),
    ))
}

async fn confirm(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut tx = state.pool.begin().await?;
    let found = load(&mut tx, repo.id, id).await?;
    let commit = branch_tip(&state.pool, repo.id, &found.branch)
        .await?
        .flatten()
        .unwrap_or_else(|| found.commit_id.clone());
    add_reporter(&mut tx, id, &user, &commit).await?;
    let finding = load(&mut tx, repo.id, id).await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "finding.confirm",
        &finding.path,
        json!({"findingId":id}),
    )
    .await;
    Ok(Json(json!({"finding":finding.json(),"created":false})))
}

#[derive(Deserialize)]
struct StatusChange {
    status: Option<String>,
    reason: Option<String>,
}

async fn set_status(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(input): Input<StatusChange>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let status = choice("status", input.status, &STATUSES)?;
    let reason = input
        .reason
        .map(|reason| reason.trim().to_owned())
        .unwrap_or_default();
    if !(1..=2000).contains(&chars(&reason)) {
        return Err(ApiError::validation("reason", "Use 1–2000 characters"));
    }
    let mut tx = state.pool.begin().await?;
    let current: (String, String) = sqlx::query_as(
        "SELECT status,severity FROM fullrepo_findings WHERE repository_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(repo.id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| not_found(id))?;
    if current.0 == status {
        return Err(ApiError::validation(
            "status",
            "Finding already has this status",
        ));
    }
    if CLOSED.contains(&status.as_str())
        && blocking(&current.1, &current.0)
        && user.actor_kind != ActorKind::Human
    {
        return Err(ApiError::new(
            403,
            "human_approval_required",
            "Closing a blocking finding requires a human",
        ));
    }
    sqlx::query(
        "UPDATE fullrepo_findings SET status=$2,status_reason=$3,status_changed_at=$4 WHERE id=$1",
    )
    .bind(id)
    .bind(&status)
    .bind(&reason)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    add_event(&mut tx, id, Some(&current.0), &status, &reason, Some(&user)).await?;
    let finding = load(&mut tx, repo.id, id).await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "finding.status",
        &finding.path,
        json!({"findingId":id,"from":current.0,"to":status}),
    )
    .await;
    Ok(Json(json!({"finding":finding.json()})))
}

fn csv(field: &str, value: Option<&str>, allowed: &[&str]) -> Result<Option<Vec<String>>> {
    let Some(value) = value else { return Ok(None) };
    let items: Vec<String> = value
        .split(',')
        .map(|item| item.trim().to_owned())
        .collect();
    if items.iter().any(|item| !allowed.contains(&item.as_str())) {
        return Err(ApiError::validation(
            field,
            &format!("Use {}", allowed.join(", ")),
        ));
    }
    Ok(Some(items))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filters {
    status: Option<String>,
    severity: Option<String>,
    category: Option<String>,
    path: Option<String>,
    branch: Option<String>,
    pull_id: Option<i64>,
    agent: Option<String>,
    blocking: Option<bool>,
    before: Option<i64>,
    limit: Option<i64>,
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(filters): Params<Filters>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let limit = filters.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(ApiError::validation(
            "limit",
            "Use a limit between 1 and 200",
        ));
    }
    let statuses = csv("status", filters.status.as_deref(), &STATUSES)?;
    let severities = csv("severity", filters.severity.as_deref(), &SEVERITIES)?;
    let categories = csv("category", filters.category.as_deref(), &CATEGORIES)?;
    let mut rows: Vec<Row> = sqlx::query_as(&format!(
        "{SELECT} WHERE f.repository_id=$1
           AND ($2::text[] IS NULL OR f.status=ANY($2)) AND ($3::text[] IS NULL OR f.severity=ANY($3))
           AND ($4::text[] IS NULL OR f.category=ANY($4))
           AND ($5::text IS NULL OR f.path=$5 OR (right($5,1)='/' AND starts_with(f.path,$5)))
           AND ($6::text IS NULL OR f.branch=$6) AND ($7::bigint IS NULL OR f.pull_id=$7)
           AND ($8::text IS NULL OR f.agent=$8)
           AND ($9::bool IS NULL OR $9=(f.severity IN ('high','critical') AND f.status IN ('open','confirmed','needs_recheck')))
           AND ($10::bigint IS NULL OR f.id<$10)
         ORDER BY f.id DESC LIMIT $11"
    ))
    .bind(repo.id).bind(statuses).bind(severities).bind(categories).bind(filters.path)
    .bind(filters.branch).bind(filters.pull_id).bind(filters.agent).bind(filters.blocking)
    .bind(filters.before).bind(limit + 1)
    .fetch_all(&state.pool).await?;
    let next_before = if rows.len() > limit as usize {
        rows.pop();
        rows.last().map(|row| row.id)
    } else {
        None
    };
    let findings: Vec<_> = rows.iter().map(Row::json).collect();
    Ok(Json(json!({"findings":findings,"nextBefore":next_before})))
}

async fn detail(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    let finding = load(&mut conn, repo.id, id).await?;
    let reporters: Vec<(String, String, Option<String>, String, NaiveDateTime)> = sqlx::query_as(
        "SELECT u.email,r.actor_kind,r.agent,r.commit_id,r.created_at FROM fullrepo_finding_reporters r
         JOIN fullrepo_users u ON u.id=r.user_id WHERE r.finding_id=$1 ORDER BY r.id",
    )
    .bind(id).fetch_all(&mut *conn).await?;
    #[allow(clippy::type_complexity)]
    let history: Vec<(
        Option<String>,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        NaiveDateTime,
    )> = sqlx::query_as(
        "SELECT e.from_status,e.to_status,e.reason,u.email,e.actor_kind,e.agent,e.created_at
             FROM fullrepo_finding_events e LEFT JOIN fullrepo_users u ON u.id=e.user_id
             WHERE e.finding_id=$1 ORDER BY e.id",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    let mut value = finding.json();
    value["reporters"] = reporters
        .into_iter()
        .map(|(email, kind, agent, commit, at)| {
            json!({"email":email,"actorKind":kind,"agent":agent,"commitId":commit,"createdAt":api_date::format(at)})
        })
        .collect();
    value["history"] = history
        .into_iter()
        .map(|(from, to, reason, email, kind, agent, at)| {
            json!({"fromStatus":from,"toStatus":to,"reason":reason,
                "actor":{"email":email,"actorKind":kind,"agent":agent},"createdAt":api_date::format(at)})
        })
        .collect();
    Ok(Json(value))
}

#[derive(Deserialize)]
struct Window {
    days: Option<i64>,
}

async fn stats(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(window): Params<Window>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let days = window.days.unwrap_or(90);
    if !(1..=365).contains(&days) {
        return Err(ApiError::validation(
            "days",
            "Use a window between 1 and 365 days",
        ));
    }
    #[allow(clippy::type_complexity)]
    let rows: Vec<(String, Option<String>, i64, i64, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT actor_kind,agent,count(*),
                count(*) FILTER (WHERE status='confirmed'),count(*) FILTER (WHERE status='false_positive'),
                count(*) FILTER (WHERE status='dismissed'),count(*) FILTER (WHERE status='fixed'),
                count(*) FILTER (WHERE status IN ('open','needs_recheck'))
         FROM fullrepo_findings WHERE repository_id=$1 AND created_at>=$2
         GROUP BY actor_kind,agent ORDER BY 3 DESC,agent",
    )
    .bind(repo.id).bind(now() - Duration::days(days)).fetch_all(&state.pool).await?;
    let agents: Vec<_> = rows
        .into_iter()
        .map(
            |(kind, agent, reported, confirmed, false_positive, dismissed, fixed, open)| {
                let denominator = confirmed + fixed + false_positive;
                let precision =
                    (denominator > 0).then(|| (confirmed + fixed) as f64 / denominator as f64);
                json!({"agent":agent,"actorKind":kind,"reported":reported,"confirmed":confirmed,
                "falsePositive":false_positive,"dismissed":dismissed,"fixed":fixed,"open":open,
                "precision":precision})
            },
        )
        .collect();
    Ok(Json(json!({"agents":agents})))
}

/// Old-file lines (1-based, inclusive) touched by an edit; an insertion touches a line range only
/// when it lands between two of its lines.
fn overlaps(old: &str, new: &str, start: usize, end: usize) -> bool {
    let (old, new): (Vec<_>, Vec<_>) = (old.lines().collect(), new.lines().collect());
    let mut at = 0;
    for change in line_changes(&old, &new) {
        match change {
            LineChange::Equal => at += 1,
            LineChange::Delete => {
                at += 1;
                if (start..=end).contains(&at) {
                    return true;
                }
            }
            LineChange::Insert => {
                if at >= start && at < end {
                    return true;
                }
            }
        }
    }
    false
}

async fn try_recheck(
    state: &AppState,
    repo: i64,
    branch: &str,
    old: Option<&str>,
    new: &str,
) -> Result<()> {
    let Some(old) = old.filter(|old| *old != new) else {
        return Ok(());
    };
    let open: Vec<(i64, String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT id,path,line_start,line_end FROM fullrepo_findings
         WHERE repository_id=$1 AND branch=$2 AND status IN ('open','confirmed')",
    )
    .bind(repo)
    .bind(branch)
    .fetch_all(&state.pool)
    .await?;
    if open.is_empty() {
        return Ok(());
    }
    let (Some(before), Some(after)) = (
        load_commit(&state.pool, repo, old).await?,
        load_commit(&state.pool, repo, new).await?,
    ) else {
        return Ok(());
    };
    let reason = format!("code changed in {}", &new[..new.len().min(8)]);
    let mut diffs: BTreeMap<String, Option<(String, String)>> = BTreeMap::new();
    for (id, path, start, end) in open {
        let (was, is) = (
            before.files.get(&path).and_then(Option::as_ref),
            after.files.get(&path).and_then(Option::as_ref),
        );
        if was == is {
            continue;
        }
        let hit = match (start.zip(end), was, is) {
            (Some((start, end)), Some(was), Some(is)) => {
                if !diffs.contains_key(&path) {
                    let (a, b) = (
                        read_blob(state, repo, was).await?,
                        read_blob(state, repo, is).await?,
                    );
                    let text = (!is_binary(&a) && !is_binary(&b)).then(|| {
                        (
                            String::from_utf8_lossy(&a).into_owned(),
                            String::from_utf8_lossy(&b).into_owned(),
                        )
                    });
                    diffs.insert(path.clone(), text);
                }
                diffs[&path]
                    .as_ref()
                    .is_none_or(|(a, b)| overlaps(a, b, start as usize, end as usize))
            }
            _ => true,
        };
        if !hit {
            continue;
        }
        let mut tx = state.pool.begin().await?;
        let status: Option<String> = sqlx::query_scalar(
            "UPDATE fullrepo_findings f SET status='needs_recheck',status_reason=$2,status_changed_at=$3
             FROM (SELECT id,status FROM fullrepo_findings WHERE id=$1 AND status IN ('open','confirmed') FOR UPDATE) old
             WHERE f.id=old.id RETURNING old.status",
        )
        .bind(id).bind(&reason).bind(now()).fetch_optional(&mut *tx).await?;
        if let Some(status) = status {
            add_event(&mut tx, id, Some(&status), "needs_recheck", &reason, None).await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

/// Flags findings whose code changed in a branch head update. Best-effort, after the update commits.
pub async fn recheck(state: &AppState, repo: i64, branch: &str, old: Option<&str>, new: &str) {
    if let Err(error) = try_recheck(state, repo, branch, old, new).await {
        tracing::warn!(branch, code = error.code(), "finding re-check failed");
    }
}

/// Newest findings on a branch, for the task view.
pub(crate) async fn for_branch(
    conn: &mut PgConnection,
    repo: i64,
    branch: &str,
    limit: i64,
) -> Result<Vec<Value>> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "{SELECT} WHERE f.repository_id=$1 AND f.branch=$2 ORDER BY f.id DESC LIMIT $3"
    ))
    .bind(repo)
    .bind(branch)
    .bind(limit)
    .fetch_all(conn)
    .await?;
    Ok(rows.iter().map(Row::json).collect())
}
