//! Outgoing webhooks.
//!
//! A webhook belongs to a repository and subscribes to events. When the triggering action
//! (push, merge, tag, ...) runs, one delivery per matching webhook is queued **in the same
//! transaction**, so nothing is lost or sent for a rolled-back change. A background worker
//! ([`run`]) sends queued deliveries with retries.

use crate::{
    api_date,
    auth::{now, User},
    authors,
    commits::{self, Graph, Snapshot, Stored},
    config::duration,
    error::{ApiError, Input, Params, Result},
    repositories::{authorized, Access, Repository},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post as route_post},
    Json, Router,
};
use chrono::NaiveDateTime;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::Sha256;
use sqlx::PgConnection;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io::Read,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

/// Events a webhook can subscribe to.
pub const EVENTS: [&str; 15] = [
    "push",
    "branch.created",
    "branch.deleted",
    "tag.created",
    "release.created",
    "pull_request.opened",
    "pull_request.merged",
    "pull_request.closed",
    "file.added",
    "file.modified",
    "file.deleted",
    "file.moved",
    "task.finished",
    "automation.run.pending",
    "automation.run.finished",
];

/// Delay before attempt 2, 3, ...; after the last one the delivery is `failed`.
const RETRY_DELAYS: [i64; 5] = [60, 300, 1800, 7200, 43200];
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_COMMITS: usize = 100;
const BODY_LIMIT: usize = 2000;
/// A claimed delivery is not picked up again by another worker for this long.
const LEASE_SECONDS: i64 = 300;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/webhooks", get(list).post(create))
        .route(
            "/api/repositories/{key}/webhooks/{id}",
            get(read).put(update).delete(remove),
        )
        .route(
            "/api/repositories/{key}/webhooks/{id}/test",
            route_post(test),
        )
        .route(
            "/api/repositories/{key}/webhooks/{id}/deliveries",
            get(deliveries),
        )
        .route(
            "/api/repositories/{key}/webhooks/{id}/deliveries/{delivery}/redeliver",
            route_post(redeliver),
        )
}

// ---------------------------------------------------------------------------------- SSRF

fn private_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
}

fn private_v6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return private_v4(mapped);
    }
    let first = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || first & 0xfe00 == 0xfc00
        || first & 0xffc0 == 0xfe80
}

/// True for loopback, private, link-local and other non-public addresses.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => private_v4(ip),
        IpAddr::V6(ip) => private_v6(ip),
    }
}

fn forbidden_target(target: &str) -> ApiError {
    ApiError::new(
        400,
        "webhook_target_forbidden",
        format!(
            "Webhook target {target} is a private, loopback or link-local address; \
             set fullrepo.webhooks.allow_private to allow it"
        ),
    )
}

fn check_url(raw: &str, allow_private: bool) -> Result<Url> {
    let url = Url::parse(raw.trim())
        .map_err(|error| ApiError::validation("url", &format!("invalid URL: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ApiError::validation("url", "must be an http or https URL"));
    }
    let blocked = match url.host() {
        None => return Err(ApiError::validation("url", "must contain a host")),
        Some(Host::Ipv4(ip)) => is_private(ip.into()),
        Some(Host::Ipv6(ip)) => is_private(ip.into()),
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
    };
    if blocked && !allow_private {
        return Err(forbidden_target(url.host_str().unwrap_or_default()));
    }
    Ok(url)
}

/// Resolves the target and refuses non-public addresses at connect time, so a DNS name that
/// points inside the network (or changes after the webhook was saved) is caught as well.
pub(crate) struct Resolver {
    pub(crate) allow_private: bool,
}

impl ureq::Resolver for Resolver {
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        let addresses: Vec<_> = netloc.to_socket_addrs()?.collect();
        if self.allow_private {
            return Ok(addresses);
        }
        let allowed: Vec<_> = addresses
            .iter()
            .copied()
            .filter(|address| !is_private(address.ip()))
            .collect();
        if allowed.is_empty() && !addresses.is_empty() {
            return Err(std::io::Error::other(format!(
                "target {netloc} resolves to a private address"
            )));
        }
        Ok(allowed)
    }
}

// ---------------------------------------------------------------------------------- signing

pub fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(body);
    let digest = mac.finalize().into_bytes();
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256={hex}")
}

// ---------------------------------------------------------------------------------- model

#[derive(sqlx::FromRow)]
struct Hook {
    id: i64,
    url: String,
    secret_encrypted: Option<String>,
    events: Vec<String>,
    path_filter: Option<String>,
    branch_filter: Option<String>,
    enabled: bool,
    created_at: NaiveDateTime,
    updated_at: Option<NaiveDateTime>,
}

