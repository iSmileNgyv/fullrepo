//! Repository activity in inclusive UTC calendar days.
use crate::{
    api_date,
    auth::{now, User},
    error::{ApiError, Params, Result},
    repositories::{authorized, Access},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    routing::get,
    Json, Router,
};
use chrono::{Days, NaiveDate, NaiveDateTime};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgConnection;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/repositories/{key}/stats", get(read))
}

#[derive(Deserialize)]
struct Query {
    from: Option<String>,
    to: Option<String>,
}

pub(crate) struct Period {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

pub(crate) fn invalid_field(field: &str, message: &str) -> ApiError {
    ApiError::validation(field, message).with_extra(json!({"field":field}))
}

fn parse_date(field: &str, value: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .filter(|date| value.len() == 10 && date.to_string() == value)
        .ok_or_else(|| invalid_field(field, "Use a UTC date in YYYY-MM-DD format"))
}

impl Period {
    pub(crate) fn parse(from: &str, to: &str) -> Result<Self> {
        Self::new(parse_date("from", from)?, parse_date("to", to)?)
    }

    fn new(from: NaiveDate, to: NaiveDate) -> Result<Self> {
        if from > to {
            return Err(invalid_field("from", "Must be on or before to"));
        }
        if (to - from).num_days() >= 366 {
            return Err(invalid_field("from", "Use a period of at most 366 days"));
        }
        Ok(Self { from, to })
    }
}

async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<Query>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let generated_at = now();
    let to = query
        .to
        .as_deref()
        .map(|value| parse_date("to", value))
        .transpose()?
        .unwrap_or(generated_at.date());
    let from = query
        .from
        .as_deref()
        .map(|value| parse_date("from", value))
        .transpose()?
        .unwrap_or(to - Days::new(6));
    let period = Period::new(from, to)?;
    let mut conn = state.pool.acquire().await?;
    Ok(Json(
        collect(&mut conn, repo.id, &period, generated_at).await?,
    ))
}

