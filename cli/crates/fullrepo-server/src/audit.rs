use crate::{
    api_date,
    auth::{now, ActorKind, User},
    error::{ApiError, ErrorMetadata, Params, Result},
    mcp::InternalUser,
    repositories::{authorized, Access},
    AppState,
};
use axum::{
    extract::{Extension, MatchedPath, Path, RawPathParams, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::Response,
    routing::get,
    Json, RequestExt, Router,
};
use chrono::{Duration, NaiveDateTime};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::LazyLock;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/audit", get(list))
        .route("/api/repositories/{key}/audit/summary", get(summary))
}

pub async fn allowed(
    pool: &PgPool,
    user: &User,
    repo_id: Option<i64>,
    action: &'static str,
    target: &str,
    details: Value,
) {
    write(
        pool,
        user,
        repo_id,
        None,
        Event {
            action,
            target,
            outcome: "allowed",
            reason: None,
            details,
        },
    )
    .await;
}

struct Event<'a> {
    action: &'static str,
    target: &'a str,
    outcome: &'static str,
    reason: Option<&'static str>,
    details: Value,
}

pub async fn mcp_call(
    pool: &PgPool,
    user: &User,
    repo_key: Option<&str>,
    target: &str,
    status: StatusCode,
    reason: Option<&'static str>,
    details: Value,
) {
    let outcome = match status {
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => "blocked",
        status if status.is_success() => "allowed",
        _ => "failed",
    };
    write(
        pool,
        user,
        None,
        repo_key,
        Event {
            action: "mcp.call",
            target,
            outcome,
            reason,
            details,
        },
    )
    .await;
}

async fn write(
    pool: &PgPool,
    user: &User,
    repo_id: Option<i64>,
    repo_key: Option<&str>,
    mut event: Event<'_>,
) {
    fn redact(text: &str) -> std::borrow::Cow<'_, str> {
        static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"fr_[A-Za-z0-9_-]{43}|\$2[aby]\$[0-9]{2}\$[./A-Za-z0-9]{53}").unwrap()
        });
        CREDENTIAL.replace_all(text, "[redacted]")
    }

    fn redact_details(value: &mut Value) {
        match value {
            Value::String(text) => {
                if let std::borrow::Cow::Owned(redacted) = redact(text) {
                    *text = redacted;
                }
            }
            Value::Array(values) => values.iter_mut().for_each(redact_details),
            Value::Object(values) => values.values_mut().for_each(redact_details),
            _ => {}
        }
    }

    redact_details(&mut event.details);
    let target: String = redact(event.target).chars().take(500).collect();
    let result = sqlx::query(
        "INSERT INTO fullrepo_audit_events
         (occurred_at,repository_id,user_id,token_id,token_name,token_prefix,actor_kind,agent,action,target,outcome,reason,details)
         VALUES ($1,coalesce($2,(SELECT id FROM fullrepo_repositories WHERE repo_key=$3)),
                 $4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)",
    )
    .bind(now()).bind(repo_id).bind(repo_key).bind(user.user_id).bind(user.token_id)
    .bind(user.token_name.as_deref().map(redact)).bind(&user.token_prefix)
    .bind(user.actor_kind.as_str()).bind(user.agent.as_deref().map(redact))
    .bind(event.action).bind(target).bind(event.outcome).bind(event.reason).bind(event.details)
    .execute(pool).await;
    if let Err(error) = result {
        tracing::warn!(action = event.action, %error, "could not record audit event");
    }
}

const REPO_ROUTE: &str = "/api/repositories/{key}";
const TOKEN_ROUTE: &str = "/api/auth/tokens";

fn suffix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    path.strip_prefix(prefix)
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn action(route: &str, method: &Method, read: bool) -> &'static str {
    match (route, method) {
        ("/search", &Method::GET | &Method::HEAD) => "search",
        ("/graph/status", &Method::GET | &Method::HEAD) => "graph.status",
        ("/graph/map", &Method::GET | &Method::HEAD) => "graph.map",
        ("/graph/file", &Method::GET | &Method::HEAD) => "graph.file",
        ("/graph/symbol", &Method::GET | &Method::HEAD) => "graph.symbol",
        ("/graph/impact", &Method::GET | &Method::HEAD) => "graph.impact",
        ("/context/files", &Method::GET | &Method::HEAD) => "context.files",
        ("/context/changes", &Method::GET | &Method::HEAD) => "context.changes",
        ("/context/freshness", &Method::POST) => "context.freshness",
        ("/context/read", &Method::POST) => "context.read",
        ("/sync/push", &Method::POST) => "push",
        ("/commits", &Method::POST) => "commit.create",
        ("/branches", &Method::POST) => "branch.create",
        ("/branches/{*branch}", &Method::DELETE) => "branch.delete",
        ("/branches/merge" | "/pull-requests/{id}/merge", &Method::POST) => "merge",
        ("/rules/{kind}", &Method::PUT) => "rule.update",
        ("/automations", &Method::POST) => "automation.create",
        ("/automations/{id}", &Method::PATCH) => "automation.update",
        ("/automations/{id}/run", &Method::POST) => "automation.run",
        ("/automation-runs/{id}/cancel", &Method::POST) => "automation.cancel",
        ("/automation-runs/{id}/claim", &Method::POST) => "automation.claim",
        ("/automation-runs/{id}/complete", &Method::POST) => "automation.complete",
        ("/tags/{*name}", &Method::POST) => "tag.create",
        ("/tags/{*name}", &Method::DELETE) => "tag.delete",
        ("/task-tokens" | TOKEN_ROUTE, &Method::POST) => "token.create",
        ("/task-tokens/{id}" | "/api/auth/tokens/{token_id}", &Method::DELETE) => "token.revoke",
        _ if read => "repo.read",
        _ => "repo.write",
    }
}