const HOOK_COLUMNS: &str =
    "id,url,secret_encrypted,events,path_filter,branch_filter,enabled,created_at,updated_at";

impl Hook {
    fn subscribes(&self, event: &str) -> bool {
        self.events.iter().any(|name| name == event)
    }

    fn matches_branch(&self, branch: &str) -> bool {
        match self.branch_filter.as_deref() {
            None | Some("") => true,
            Some(filter) => match filter.strip_suffix('*') {
                Some(prefix) => branch.starts_with(prefix),
                None => filter == branch,
            },
        }
    }

    fn matches_path(&self, path: &str) -> bool {
        self.path_filter
            .as_deref()
            .filter(|filter| !filter.is_empty())
            .is_none_or(|filter| path.starts_with(filter))
    }

    fn wire(&self, last: Option<Value>) -> Value {
        json!({"id":self.id,"url":self.url,"events":self.events,"pathFilter":self.path_filter,
            "branchFilter":self.branch_filter,"enabled":self.enabled,
            "hasSecret":self.secret_encrypted.is_some(),
            "createdAt":api_date::format(self.created_at),
            "updatedAt":self.updated_at.map(api_date::format),"lastDelivery":last})
    }
}

#[derive(sqlx::FromRow)]
struct Delivery {
    id: i64,
    guid: String,
    event: String,
    payload: String,
    status: String,
    attempts: i32,
    next_attempt_at: Option<NaiveDateTime>,
    response_code: Option<i32>,
    response_body: Option<String>,
    created_at: NaiveDateTime,
    delivered_at: Option<NaiveDateTime>,
}

const DELIVERY_COLUMNS: &str =
    "id,guid,event,payload::text AS payload,status,attempts,next_attempt_at,
    response_code,response_body,created_at,delivered_at";

impl Delivery {
    fn wire(&self) -> Value {
        json!({"id":self.id,"deliveryId":self.guid,"event":self.event,"status":self.status,
            "attempts":self.attempts,"nextAttemptAt":self.next_attempt_at.map(api_date::format),
            "responseCode":self.response_code,"responseBody":self.response_body,
            "createdAt":api_date::format(self.created_at),
            "deliveredAt":self.delivered_at.map(api_date::format),
            "payload":serde_json::from_str::<Value>(&self.payload).unwrap_or(Value::Null)})
    }
}

async fn find(state: &AppState, repo: i64, id: i64) -> Result<Hook> {
    sqlx::query_as(&format!(
        "SELECT {HOOK_COLUMNS} FROM fullrepo_webhooks WHERE repository_id=$1 AND id=$2"
    ))
    .bind(repo)
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| ApiError::new(404, "webhook_not_found", format!("Webhook not found: {id}")))
}

async fn last_delivery(state: &AppState, hook: i64) -> Result<Option<Value>> {
    let row: Option<(i64, String, Option<i32>, NaiveDateTime)> = sqlx::query_as(
        "SELECT id,status,response_code,created_at FROM fullrepo_webhook_deliveries
         WHERE webhook_id=$1 ORDER BY id DESC LIMIT 1",
    )
    .bind(hook)
    .fetch_optional(&state.pool)
    .await?;
    Ok(row.map(|(id, status, code, created)| {
        json!({"id":id,"status":status,"responseCode":code,"createdAt":api_date::format(created)})
    }))
}

// ---------------------------------------------------------------------------------- API

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edit {
    url: Option<String>,
    secret: Option<String>,
    events: Option<Vec<String>>,
    path_filter: Option<String>,
    branch_filter: Option<String>,
    enabled: Option<bool>,
}

fn clean_events(events: Vec<String>) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let events: Vec<_> = events
        .into_iter()
        .filter(|event| seen.insert(event.clone()))
        .collect();
    if events.is_empty() {
        return Err(ApiError::validation(
            "events",
            "at least one event is required",
        ));
    }
    if let Some(unknown) = events
        .iter()
        .find(|event| !EVENTS.contains(&event.as_str()))
    {
        return Err(ApiError::validation(
            "events",
            &format!("unknown event '{unknown}'"),
        ));
    }
    Ok(events)
}

fn clean_filter(value: Option<String>, field: &str, max: usize) -> Result<Option<String>> {
    let value = value.map(|value| value.trim().to_owned());
    if value
        .as_ref()
        .is_some_and(|value| value.encode_utf16().count() > max)
    {
        return Err(ApiError::validation(
            field,
            &format!("must not exceed {max} characters"),
        ));
    }
    Ok(value)
}