// One statement gives both period and current counts a consistent PostgreSQL snapshot.
pub(crate) async fn collect(
    conn: &mut PgConnection,
    repo: i64,
    period: &Period,
    generated_at: NaiveDateTime,
) -> Result<Value> {
    let mut stats: Value = sqlx::query_scalar(
        r#"
WITH commit_branches AS (
    SELECT branch, count(*) AS commits
    FROM fullrepo_commits
    WHERE repository_id=$1 AND created_at >= $2 AND created_at < $3
    GROUP BY branch
), period_audit AS (
    SELECT actor_kind, action, outcome, reason, details
    FROM fullrepo_audit_events
    WHERE repository_id=$1 AND occurred_at >= $2 AND occurred_at < $3
), attributed_commits AS (
    SELECT actor_kind, sum(coalesce((details->>'commits')::bigint, 1)) AS commits
    FROM period_audit
    WHERE action IN ('push','commit.create') AND outcome='allowed'
    GROUP BY actor_kind
), blocked_reasons AS (
    SELECT coalesce(reason, 'unknown') AS reason, count(*) AS count
    FROM period_audit WHERE outcome='blocked'
    GROUP BY coalesce(reason, 'unknown')
), findings AS (
    SELECT severity, category, status, created_at >= $2 AND created_at < $3 AS in_period
    FROM fullrepo_findings WHERE repository_id=$1
), finding_closures AS (
    SELECT e.to_status
    FROM fullrepo_finding_events e JOIN fullrepo_findings f ON f.id=e.finding_id
    WHERE f.repository_id=$1 AND e.created_at >= $2 AND e.created_at < $3
), doc_pages AS (
    SELECT id, section, archived, outdated FROM fullrepo_doc_pages WHERE repository_id=$1
)
SELECT jsonb_build_object(
    'commits', jsonb_build_object(
        'total', (SELECT coalesce(sum(commits), 0) FROM commit_branches),
        'human', coalesce((SELECT commits FROM attributed_commits WHERE actor_kind='human'), 0),
        'ai', coalesce((SELECT commits FROM attributed_commits WHERE actor_kind='ai'), 0),
        'branches', coalesce((
            SELECT jsonb_agg(to_jsonb(b) ORDER BY commits DESC, branch)
            FROM (SELECT * FROM commit_branches ORDER BY commits DESC, branch LIMIT 10) b
        ), '[]'::jsonb)
    ),
    'pulls', (SELECT jsonb_build_object(
        'opened', count(*) FILTER (WHERE created_at >= $2 AND created_at < $3),
        'merged', count(*) FILTER (WHERE status='MERGED' AND updated_at >= $2 AND updated_at < $3),
        'closed', count(*) FILTER (WHERE status='CLOSED' AND updated_at >= $2 AND updated_at < $3),
        'openNow', count(*) FILTER (WHERE status='OPEN')
    ) FROM fullrepo_pull_requests WHERE repository_id=$1),
    'findings', (SELECT jsonb_build_object(
        'new', count(*) FILTER (WHERE in_period),
        'bySeverity', jsonb_build_object(
            'info', count(*) FILTER (WHERE in_period AND severity='info'),
            'low', count(*) FILTER (WHERE in_period AND severity='low'),
            'medium', count(*) FILTER (WHERE in_period AND severity='medium'),
            'high', count(*) FILTER (WHERE in_period AND severity='high'),
            'critical', count(*) FILTER (WHERE in_period AND severity='critical')
        ),
        'byCategory', jsonb_build_object(
            'security', count(*) FILTER (WHERE in_period AND category='security'),
            'bug', count(*) FILTER (WHERE in_period AND category='bug'),
            'performance', count(*) FILTER (WHERE in_period AND category='performance'),
            'quality', count(*) FILTER (WHERE in_period AND category='quality'),
            'documentation', count(*) FILTER (WHERE in_period AND category='documentation'),
            'other', count(*) FILTER (WHERE in_period AND category='other')
        ),
        'closed', (SELECT jsonb_build_object(
            'fixed', count(*) FILTER (WHERE to_status='fixed'),
            'dismissed', count(*) FILTER (WHERE to_status='dismissed'),
            'false_positive', count(*) FILTER (WHERE to_status='false_positive')
        ) FROM finding_closures),
        'openNow', count(*) FILTER (WHERE status IN ('open','confirmed','needs_recheck')),
        'blockingNow', count(*) FILTER (
            WHERE status IN ('open','confirmed','needs_recheck') AND severity IN ('high','critical')
        )
    ) FROM findings),
    'docs', jsonb_build_object(
        'updated', (SELECT count(*) FROM fullrepo_doc_versions v JOIN doc_pages p ON p.id=v.page_id
            WHERE p.section IN ('docs','context') AND v.created_at >= $2 AND v.created_at < $3),
        'flaggedOutdated', (SELECT count(*) FROM fullrepo_doc_events e JOIN doc_pages p ON p.id=e.page_id
            WHERE e.kind='outdated' AND e.created_at >= $2 AND e.created_at < $3),
        'outdatedNow', (SELECT count(*) FROM doc_pages WHERE outdated AND NOT archived)
    ),
    'tasks', (SELECT jsonb_build_object(
        'started', count(*) FILTER (WHERE created_at >= $2 AND created_at < $3),
        'finished', jsonb_build_object(
            'done', count(*) FILTER (WHERE finish_status='done' AND finished_at >= $2 AND finished_at < $3),
            'failed', count(*) FILTER (WHERE finish_status='failed' AND finished_at >= $2 AND finished_at < $3),
            'cancelled', count(*) FILTER (WHERE finish_status='cancelled' AND finished_at >= $2 AND finished_at < $3)
        )
    ) FROM fullrepo_user_tokens WHERE repository_id=$1 AND task_ref IS NOT NULL),
    'blocked', jsonb_build_object(
        'total', (SELECT coalesce(sum(count), 0) FROM blocked_reasons),
        'byReason', coalesce((
            SELECT jsonb_agg(to_jsonb(b) ORDER BY count DESC, reason)
            FROM (SELECT * FROM blocked_reasons ORDER BY count DESC, reason LIMIT 10) b
        ), '[]'::jsonb)
    )
)
"#,
    )
    .bind(repo)
    .bind(period.from.and_time(chrono::NaiveTime::MIN))
    .bind((period.to + Days::new(1)).and_time(chrono::NaiveTime::MIN))
    .fetch_one(conn)
    .await?;
    stats["period"] = json!({"from":period.from.to_string(),"to":period.to.to_string()});
    stats["generatedAt"] = json!(api_date::format(generated_at));
    Ok(stats)
}
