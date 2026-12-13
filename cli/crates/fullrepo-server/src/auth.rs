//! Request authentication.
//!
//! Three credentials identify a caller, all resolving to a row in `fullrepo_users`:
//! * `Authorization: Bearer <JWT>` issued by Keycloak for the API or MCP, depending on the route;
//! * the `fr_session` cookie of the web login (see `web_auth`);
//! * a personal or task token, via `Bearer fr_<token>` or Basic with an email/UID and token
//!   as the password. Personal tokens can only be minted by callers signed in through SSO.
//!
//! Keycloak says who the caller is; what they may do is decided from FullRepo's own tables.

use crate::{
    audit,
    error::{ApiError, Input, Result},
    oidc::Identity,
    web_auth, AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::{header, HeaderMap, Method, StatusCode},
    routing::{delete, get, post},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use chrono::{Duration, NaiveDateTime, Utc};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

/// How the caller proved who they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    /// Keycloak access token in `Authorization: Bearer`.
    Bearer,
    /// Server-side web session (cookie).
    Session,
    /// A personal or task token (`fr_...`, Basic or Bearer).
    Pat,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorKind {
    Human,
    Ai,
}

impl ActorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Ai => "ai",
        }
    }
}

pub fn token_identity(
    kind: Option<&str>,
    default: ActorKind,
    agent: Option<String>,
) -> Result<(ActorKind, Option<String>)> {
    let kind = match kind {
        None => default,
        Some("human") => ActorKind::Human,
        Some("ai") => ActorKind::Ai,
        Some(_) => return Err(ApiError::validation("kind", "Use human or ai")),
    };
    let agent = agent
        .map(|value| {
            if kind != ActorKind::Ai {
                return Err(ApiError::validation(
                    "agent",
                    "Only AI tokens may have an agent",
                ));
            }
            let trimmed = value.trim();
            if !(1..=100).contains(&trimmed.chars().count()) || value.chars().any(char::is_control)
            {
                return Err(ApiError::validation(
                    "agent",
                    "Use 1–100 characters without control characters",
                ));
            }
            Ok(trimmed.to_owned())
        })
        .transpose()?;
    Ok((kind, agent))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub user_id: i64,
    pub user_uid: String,
    pub email: String,
    pub display_name: Option<String>,
    pub is_admin: bool,
    pub token_id: Option<i64>,
    #[serde(skip)]
    pub(crate) credential_fingerprint: Option<Vec<u8>>,
    #[serde(skip)]
    pub token_name: Option<String>,
    #[serde(skip)]
    pub token_prefix: Option<String>,
    pub actor_kind: ActorKind,
    pub agent: Option<String>,
    #[serde(skip)]
    pub task_repository_id: Option<i64>,
    #[serde(skip)]
    pub task_branch: Option<String>,
    pub auth_method: Via,
    /// Keycloak bearer: the token's `exp` (not the token). Batches refuse new steps after it.
    #[serde(skip)]
    pub(crate) auth_expires_at: Option<NaiveDateTime>,
    /// Web session: the session row id (not the cookie). Batches re-check the row before each step.
    #[serde(skip)]
    pub(crate) session_id: Option<i64>,
}

impl User {
    /// Task tokens bound to a task branch may only move that branch head.
    pub fn require_task_branch(&self, branch: &str) -> Result<()> {
        match self.task_branch.as_deref() {
            Some(allowed) if allowed != branch => Err(ApiError::new(
                403,
                "task_branch_only",
                format!("This task token may only change the branch {allowed}"),
            )),
            _ => Ok(()),
        }
    }

    /// Operations that are not a head move of the task branch (tags, other branches).
    pub fn forbid_outside_task_branch(&self) -> Result<()> {
        match self.task_branch.as_deref() {
            Some(allowed) => Err(ApiError::new(
                403,
                "task_branch_only",
                format!("This task token may only change the branch {allowed}"),
            )),
            None => Ok(()),
        }
    }
}

pub fn now() -> NaiveDateTime {
    Utc::now().naive_utc()
}

/// Routes behind the authentication middleware.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/auth/self", get(current_user))
        .route("/api/auth/tokens", post(create_token).get(list_tokens))
        .route("/api/auth/tokens/{token_id}", delete(revoke_token))
}

/// Routes that need no credentials.
pub fn public_routes() -> Router<AppState> {
    Router::new().route("/api/auth/config", get(auth_config))
}