fn clean_secret(secret: Option<String>) -> Result<Option<String>> {
    if secret
        .as_ref()
        .is_some_and(|secret| secret.encode_utf16().count() > 255)
    {
        return Err(ApiError::validation(
            "secret",
            "must not exceed 255 characters",
        ));
    }
    Ok(secret)
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let hooks: Vec<Hook> = sqlx::query_as(&format!(
        "SELECT {HOOK_COLUMNS} FROM fullrepo_webhooks WHERE repository_id=$1 ORDER BY id"
    ))
    .bind(repo.id)
    .fetch_all(&state.pool)
    .await?;
    let mut wire = Vec::with_capacity(hooks.len());
    for hook in &hooks {
        wire.push(hook.wire(last_delivery(&state, hook.id).await?));
    }
    Ok(Json(json!({"webhooks":wire})))
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Edit>,
) -> Result<(StatusCode, Json<Value>)> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let url = input
        .url
        .filter(|url| !url.trim().is_empty())
        .ok_or_else(|| ApiError::validation("url", "is required"))?;
    if url.encode_utf16().count() > 1000 {
        return Err(ApiError::validation(
            "url",
            "must not exceed 1000 characters",
        ));
    }
    let url = check_url(&url, state.config.fullrepo.webhooks.allow_private)?;
    let events = clean_events(
        input
            .events
            .ok_or_else(|| ApiError::validation("events", "is required"))?,
    )?;
    let secret = clean_secret(input.secret)?
        .filter(|secret| !secret.is_empty())
        .map(|secret| state.master_key.encrypt(&secret))
        .transpose()?;
    let path_filter =
        clean_filter(input.path_filter, "pathFilter", 1024)?.filter(|value| !value.is_empty());
    let branch_filter =
        clean_filter(input.branch_filter, "branchFilter", 255)?.filter(|value| !value.is_empty());
    let hook: Hook = sqlx::query_as(&format!(
        "INSERT INTO fullrepo_webhooks (repository_id,url,secret_encrypted,events,path_filter,branch_filter,enabled,created_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING {HOOK_COLUMNS}"
    ))
    .bind(repo.id)
    .bind(url.as_str())
    .bind(secret)
    .bind(&events)
    .bind(path_filter)
    .bind(branch_filter)
    .bind(input.enabled.unwrap_or(true))
    .bind(now())
    .fetch_one(&state.pool)
    .await?;
    Ok((StatusCode::CREATED, Json(hook.wire(None))))
}

async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let hook = find(&state, repo.id, id).await?;
    Ok(Json(hook.wire(last_delivery(&state, id).await?)))
}

/// Partial update: absent fields keep their value, an empty `secret`, `pathFilter` or
/// `branchFilter` clears it.
async fn update(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(input): Input<Edit>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let hook = find(&state, repo.id, id).await?;
    let url = match input.url {
        Some(url) => {
            if url.encode_utf16().count() > 1000 {
                return Err(ApiError::validation(
                    "url",
                    "must not exceed 1000 characters",
                ));
            }
            check_url(&url, state.config.fullrepo.webhooks.allow_private)?.to_string()
        }
        None => hook.url.clone(),
    };
    let events = match input.events {
        Some(events) => clean_events(events)?,
        None => hook.events.clone(),
    };
    let secret = match clean_secret(input.secret)? {
        Some(secret) if secret.is_empty() => None,
        Some(secret) => Some(state.master_key.encrypt(&secret)?),
        None => hook.secret_encrypted.clone(),
    };
    let path_filter = match clean_filter(input.path_filter, "pathFilter", 1024)? {
        Some(value) => Some(value).filter(|value| !value.is_empty()),
        None => hook.path_filter.clone(),
    };
    let branch_filter = match clean_filter(input.branch_filter, "branchFilter", 255)? {
        Some(value) => Some(value).filter(|value| !value.is_empty()),
        None => hook.branch_filter.clone(),
    };
    let updated: Hook = sqlx::query_as(&format!(
        "UPDATE fullrepo_webhooks SET url=$2,secret_encrypted=$3,events=$4,path_filter=$5,
         branch_filter=$6,enabled=$7,updated_at=$8 WHERE id=$1 RETURNING {HOOK_COLUMNS}"
    ))
    .bind(id)
    .bind(url)
    .bind(secret)
    .bind(&events)
    .bind(path_filter)
    .bind(branch_filter)
    .bind(input.enabled.unwrap_or(hook.enabled))
    .bind(now())
    .fetch_one(&state.pool)
    .await?;
    Ok(Json(updated.wire(last_delivery(&state, id).await?)))
}