pub async fn observe(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    if request.extensions().get::<InternalUser>().is_some() {
        return next.run(request).await;
    }
    let Some(user) = request.extensions().get::<User>().cloned() else {
        return next.run(request).await;
    };
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|route| route.as_str().to_owned());
    let repo_route = route.as_deref().and_then(|route| suffix(route, REPO_ROUTE));
    let token_route = route
        .as_deref()
        .filter(|route| suffix(route, TOKEN_ROUTE).is_some());
    if repo_route.is_none() && token_route.is_none() {
        return next.run(request).await;
    }
    let method = request.method().clone();
    // The freshness check and batch reads are reads that take their lists as a body.
    let read = matches!(method, Method::GET | Method::HEAD)
        || (matches!(repo_route, Some("/context/freshness" | "/context/read"))
            && method == Method::POST);
    let action = action(
        repo_route.or(token_route).unwrap_or_default(),
        &method,
        read,
    );
    let target = request.uri().path().to_owned();
    let target = if repo_route.is_some() {
        target
            .strip_prefix("/api/repositories/")
            .and_then(|path| path.find('/').map(|i| &path[i..]))
            .unwrap_or_default()
    } else {
        &target
    };
    let params: Option<RawPathParams> = if repo_route.is_some() {
        request.extract_parts().await.ok()
    } else {
        None
    };
    let key = params
        .as_ref()
        .and_then(|params| params.iter().find(|(name, _)| *name == "key"))
        .map(|(_, key)| key);
    let search = (action == "search").then(|| crate::search::audit_details(request.uri().query()));
    let response = next.run(request).await;
    let status = response.status();
    let error = response.extensions().get::<ErrorMetadata>();
    let (outcome, reason) = if status == StatusCode::FORBIDDEN {
        (
            "blocked",
            Some(error.map_or("forbidden", |error| error.code)),
        )
    } else if search.is_some() || (user.actor_kind == ActorKind::Ai && repo_route.is_some()) {
        if status.is_client_error() || status.is_server_error() {
            (
                "failed",
                Some(error.map_or("http_error", |error| error.code)),
            )
        } else if read {
            ("allowed", None)
        } else {
            return response;
        }
    } else {
        return response;
    };
    let details = if let Some(search) = search {
        response
            .extensions()
            .get::<crate::search::SearchAudit>()
            .map_or(search, |details| details.0.clone())
    } else if reason == Some("path_forbidden") {
        json!({"paths": error.map(|error| error.denied_paths.as_slice()).unwrap_or_default()})
    } else if reason == Some("rule_violation") {
        json!({"rules": error.map(|error| error.rules.as_slice()).unwrap_or_default()})
    } else if read {
        json!({"route":route})
    } else {
        json!({})
    };
    write(
        &state.pool,
        &user,
        None,
        key,
        Event {
            action,
            target,
            outcome,
            reason,
            details,
        },
    )
    .await;
    response
}