pub fn unauthorized() -> ApiError {
    ApiError::new(401, "unauthorized", "Unauthorized")
}

pub async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
    audience: &str,
    required_scope: Option<&str>,
) -> Result<User> {
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    else {
        if headers.contains_key(header::AUTHORIZATION) {
            return Err(unauthorized());
        }
        return match web_auth::cookie(headers, web_auth::SESSION_COOKIE) {
            Some(cookie) => {
                let mut user =
                    web_auth::authenticate_session(state, headers, method, &cookie).await?;
                user.credential_fingerprint = Some(Sha256::digest(cookie.as_bytes()).to_vec());
                Ok(user)
            }
            None => Err(unauthorized()),
        };
    };
    let Some((scheme, encoded)) = value.split_once(' ') else {
        return Err(unauthorized());
    };
    if scheme.eq_ignore_ascii_case("bearer") {
        let token = encoded.trim();
        if token.starts_with("fr_") {
            return authenticate_token(state, None, token).await;
        }
        let claims = state.oidc.validate_access(token, audience).await?;
        let identity = claims.identity()?;
        if let Some(required) = required_scope {
            let scope = match claims.scope.as_ref() {
                Some(value) => value.as_str().ok_or_else(unauthorized)?,
                None => "",
            };
            if !scope.split(' ').any(|scope| scope == required) {
                return Err(ApiError::new(
                    403,
                    "insufficient_scope",
                    "MCP scope is required",
                ));
            }
            let agent = claims
                .azp
                .as_deref()
                .map(str::trim)
                .filter(|azp| !azp.is_empty() && !azp.chars().any(char::is_control))
                .unwrap_or("oauth");
            let mut user = provision(state, &identity, Via::Bearer).await?;
            user.credential_fingerprint = Some(Sha256::digest(token.as_bytes()).to_vec());
            user.auth_expires_at = claims
                .exp
                .and_then(|exp| chrono::DateTime::from_timestamp(exp, 0))
                .map(|time| time.naive_utc());
            user.actor_kind = ActorKind::Ai;
            user.agent = Some(agent.chars().take(100).collect());
            return Ok(user);
        }
        let mut user = provision(state, &identity, Via::Bearer).await?;
        user.credential_fingerprint = Some(Sha256::digest(token.as_bytes()).to_vec());
        user.auth_expires_at = claims
            .exp
            .and_then(|exp| chrono::DateTime::from_timestamp(exp, 0))
            .map(|time| time.naive_utc());
        return Ok(user);
    }
    if !scheme.eq_ignore_ascii_case("basic") {
        return Err(unauthorized());
    }
    let decoded = STANDARD.decode(encoded).map_err(|_| unauthorized())?;
    let credentials = std::str::from_utf8(&decoded).map_err(|_| unauthorized())?;
    let (identifier, token) = credentials.split_once(':').ok_or_else(unauthorized)?;
    authenticate_token(state, Some(identifier), token).await
}

async fn authenticate_token(
    state: &AppState,
    identifier: Option<&str>,
    token: &str,
) -> Result<User> {
    if !token.starts_with("fr_") {
        return Err(unauthorized());
    }

    let candidates = sqlx::query_as::<_, TokenCandidate>(
        "SELECT u.id AS user_id, u.user_uid, u.email, u.display_name, u.is_admin,
                t.id AS token_id, t.token_hash, t.repository_id, t.token_name, t.token_prefix, t.kind, t.agent, t.task_branch
         FROM fullrepo_users u JOIN fullrepo_user_tokens t ON t.user_id = u.id
         WHERE ($1::text IS NULL OR u.email = lower($1) OR u.user_uid = $1) AND u.is_active
           AND t.token_prefix = $2 AND NOT t.is_revoked AND (t.expires_at IS NULL OR t.expires_at > $3)",
    ).bind(identifier).bind(token_prefix(token)).bind(now()).fetch_all(&state.pool).await?;
    for candidate in candidates {
        if verify_token(token.to_owned(), &candidate.token_hash).await? {
            let updated = sqlx::query(
                "UPDATE fullrepo_user_tokens t SET last_used_at = $2
                 WHERE id = $1 AND NOT is_revoked AND (expires_at IS NULL OR expires_at > $2)
                   AND NOT EXISTS (SELECT 1 FROM fullrepo_token_lineage(t.parent_token_id)
                                   WHERE is_revoked OR expires_at <= $2)",
            )
            .bind(candidate.token_id)
            .bind(now())
            .execute(&state.pool)
            .await?;
            if updated.rows_affected() == 1 {
                return Ok(User {
                    user_id: candidate.user_id,
                    user_uid: candidate.user_uid,
                    email: candidate.email,
                    display_name: candidate.display_name,
                    is_admin: candidate.is_admin,
                    token_id: Some(candidate.token_id),
                    credential_fingerprint: None,
                    token_name: Some(candidate.token_name),
                    token_prefix: Some(candidate.token_prefix),
                    actor_kind: if candidate.kind == "ai" {
                        ActorKind::Ai
                    } else {
                        ActorKind::Human
                    },
                    agent: candidate.agent,
                    task_repository_id: candidate.repository_id,
                    task_branch: candidate.task_branch,
                    auth_method: Via::Pat,
                    auth_expires_at: None,
                    session_id: None,
                });
            }
        }
    }
    Err(unauthorized())
}