async fn remove(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<StatusCode> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    find(&state, repo.id, id).await?;
    sqlx::query("DELETE FROM fullrepo_webhooks WHERE id=$1")
        .bind(id)
        .execute(&state.pool)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Limit {
    limit: Option<i64>,
}

async fn deliveries(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Params(query): Params<Limit>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    find(&state, repo.id, id).await?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let rows: Vec<Delivery> = sqlx::query_as(&format!(
        "SELECT {DELIVERY_COLUMNS} FROM fullrepo_webhook_deliveries WHERE webhook_id=$1
         ORDER BY id DESC LIMIT $2"
    ))
    .bind(id)
    .bind(limit)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(
        json!({"deliveries":rows.iter().map(Delivery::wire).collect::<Vec<_>>()}),
    ))
}

async fn delivery(state: &AppState, id: i64) -> Result<Delivery> {
    Ok(sqlx::query_as(&format!(
        "SELECT {DELIVERY_COLUMNS} FROM fullrepo_webhook_deliveries WHERE id=$1"
    ))
    .bind(id)
    .fetch_one(&state.pool)
    .await?)
}

/// Sends a `ping` event right away (single attempt, no retries) and returns the delivery.
async fn test(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let hook = find(&state, repo.id, id).await?;
    let mut payload = json!({"repository":{"key":repo.key,"name":repo.name},"sender":who(&user),
        "hook":{"id":hook.id,"events":hook.events}});
    let mut conn = state.pool.acquire().await?;
    let created = enqueue(&mut conn, hook.id, "ping", &mut payload).await?;
    drop(conn);
    attempt(&state, created, false).await?;
    Ok(Json(delivery(&state, created).await?.wire()))
}

/// Queues a copy of an earlier delivery's payload and sends it right away.
async fn redeliver(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id, previous)): Path<(String, i64, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    find(&state, repo.id, id).await?;
    let old: Delivery = sqlx::query_as(&format!(
        "SELECT {DELIVERY_COLUMNS} FROM fullrepo_webhook_deliveries WHERE webhook_id=$1 AND id=$2"
    ))
    .bind(id)
    .bind(previous)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| {
        ApiError::new(
            404,
            "delivery_not_found",
            format!("Delivery not found: {previous}"),
        )
    })?;
    let mut payload: Value = serde_json::from_str(&old.payload).map_err(ApiError::internal)?;
    let mut conn = state.pool.acquire().await?;
    let created = enqueue(&mut conn, id, &old.event, &mut payload).await?;
    drop(conn);
    attempt(&state, created, true).await?;
    Ok(Json(delivery(&state, created).await?.wire()))
}

// ---------------------------------------------------------------------------------- queueing

fn who(user: &User) -> Value {
    json!({"uid":user.user_uid,"email":user.email,
        "name":user.display_name.as_deref().filter(|name| !name.trim().is_empty()).unwrap_or(&user.email)})
}

/// Inserts a pending delivery; stamps `event` and a fresh `deliveryId` into the payload.
async fn enqueue(
    conn: &mut PgConnection,
    hook: i64,
    event: &str,
    payload: &mut Value,
) -> Result<i64> {
    let guid = uuid::Uuid::new_v4().to_string();
    if let Some(object) = payload.as_object_mut() {
        let mut stamped = Map::new();
        stamped.insert("event".into(), event.into());
        stamped.insert("deliveryId".into(), guid.clone().into());
        stamped.extend(std::mem::take(object));
        stamped.insert("event".into(), event.into());
        stamped.insert("deliveryId".into(), guid.clone().into());
        *object = stamped;
    }
    let at = now();
    Ok(sqlx::query_scalar(
        "INSERT INTO fullrepo_webhook_deliveries
         (webhook_id,guid,event,payload,status,attempts,next_attempt_at,created_at)
         VALUES ($1,$2,$3,$4::jsonb,'pending',0,$5,$5) RETURNING id",
    )
    .bind(hook)
    .bind(guid)
    .bind(event)
    .bind(payload.to_string())
    .bind(at)
    .fetch_one(conn)
    .await?)
}

async fn enabled_hooks(conn: &mut PgConnection, repo: i64) -> Result<Vec<Hook>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {HOOK_COLUMNS} FROM fullrepo_webhooks WHERE repository_id=$1 AND enabled ORDER BY id"
    ))
    .bind(repo)
    .fetch_all(conn)
    .await?)
}

fn repository_json(repo: &Repository) -> Value {
    json!({"key":repo.key,"name":repo.name})
}