async fn managed_repo(pool: &PgPool, user: &User, key: &str) -> Result<i64> {
    if user.task_repository_id.is_some() {
        return Err(ApiError::forbidden(
            "Task tokens cannot read repository audit events",
        ));
    }
    Ok(authorized(pool, user, key, Access::Manage).await?.id)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filters {
    actor: Option<String>,
    outcome: Option<String>,
    action: Option<String>,
    token_id: Option<i64>,
    before: Option<i64>,
    limit: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AuditEvent {
    id: i64,
    #[serde(serialize_with = "api_date::required")]
    occurred_at: NaiveDateTime,
    actor_kind: String,
    agent: Option<String>,
    user_email: Option<String>,
    token_id: Option<i64>,
    token_name: Option<String>,
    token_prefix: Option<String>,
    action: String,
    target: Option<String>,
    outcome: String,
    reason: Option<String>,
    details: Value,
}

/// Blocked events of the given tokens, newest first, for the task view.
pub(crate) async fn blocked_for_tokens(
    pool: &PgPool,
    repo_id: i64,
    tokens: &[i64],
    limit: i64,
) -> Result<Vec<AuditEvent>> {
    Ok(sqlx::query_as(
        "SELECT e.id,e.occurred_at,e.actor_kind,e.agent,u.email AS user_email,e.token_id,e.token_name,
                e.token_prefix,e.action,e.target,e.outcome,e.reason,e.details
         FROM fullrepo_audit_events e LEFT JOIN fullrepo_users u ON u.id=e.user_id
         WHERE e.repository_id=$1 AND e.outcome='blocked' AND e.token_id=ANY($2)
         ORDER BY e.id DESC LIMIT $3",
    )
    .bind(repo_id)
    .bind(tokens)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(filters): Params<Filters>,
) -> Result<Json<Value>> {
    let repo_id = managed_repo(&state.pool, &user, &key).await?;
    if filters
        .actor
        .as_deref()
        .is_some_and(|actor| !matches!(actor, "ai" | "human"))
    {
        return Err(ApiError::validation("actor", "Use ai or human"));
    }
    if filters
        .outcome
        .as_deref()
        .is_some_and(|outcome| !matches!(outcome, "allowed" | "blocked" | "failed"))
    {
        return Err(ApiError::validation(
            "outcome",
            "Use allowed, blocked or failed",
        ));
    }
    let limit = filters.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(ApiError::validation(
            "limit",
            "Use a limit between 1 and 200",
        ));
    }
    let mut events: Vec<AuditEvent> = sqlx::query_as(
        "SELECT e.id,e.occurred_at,e.actor_kind,e.agent,u.email AS user_email,e.token_id,e.token_name,
                e.token_prefix,e.action,e.target,e.outcome,e.reason,e.details
         FROM fullrepo_audit_events e LEFT JOIN fullrepo_users u ON u.id=e.user_id
         WHERE e.repository_id=$1 AND ($2::text IS NULL OR e.actor_kind=$2)
           AND ($3::text IS NULL OR e.outcome=$3) AND ($4::text IS NULL OR e.action=$4)
           AND ($5::bigint IS NULL OR e.token_id=$5) AND ($6::bigint IS NULL OR e.id<$6)
         ORDER BY e.id DESC LIMIT $7",
    )
    .bind(repo_id).bind(filters.actor).bind(filters.outcome).bind(filters.action)
    .bind(filters.token_id).bind(filters.before).bind(limit + 1).fetch_all(&state.pool).await?;
    let next_before = if events.len() > limit as usize {
        events.pop();
        events.last().map(|event| event.id)
    } else {
        None
    };
    Ok(Json(json!({"events":events,"nextBefore":next_before})))
}

#[derive(Deserialize)]
struct Window {
    days: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct AgentSummary {
    #[serde(skip)]
    actor_kind: String,
    agent: Option<String>,
    tokens: i64,
    events: i64,
    blocked: i64,
    #[serde(serialize_with = "api_date::required")]
    last_seen_at: NaiveDateTime,
}

async fn summary(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(window): Params<Window>,
) -> Result<Json<Value>> {
    let repo_id = managed_repo(&state.pool, &user, &key).await?;
    let days = window.days.unwrap_or(7);
    if !(1..=90).contains(&days) {
        return Err(ApiError::validation(
            "days",
            "Use a window between 1 and 90 days",
        ));
    }
    let since = now() - Duration::days(days);
    let rows: Vec<AgentSummary> = sqlx::query_as(
        "SELECT actor_kind,CASE WHEN actor_kind='ai' THEN agent END AS agent,
                count(DISTINCT token_id) FILTER (WHERE actor_kind='ai') AS tokens,count(*) AS events,
                count(*) FILTER (WHERE outcome='blocked') AS blocked,max(occurred_at) AS last_seen_at
         FROM fullrepo_audit_events WHERE repository_id=$1 AND occurred_at>=$2
         GROUP BY 1,2 ORDER BY events DESC,agent",
    ).bind(repo_id).bind(since).fetch_all(&state.pool).await?;
    let total: i64 = rows.iter().map(|row| row.events).sum();
    let blocked: i64 = rows.iter().map(|row| row.blocked).sum();
    let agents: Vec<_> = rows
        .into_iter()
        .filter(|row| row.actor_kind == "ai")
        .collect();
    let ai: i64 = agents.iter().map(|row| row.events).sum();
    Ok(Json(
        json!({"since":api_date::format(since),"total":total,"ai":ai,"blocked":blocked,"agents":agents}),
    ))
}