#[derive(sqlx::FromRow)]
struct TokenCandidate {
    user_id: i64,
    user_uid: String,
    email: String,
    display_name: Option<String>,
    is_admin: bool,
    token_id: i64,
    token_hash: String,
    token_name: String,
    token_prefix: String,
    kind: String,
    agent: Option<String>,
    repository_id: Option<i64>,
    task_branch: Option<String>,
}

#[derive(sqlx::FromRow)]
struct UserRow {
    id: i64,
    user_uid: String,
    email: String,
    display_name: Option<String>,
    is_active: bool,
    email_verified: bool,
    is_admin: bool,
}

const USER_COLUMNS: &str = "id,user_uid,email,display_name,is_active,email_verified,is_admin";

/// Just-in-time provisioning: maps a verified token identity (`sub` = `user_uid`) to its
/// `fullrepo_users` row, creating it on the first request and refreshing email and name on
/// later ones. Pending email invitations are bound when the email is (newly) verified.
pub async fn provision(state: &AppState, identity: &Identity, via: Via) -> Result<User> {
    let seed_admin = identity.email_verified
        && state
            .config
            .fullrepo
            .auth
            .bootstrap_admins
            .iter()
            .any(|email| email.trim().eq_ignore_ascii_case(&identity.email));
    let existing: Option<UserRow> = sqlx::query_as(&format!(
        "SELECT {USER_COLUMNS} FROM fullrepo_users WHERE user_uid = $1"
    ))
    .bind(&identity.sub)
    .fetch_optional(&state.pool)
    .await?;
    let (row, bind_invites) = match existing {
        Some(row) => {
            if !row.is_active {
                return Err(ApiError::new(
                    401,
                    "account_disabled",
                    "This account is disabled",
                ));
            }
            let name = identity.name.clone().or(row.display_name.clone());
            let unchanged = row.email == identity.email
                && row.email_verified == identity.email_verified
                && row.display_name == name
                && (row.is_admin || !seed_admin);
            let bind =
                identity.email_verified && (!row.email_verified || row.email != identity.email);
            if unchanged {
                (row, false)
            } else {
                let updated = sqlx::query_as(&format!(
                    "UPDATE fullrepo_users SET email=$2,email_verified=$3,display_name=$4,
                     is_admin=is_admin OR $5,updated_at=$6 WHERE id=$1 RETURNING {USER_COLUMNS}"
                ))
                .bind(row.id)
                .bind(&identity.email)
                .bind(identity.email_verified)
                .bind(name)
                .bind(seed_admin)
                .bind(now())
                .fetch_one(&state.pool)
                .await
                .map_err(email_conflict)?;
                (updated, bind)
            }
        }
        None => {
            let row = sqlx::query_as(&format!(
                "INSERT INTO fullrepo_users
                 (user_uid,email,display_name,is_active,email_verified,is_admin,created_at)
                 VALUES ($1,$2,$3,true,$4,$5,$6)
                 ON CONFLICT (user_uid) DO UPDATE SET updated_at=excluded.created_at
                 RETURNING {USER_COLUMNS}"
            ))
            .bind(&identity.sub)
            .bind(&identity.email)
            .bind(&identity.name)
            .bind(identity.email_verified)
            .bind(seed_admin)
            .bind(now())
            .fetch_one(&state.pool)
            .await
            .map_err(email_conflict)?;
            (row, identity.email_verified)
        }
    };
    if bind_invites {
        bind_pending_invites(&state.pool, row.id, &row.email).await?;
    }
    Ok(User {
        user_id: row.id,
        user_uid: row.user_uid,
        email: row.email,
        display_name: row.display_name,
        is_admin: row.is_admin,
        token_id: None,
        credential_fingerprint: None,
        token_name: None,
        token_prefix: None,
        actor_kind: ActorKind::Human,
        agent: None,
        task_repository_id: None,
        task_branch: None,
        auth_method: via,
        auth_expires_at: None,
        session_id: None,
    })
}