/// Queues `event` for every enabled webhook of the repository that subscribes to it and whose
/// branch filter accepts `branch` (when given). `extra` is merged into the payload.
async fn emit(
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    event: &str,
    branch: Option<&str>,
    extra: Value,
) -> Result<()> {
    for hook in enabled_hooks(conn, repo.id).await? {
        if !hook.subscribes(event) || branch.is_some_and(|branch| !hook.matches_branch(branch)) {
            continue;
        }
        let mut payload = json!({"repository":repository_json(repo),"sender":who(user)});
        if let (Some(target), Value::Object(extra)) = (payload.as_object_mut(), extra.clone()) {
            target.extend(extra);
        }
        enqueue(conn, hook.id, event, &mut payload).await?;
    }
    Ok(())
}

pub(crate) async fn automation(
    conn: &mut PgConnection,
    repository_id: i64,
    event: &str,
    branch: &str,
    mut payload: Value,
) -> Result<()> {
    for hook in enabled_hooks(conn, repository_id).await? {
        if hook.subscribes(event) && hook.matches_branch(branch) {
            enqueue(conn, hook.id, event, &mut payload).await?;
        }
    }
    Ok(())
}

pub async fn branch_created(
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    branch: &str,
    head: Option<&str>,
) -> Result<()> {
    emit(
        conn,
        repo,
        user,
        "branch.created",
        Some(branch),
        json!({"branch":branch,"head":head}),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn task_finished(
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    task_ref: &str,
    branch: &str,
    status: &str,
    token_id: i64,
    page_id: i64,
    version: i32,
    finished_at: &str,
) -> Result<()> {
    emit(
        conn,
        repo,
        user,
        "task.finished",
        Some(branch),
        json!({"taskRef":task_ref,"branch":branch,"status":status,"tokenId":token_id,
            "report":{"pageId":page_id,"version":version},"finishedAt":finished_at}),
    )
    .await
}

pub async fn branch_deleted(
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    branch: &str,
    head: Option<&str>,
) -> Result<()> {
    emit(
        conn,
        repo,
        user,
        "branch.deleted",
        Some(branch),
        json!({"branch":branch,"head":head}),
    )
    .await
}

pub async fn tag_created(
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    name: &str,
    commit: &str,
    message: Option<&str>,
) -> Result<()> {
    emit(
        conn,
        repo,
        user,
        "tag.created",
        None,
        json!({"tag":name,"commitId":commit,"message":message}),
    )
    .await
}

pub async fn release_created(
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    release: Value,
) -> Result<()> {
    emit(
        conn,
        repo,
        user,
        "release.created",
        Some(&repo.default_branch),
        json!({"release":release}),
    )
    .await
}

/// `event` is `pull_request.opened`, `pull_request.merged` or `pull_request.closed`; the
/// target branch is matched against the branch filter.
pub async fn pull_request(
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    event: &str,
    pull: Value,
) -> Result<()> {
    let target = pull["targetBranch"].as_str().map(str::to_owned);
    emit(
        conn,
        repo,
        user,
        event,
        target.as_deref(),
        json!({"pullRequest":pull}),
    )
    .await
}

// ---------------------------------------------------------------------------------- file diff

#[derive(Debug, PartialEq)]
pub struct FileChange {
    pub change: &'static str,
    pub path: String,
    pub old_path: Option<String>,
    pub hash: Option<String>,
    pub old_hash: Option<String>,
}

type Files = BTreeMap<String, Option<String>>;

/// Compares two file maps. A blob hash removed at one path and added at another is a move.
pub fn diff(old: &Files, new: &Files) -> Vec<FileChange> {
    let mut added = Vec::new();
    let mut changes = Vec::new();
    for (path, hash) in new {
        match old.get(path) {
            None => added.push((path, hash)),
            Some(previous) if previous != hash => changes.push(FileChange {
                change: "modified",
                path: path.clone(),
                old_path: None,
                hash: hash.clone(),
                old_hash: previous.clone(),
            }),
            Some(_) => {}
        }
    }
    let mut removed: Vec<_> = old
        .iter()
        .filter(|(path, _)| !new.contains_key(*path))
        .collect();
    let mut by_hash: HashMap<&str, VecDeque<usize>> = HashMap::new();
    for (index, (_, hash)) in removed.iter().enumerate() {
        if let Some(hash) = hash {
            by_hash.entry(hash).or_default().push_back(index);
        }
    }
    let mut moved_from = HashSet::new();
    for (path, hash) in added {
        let source = hash
            .as_deref()
            .and_then(|hash| by_hash.get_mut(hash))
            .and_then(VecDeque::pop_front);
        match source {
            Some(index) => {
                moved_from.insert(index);
                changes.push(FileChange {
                    change: "moved",
                    path: path.clone(),
                    old_path: Some(removed[index].0.clone()),
                    hash: hash.clone(),
                    old_hash: hash.clone(),
                });
            }
            None => changes.push(FileChange {
                change: "added",
                path: path.clone(),
                old_path: None,
                hash: hash.clone(),
                old_hash: None,
            }),
        }
    }
    for (index, (path, hash)) in removed.drain(..).enumerate() {
        if !moved_from.contains(&index) {
            changes.push(FileChange {
                change: "deleted",
                path: path.clone(),
                old_path: None,
                hash: None,
                old_hash: hash.clone(),
            });
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    changes
}

async fn files_at(conn: &mut PgConnection, repo: i64, id: Option<&str>) -> Result<Files> {
    let Some(id) = id else {
        return Ok(Files::new());
    };
    Ok(crate::browse::load_commit(&mut *conn, repo, id)
        .await?
        .map(|commit| commit.files)
        .unwrap_or_default())
}

async fn sizes(
    conn: &mut PgConnection,
    repo: i64,
    changes: &[FileChange],
) -> Result<HashMap<String, i64>> {
    let hashes: Vec<&str> = changes
        .iter()
        .filter_map(|change| change.hash.as_deref().or(change.old_hash.as_deref()))
        .collect();
    if hashes.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT hash,content_size FROM fullrepo_blobs WHERE repository_id=$1 AND hash=ANY($2)",
    )
    .bind(repo)
    .bind(&hashes)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(hash, size)| Some((hash, size?)))
        .collect())
}

fn file_json(change: &FileChange, sizes: &HashMap<String, i64>) -> Value {
    let mut file = Map::new();
    file.insert("change".into(), change.change.into());
    file.insert("path".into(), change.path.clone().into());
    if let Some(old) = &change.old_path {
        file.insert("oldPath".into(), old.clone().into());
    }
    if let Some(hash) = &change.hash {
        file.insert("blobHash".into(), hash.clone().into());
    }
    if let Some(hash) = &change.old_hash {
        file.insert("oldBlobHash".into(), hash.clone().into());
    }
    if let Some(size) = change
        .hash
        .as_deref()
        .or(change.old_hash.as_deref())
        .and_then(|hash| sizes.get(hash))
    {
        file.insert("size".into(), (*size).into());
    }
    Value::Object(file)
}

// ---------------------------------------------------------------------------------- push

async fn commit_list(
    state: &AppState,
    conn: &mut PgConnection,
    repo: i64,
    before: Option<&str>,
    after: &str,
    fresh: Option<&[Snapshot]>,
) -> Result<Vec<Value>> {
    let snapshots: Vec<Snapshot> = match fresh {
        Some(fresh) => fresh.to_vec(),
        None => {
            let graph = Graph::load(conn, repo).await?;
            let wants = [after.to_owned()];
            let haves: Vec<String> = before.map(str::to_owned).into_iter().collect();
            let order: Vec<String> = graph
                .topo_missing(&wants, &haves)
                .into_iter()
                .map(str::to_owned)
                .collect();
            let rows: Vec<Stored> = sqlx::query_as(&format!(
                "{} WHERE repository_id=$1 AND commit_id=ANY($2)",
                commits::SELECT
            ))
            .bind(repo)
            .bind(&order)
            .fetch_all(&mut *conn)
            .await?;
            let mut by_id: HashMap<_, _> = rows
                .into_iter()
                .map(|row| (row.commit_id.clone(), row))
                .collect();
            order
                .iter()
                .filter_map(|id| by_id.remove(id))
                .map(Stored::snapshot)
                .collect::<Result<_>>()?
        }
    };
    let skip = snapshots.len().saturating_sub(MAX_COMMITS);
    let wire = snapshots
        .into_iter()
        .skip(skip)
        .map(|commit| {
            json!({"id":commit.id,"message":commit.message,"timestamp":commit.timestamp,
                "authorUid":commit.author_uid})
        })
        .collect::<Vec<_>>();
    let annotated = authors::annotate(&state.pool, Value::Array(wire)).await?;
    Ok(annotated
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut commit| {
            for field in ["authorName", "authorEmail"] {
                if commit.get(field).is_none() {
                    commit[field] = Value::Null;
                }
            }
            commit
        })
        .collect())
}

/// Queues `push` / `file.*` deliveries for a branch head that moved from `before` to `after`.
/// `fresh` are the commits the action created or received, when the caller has them.
#[allow(clippy::too_many_arguments)]
pub async fn push(
    state: &AppState,
    conn: &mut PgConnection,
    repo: &Repository,
    user: &User,
    branch: &str,
    before: Option<&str>,
    after: &str,
    fresh: Option<&[Snapshot]>,
) -> Result<()> {
    if before == Some(after) {
        return Ok(());
    }
    let hooks: Vec<Hook> = enabled_hooks(conn, repo.id)
        .await?
        .into_iter()
        .filter(|hook| {
            hook.matches_branch(branch)
                && hook
                    .events
                    .iter()
                    .any(|event| event == "push" || event.starts_with("file."))
        })
        .collect();
    if hooks.is_empty() {
        return Ok(());
    }
    // A branch that did not exist yet is compared with the commit it was forked from.
    let base = match (before, fresh) {
        (Some(before), _) => Some(before.to_owned()),
        (None, Some(fresh)) => {
            let ids: HashSet<&str> = fresh.iter().map(|commit| commit.id.as_str()).collect();
            fresh
                .iter()
                .flat_map(Snapshot::parents)
                .find(|parent| !ids.contains(parent))
                .map(str::to_owned)
        }
        (None, None) => None,
    };
    let old = files_at(conn, repo.id, base.as_deref()).await?;
    let new = files_at(conn, repo.id, Some(after)).await?;
    let changes = diff(&old, &new);
    let sizes = sizes(conn, repo.id, &changes).await?;
    let commits = commit_list(state, conn, repo.id, before, after, fresh).await?;
    for hook in hooks {
        let wants_push = hook.subscribes("push");
        let selected: Vec<&FileChange> = changes
            .iter()
            .filter(|change| {
                hook.matches_path(&change.path)
                    || change
                        .old_path
                        .as_deref()
                        .is_some_and(|old| hook.matches_path(old))
            })
            .filter(|change| wants_push || hook.subscribes(&format!("file.{}", change.change)))
            .collect();
        let path_scoped = hook.path_filter.as_deref().is_some_and(|f| !f.is_empty());
        if selected.is_empty() && (!wants_push || path_scoped) {
            continue;
        }
        let event = if wants_push {
            "push".to_owned()
        } else {
            let mut kinds: Vec<&str> = selected.iter().map(|change| change.change).collect();
            kinds.sort_by_key(|kind| {
                ["moved", "added", "modified", "deleted"]
                    .iter()
                    .position(|name| name == kind)
            });
            format!("file.{}", kinds[0])
        };
        let mut payload = json!({"repository":repository_json(repo),"branch":branch,
            "before":before,"after":after,"pusher":who(user),"commits":commits,
            "files":selected.iter().map(|change| file_json(change, &sizes)).collect::<Vec<_>>()});
        enqueue(conn, hook.id, &event, &mut payload).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------- sending

fn truncate(text: &str) -> String {
    text.chars().take(BODY_LIMIT).collect()
}

/// POSTs one delivery. Returns the status code (when a response arrived) and the response
/// body or the transport error.
fn send_request(
    url: &str,
    event: &str,
    guid: &str,
    body: &str,
    secret: Option<&str>,
    allow_private: bool,
) -> (Option<u16>, String) {
    let agent = ureq::AgentBuilder::new()
        .timeout(TIMEOUT)
        .redirects(0)
        .resolver(Resolver { allow_private })
        .user_agent("FullRepo-Webhook")
        .build();
    let mut request = agent
        .post(url)
        .set("Content-Type", "application/json")
        .set("X-FullRepo-Event", event)
        .set("X-FullRepo-Delivery", guid);
    if let Some(secret) = secret {
        request = request.set("X-FullRepo-Signature", &sign(secret, body.as_bytes()));
    }
    let response = match request.send_string(body) {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => return (None, truncate(&error.to_string())),
    };
    let status = response.status();
    let mut bytes = Vec::new();
    let _ = response
        .into_reader()
        .take(16 * 1024)
        .read_to_end(&mut bytes);
    (Some(status), truncate(&String::from_utf8_lossy(&bytes)))
}

#[derive(sqlx::FromRow)]
struct Pending {
    guid: String,
    event: String,
    payload: String,
    attempts: i32,
    url: String,
    secret_encrypted: Option<String>,
    enabled: bool,
}

/// Makes one delivery attempt and records the outcome. With `retry`, a failure is rescheduled
/// (1m, 5m, 30m, 2h, 12h) until the delays run out; without it the delivery fails at once.
async fn attempt(state: &AppState, id: i64, retry: bool) -> Result<()> {
    let row: Option<Pending> = sqlx::query_as(
        "SELECT d.guid,d.event,d.payload::text AS payload,d.attempts,w.url,w.secret_encrypted,w.enabled
         FROM fullrepo_webhook_deliveries d JOIN fullrepo_webhooks w ON w.id=d.webhook_id
         WHERE d.id=$1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(Pending {
        guid,
        event,
        payload,
        attempts,
        url,
        secret_encrypted: secret,
        enabled,
    }) = row
    else {
        return Ok(());
    };
    let (code, response) = if enabled || event == "ping" {
        let secret = secret
            .as_deref()
            .map(|value| state.master_key.decrypt(value))
            .transpose()?;
        let allow_private = state.config.fullrepo.webhooks.allow_private;
        tokio::task::spawn_blocking(move || {
            send_request(
                &url,
                &event,
                &guid,
                &payload,
                secret.as_deref(),
                allow_private,
            )
        })
        .await
        .map_err(ApiError::internal)?
    } else {
        (None, "webhook is disabled".to_owned())
    };
    let attempts = attempts + 1;
    let success = code.is_some_and(|code| (200..300).contains(&code));
    let at = now();
    let (status, next) = if success {
        ("ok", None)
    } else if retry && enabled && (attempts as usize) <= RETRY_DELAYS.len() {
        let delay = RETRY_DELAYS[attempts as usize - 1];
        ("pending", Some(at + chrono::Duration::seconds(delay)))
    } else {
        ("failed", None)
    };
    sqlx::query(
        "UPDATE fullrepo_webhook_deliveries SET status=$2,attempts=$3,next_attempt_at=$4,
         response_code=$5,response_body=$6,delivered_at=$7 WHERE id=$1",
    )
    .bind(id)
    .bind(status)
    .bind(attempts)
    .bind(next)
    .bind(code.map(i32::from))
    .bind(response)
    .bind(success.then_some(at))
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Sends every delivery that is due. Returns how many attempts were made.
pub async fn deliver_due(state: &AppState) -> Result<usize> {
    let mut total = 0;
    loop {
        let at = now();
        let ids: Vec<i64> = sqlx::query_scalar(
            "UPDATE fullrepo_webhook_deliveries SET next_attempt_at=$2 WHERE id IN (
                SELECT id FROM fullrepo_webhook_deliveries
                WHERE status='pending' AND next_attempt_at<=$1
                ORDER BY next_attempt_at,id LIMIT 20 FOR UPDATE SKIP LOCKED) RETURNING id",
        )
        .bind(at)
        .bind(at + chrono::Duration::seconds(LEASE_SECONDS))
        .fetch_all(&state.pool)
        .await?;
        if ids.is_empty() {
            return Ok(total);
        }
        total += ids.len();
        let results =
            futures_util::future::join_all(ids.iter().map(|id| attempt(state, *id, true))).await;
        for error in results.into_iter().filter_map(std::result::Result::err) {
            tracing::warn!(?error, "webhook delivery failed to record");
        }
    }
}

/// Background worker, started next to the GC in `main`.
pub async fn run(state: AppState, stop: CancellationToken) -> anyhow::Result<()> {
    let config = &state.config.fullrepo.webhooks;
    if !config.enabled {
        return Ok(());
    }
    let mut tick = tokio::time::interval(duration(&config.poll_interval)?);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            _ = tick.tick() => {}
        }
        if let Err(error) = deliver_due(&state).await {
            tracing::warn!(?error, "webhook delivery sweep failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(entries: &[(&str, &str)]) -> Files {
        entries
            .iter()
            .map(|(path, hash)| ((*path).to_owned(), Some((*hash).to_owned())))
            .collect()
    }

    #[test]
    fn hmac_matches_rfc_4231_case_2() {
        assert_eq!(
            sign("Jefe", b"what do ya want for nothing?"),
            "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn diff_detects_moves_and_plain_changes() {
        let old = files(&[
            ("a.txt", "h1"),
            ("b.txt", "h2"),
            ("c.txt", "h3"),
            ("d.txt", "h4"),
        ]);
        let new = files(&[
            ("docs/a.txt", "h1"),
            ("b.txt", "h2x"),
            ("d.txt", "h4"),
            ("e.txt", "h5"),
        ]);
        let changes = diff(&old, &new);
        let summary: Vec<_> = changes
            .iter()
            .map(|c| (c.change, c.path.as_str(), c.old_path.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("modified", "b.txt", None),
                ("deleted", "c.txt", None),
                ("moved", "docs/a.txt", Some("a.txt")),
                ("added", "e.txt", None),
            ]
        );
    }

    #[test]
    fn private_addresses_are_recognised() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "172.16.5.5",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700::1111"] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
    }
}