fn email_conflict(error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|error| error.is_unique_violation())
    {
        return ApiError::new(
            409,
            "email_conflict",
            "Another account already uses this email address",
        );
    }
    error.into()
}

/// Turns invitations sent to a now-verified email into repository memberships.
async fn bind_pending_invites(pool: &PgPool, user_id: i64, email: &str) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO fullrepo_repo_permissions
         (repository_id,user_id,can_read,can_pull,can_push,can_create_branch,can_delete_branch,
          can_merge,can_create_tag,can_delete_tag,can_manage_repo,can_bypass_task_policy,created_at)
         SELECT repository_id,$1,can_read,can_pull,can_push,can_create_branch,can_delete_branch,
          can_merge,can_create_tag,can_delete_tag,can_manage_repo,can_bypass_task_policy,$3
         FROM fullrepo_pending_invites WHERE email=$2
         ON CONFLICT (user_id,repository_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(email)
    .bind(now())
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM fullrepo_pending_invites WHERE email=$1")
        .bind(email)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Tokens whose bcrypt check already succeeded: SHA-256 of the raw token → the stored bcrypt hash it
/// matched. Only the bcrypt comparison is skipped; the stored hash must still be identical, and the
/// database query decides revocation, expiry and lineage on every request. A raw token is 256 random
/// bits, so its SHA-256 cannot be reversed. Process-local and bounded.
static VERIFIED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<[u8; 32], String>>,
> = std::sync::LazyLock::new(Default::default);
const VERIFIED_LIMIT: usize = 10_000;

async fn verify_token(raw: String, hash: &str) -> Result<bool> {
    if raw.len() > 72 {
        return Ok(false);
    }
    let digest: [u8; 32] = Sha256::digest(raw.as_bytes()).into();
    let cached = |verified: &std::collections::HashMap<[u8; 32], String>| {
        verified.get(&digest).is_some_and(|known| known == hash)
    };
    if cached(&VERIFIED.lock().unwrap_or_else(|e| e.into_inner())) {
        return Ok(true);
    }
    let stored = hash.to_owned();
    let valid = tokio::task::spawn_blocking(move || bcrypt::verify(raw, &stored))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    if valid {
        let mut verified = VERIFIED.lock().unwrap_or_else(|e| e.into_inner());
        if verified.len() >= VERIFIED_LIMIT {
            verified.clear();
        }
        verified.insert(digest, hash.to_owned());
    }
    Ok(valid)
}

async fn hash_token(raw: String) -> Result<String> {
    if raw.len() > 72 {
        return Err(ApiError::bad("token cannot be more than 72 bytes"));
    }
    tokio::task::spawn_blocking(move || bcrypt::hash_with_result(raw, 10))
        .await
        .map_err(ApiError::internal)?
        .map(|hash| hash.format_for_version(bcrypt::Version::TwoA))
        .map_err(ApiError::internal)
}

pub fn random_token() -> Result<String> {
    let mut random = [0; 32];
    OsRng
        .try_fill_bytes(&mut random)
        .map_err(ApiError::internal)?;
    Ok(URL_SAFE_NO_PAD.encode(random))
}

fn token_prefix(raw: &str) -> String {
    raw.chars().take(10).collect()
}

pub(crate) async fn generate_token() -> Result<(String, String, String)> {
    let raw = format!("fr_{}", random_token()?);
    let prefix = token_prefix(&raw);
    let hash = hash_token(raw.clone()).await?;
    Ok((raw, prefix, hash))
}

async fn current_user(Extension(user): Extension<User>) -> Json<User> {
    Json(user)
}

/// What a client needs to start a login without hard-coding the identity provider.
async fn auth_config(State(state): State<AppState>) -> Json<Value> {
    let auth = &state.config.fullrepo.auth;
    Json(json!({
        "issuer": auth.issuer,
        "audience": auth.audience,
        "cliClientId": auth.cli_client_id,
        "scopes": "openid profile email",
        "authorizationEndpoint": state.oidc.public_endpoint("auth"),
        "tokenEndpoint": state.oidc.public_endpoint("token"),
        "deviceAuthorizationEndpoint": state.oidc.public_endpoint("auth/device"),
        "loginUrl": "/auth/login",
        "logoutUrl": "/auth/logout",
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenRequest {
    token_name: Option<String>,
    expires_in_days: Option<i32>,
    kind: Option<String>,
    agent: Option<String>,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct TokenSummary {
    id: i64,
    kind: String,
    agent: Option<String>,
    token_name: String,
    token_prefix: String,
    #[serde(serialize_with = "crate::api_date::optional")]
    expires_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "crate::api_date::required")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "crate::api_date::optional")]
    last_used_at: Option<NaiveDateTime>,
    #[sqlx(rename = "is_revoked")]
    revoked: bool,
}

async fn new_token(pool: &PgPool, user: &User, input: TokenRequest) -> Result<Value> {
    let name = input
        .token_name
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| ApiError::validation("tokenName", "Token name is required"))?;
    if !(3..=100).contains(&name.encode_utf16().count()) {
        return Err(ApiError::validation(
            "tokenName",
            "Token name must be between 3 and 100 characters",
        ));
    }
    if let Some(days) = input.expires_in_days {
        if !(1..=3650).contains(&days) {
            return Err(ApiError::validation(
                "expiresInDays",
                "Expiration must be between 1 and 3650 days",
            ));
        }
    }
    let (kind, agent) = token_identity(input.kind.as_deref(), ActorKind::Human, input.agent)?;
    let (raw_token, prefix, hash) = generate_token().await?;
    let created = now();
    let expires = input
        .expires_in_days
        .map(|days| {
            created
                .checked_add_signed(Duration::days(i64::from(days)))
                .ok_or_else(|| ApiError::bad("Expiration out of range"))
        })
        .transpose()?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fullrepo_user_tokens (user_id,token_name,token_hash,token_prefix,created_at,expires_at,is_revoked,kind,agent)
         VALUES ($1,$2,$3,$4,$5,$6,false,$7,$8) RETURNING id",
    ).bind(user.user_id).bind(&name).bind(hash).bind(&prefix).bind(created).bind(expires)
    .bind(kind.as_str()).bind(&agent).fetch_one(pool).await?;
    let expires_at = expires.map(crate::api_date::format);
    audit::allowed(
        pool,
        user,
        None,
        "token.create",
        &name,
        json!({"tokenId":id,"kind":kind,"agent":agent,"expiresAt":expires_at}),
    )
    .await;
    Ok(
        json!({"id":id,"tokenName":name,"rawToken":raw_token,"tokenPrefix":prefix,
        "kind":kind,"agent":agent,"expiresAt":expires_at,"createdAt":crate::api_date::format(created),
        "lastUsedAt":null,"revoked":false}),
    )
}

/// PATs are minted only by callers who signed in through SSO (bearer token or web session); a PAT
/// cannot create further PATs.
async fn create_token(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Input(input): Input<TokenRequest>,
) -> Result<Json<Value>> {
    if user.auth_method == Via::Pat {
        return Err(ApiError::new(
            403,
            "sso_required",
            "Personal access tokens can only be created by a user signed in through SSO",
        ));
    }
    Ok(Json(new_token(&state.pool, &user, input).await?))
}

async fn list_tokens(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> Result<Json<Vec<TokenSummary>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT id,token_name,token_prefix,expires_at,created_at,last_used_at,is_revoked,kind,agent
         FROM fullrepo_user_tokens WHERE user_id = $1 AND repository_id IS NULL ORDER BY created_at DESC",
        )
        .bind(user.user_id)
        .fetch_all(&state.pool)
        .await?,
    ))
}

async fn revoke_token(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(token_id): Path<i64>,
) -> Result<StatusCode> {
    let mut tx = state.pool.begin().await?;
    lock_token_owner(&mut tx, user.user_id).await?;
    let name: String = sqlx::query_scalar(
        "SELECT token_name FROM fullrepo_user_tokens
         WHERE user_id=$1 AND id=$2 AND repository_id IS NULL",
    )
    .bind(user.user_id)
    .bind(token_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::bad("Token not found"))?;
    revoke_tree(&mut tx, token_id).await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        None,
        "token.revoke",
        &name,
        json!({"tokenId":token_id}),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

/// Minting and revocation share this lock so a new child cannot miss a concurrent revocation.
/// The caller of a request that is carried out later (O1 batch steps), as they are now: `None` when
/// the account is disabled or the token was revoked, expired or lost its parent. Permissions are
/// then resolved from the database again, exactly as for a new request with that credential. A
/// Keycloak token or web session cannot be re-validated later; for them only the account is.
pub(crate) async fn reload_user(
    pool: &PgPool,
    user_id: i64,
    token_id: Option<i64>,
    auth_method: Via,
    actor_kind: ActorKind,
    agent: Option<String>,
) -> sqlx::Result<Option<User>> {
    let account: Option<(String, String, Option<String>, bool)> = sqlx::query_as(
        "SELECT user_uid,email,display_name,is_admin FROM fullrepo_users WHERE id=$1 AND is_active",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    let Some((user_uid, email, display_name, is_admin)) = account else {
        return Ok(None);
    };
    let mut user = User {
        user_id,
        user_uid,
        email,
        display_name,
        is_admin,
        token_id,
        credential_fingerprint: None,
        token_name: None,
        token_prefix: None,
        actor_kind,
        agent,
        task_repository_id: None,
        task_branch: None,
        auth_method,
        auth_expires_at: None,
        session_id: None,
    };
    if let Some(token_id) = token_id {
        let token: Option<(String, String, Option<i64>, Option<String>)> = sqlx::query_as(
            "SELECT t.token_name,t.token_prefix,t.repository_id,t.task_branch FROM fullrepo_user_tokens t
             WHERE t.id=$1 AND t.user_id=$2 AND NOT t.is_revoked AND (t.expires_at IS NULL OR t.expires_at > $3)
               AND NOT EXISTS (SELECT 1 FROM fullrepo_token_lineage(t.parent_token_id)
                               WHERE is_revoked OR expires_at <= $3)",
        )
        .bind(token_id)
        .bind(user_id)
        .bind(now())
        .fetch_optional(pool)
        .await?;
        let Some((name, prefix, repository, branch)) = token else {
            return Ok(None);
        };
        user.token_name = Some(name);
        user.token_prefix = Some(prefix);
        user.task_repository_id = repository;
        user.task_branch = branch;
    }
    Ok(Some(user))
}

/// Whether the credential of a batch's caller still carries (O1). `None`: it does. Otherwise the
/// terminal reason. Tokens are never refreshed and never stored: a Keycloak bearer is judged by the
/// `exp` kept when the batch started, a web session by its server-side row (found by id, not by
/// cookie), a PAT or task token by `reload_user`.
pub(crate) async fn credential_ended(
    pool: &PgPool,
    auth_method: Via,
    auth_expires_at: Option<NaiveDateTime>,
    session_id: Option<i64>,
) -> sqlx::Result<Option<&'static str>> {
    match auth_method {
        Via::Pat => Ok(None),
        Via::Bearer => Ok(auth_expires_at
            .is_some_and(|expires| expires <= now())
            .then_some("authorization_expired")),
        Via::Session => {
            let Some(id) = session_id else {
                return Ok(Some("authorization_revoked"));
            };
            let expires: Option<NaiveDateTime> =
                sqlx::query_scalar("SELECT expires_at FROM fullrepo_sessions WHERE id=$1")
                    .bind(id)
                    .fetch_optional(pool)
                    .await?;
            Ok(match expires {
                None => Some("authorization_revoked"),
                Some(expires) if expires <= now() => Some("authorization_expired"),
                Some(_) => None,
            })
        }
    }
}

pub(crate) async fn lock_token_owner(conn: &mut PgConnection, user_id: i64) -> Result<()> {
    sqlx::query("SELECT id FROM fullrepo_users WHERE id=$1 FOR NO KEY UPDATE")
        .bind(user_id)
        .execute(conn)
        .await?;
    Ok(())
}

pub(crate) async fn revoke_tree(conn: &mut PgConnection, token_id: i64) -> Result<()> {
    sqlx::query(
        "WITH RECURSIVE descendants AS (
             SELECT id FROM fullrepo_user_tokens WHERE id=$1
             UNION ALL
             SELECT t.id FROM fullrepo_user_tokens t JOIN descendants d ON t.parent_token_id=d.id
         )
         UPDATE fullrepo_user_tokens SET is_revoked=true, revoked_at=$2
         WHERE id IN (SELECT id FROM descendants) AND NOT is_revoked",
    )
    .bind(token_id)
    .bind(now())
    .execute(conn)
    .await?;
    Ok(())
}
