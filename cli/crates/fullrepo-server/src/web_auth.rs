//! Browser login (backend-for-frontend): authorization code flow with PKCE against Keycloak,
//! server-side sessions in PostgreSQL and an httpOnly cookie. Keycloak tokens never reach the
//! browser; the refresh token is encrypted at rest and used to renew the session transparently.

use crate::{
    auth::{now, provision, random_token, unauthorized, ActorKind, User, Via},
    error::{ApiError, Params, Result},
    oidc::{idp_unavailable, pkce_challenge, TokenError, TokenSet},
    AppState,
};
use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use chrono::{Duration, NaiveDateTime};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const SESSION_COOKIE: &str = "fr_session";
const FLOW_COOKIE: &str = "fr_login";
const FLOW_TTL_MINUTES: i64 = 10;
/// Renew the Keycloak tokens when the access token has less than this left.
const REFRESH_MARGIN_SECONDS: i64 = 15;
const MAX_SESSION_DAYS: i64 = 30;
const BACKCHANNEL_EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/logout", get(logout).post(logout))
        .route("/auth/backchannel-logout", post(backchannel_logout))
}

/// `scheme://host[:port]` of the public base URL.
pub fn public_origin(state: &AppState) -> String {
    url::Url::parse(&state.config.fullrepo.auth.public_base_url)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_default()
}

pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.to_owned())
        .filter(|value| !value.is_empty())
}

fn set_cookie(state: &AppState, name: &str, value: &str, max_age: i64, path: &str) -> HeaderValue {
    let secure = if state.config.fullrepo.auth.cookie_secure {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path={path}; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn redirect(location: &str, cookies: Vec<HeaderValue>) -> Response {
    let mut response = (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
    for cookie in cookies {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

fn session_hash(cookie: &str) -> String {
    hex(&Sha256::digest(cookie.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Only same-site relative paths are accepted as post-login destinations.
fn safe_return_to(value: Option<String>) -> String {
    value
        .filter(|path| {
            path.starts_with('/')
                && !path.starts_with("//")
                && path.len() <= 1024
                && !path.chars().any(|ch| ch == '\\' || ch.is_control())
        })
        .unwrap_or_else(|| "/".into())
}

#[derive(Deserialize)]
struct LoginQuery {
    #[serde(alias = "return")]
    return_to: Option<String>,
}

async fn login(
    State(state): State<AppState>,
    Params(query): Params<LoginQuery>,
) -> Result<Response> {
    let verifier = random_token()?;
    let flow_state = random_token()?;
    let nonce = random_token()?;
    let return_to = safe_return_to(query.return_to);
    sqlx::query("DELETE FROM fullrepo_auth_flows WHERE created_at < $1")
        .bind(now() - Duration::minutes(FLOW_TTL_MINUTES))
        .execute(&state.pool)
        .await?;
    sqlx::query("INSERT INTO fullrepo_auth_flows (state,code_verifier,nonce,return_to,created_at) VALUES ($1,$2,$3,$4,$5)")
        .bind(&flow_state)
        .bind(&verifier)
        .bind(&nonce)
        .bind(&return_to)
        .bind(now())
        .execute(&state.pool)
        .await?;
    let auth = &state.config.fullrepo.auth;
    let mut url =
        url::Url::parse(&state.oidc.public_endpoint("auth")).map_err(ApiError::internal)?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &auth.web_client_id)
        .append_pair("redirect_uri", &redirect_uri(&state))
        .append_pair("scope", "openid profile email")
        .append_pair("state", &flow_state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &pkce_challenge(&verifier))
        .append_pair("code_challenge_method", "S256");
    Ok(redirect(
        url.as_str(),
        vec![set_cookie(
            &state,
            FLOW_COOKIE,
            &flow_state,
            FLOW_TTL_MINUTES * 60,
            "/auth",
        )],
    ))
}

fn redirect_uri(state: &AppState) -> String {
    format!(
        "{}/auth/callback",
        state
            .config
            .fullrepo
            .auth
            .public_base_url
            .trim_end_matches('/')
    )
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

fn login_failed(message: &str) -> ApiError {
    ApiError::new(401, "login_failed", message)
}

async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Params(query): Params<CallbackQuery>,
) -> Result<Response> {
    if let Some(error) = query.error {
        return Err(login_failed(&format!("Identity provider error: {error}")));
    }
    let (Some(code), Some(flow_state)) = (query.code, query.state) else {
        return Err(ApiError::bad("code and state are required"));
    };
    // Binds the flow to the browser that started it (login CSRF).
    if cookie(&headers, FLOW_COOKIE).as_deref() != Some(flow_state.as_str()) {
        return Err(login_failed("Login state does not match this browser"));
    }
    let flow: Option<(String, String, String)> = sqlx::query_as(
        "DELETE FROM fullrepo_auth_flows WHERE state=$1 AND created_at > $2
         RETURNING code_verifier,nonce,return_to",
    )
    .bind(&flow_state)
    .bind(now() - Duration::minutes(FLOW_TTL_MINUTES))
    .fetch_optional(&state.pool)
    .await?;
    let (verifier, nonce, return_to) =
        flow.ok_or_else(|| login_failed("Login expired; try again"))?;
    let tokens = state
        .oidc
        .exchange_code(&code, &verifier, &redirect_uri(&state))
        .await
        .map_err(token_error)?;
    let id_token = tokens
        .id_token
        .as_deref()
        .ok_or_else(|| login_failed("Identity provider returned no ID token"))?;
    let claims = state
        .oidc
        .validate(id_token, &state.config.fullrepo.auth.web_client_id)
        .await?;
    if claims.nonce.as_deref() != Some(nonce.as_str()) {
        return Err(login_failed("ID token nonce mismatch"));
    }
    let identity = claims.identity()?;
    let user = provision(&state, &identity, Via::Session).await?;
    sqlx::query("UPDATE fullrepo_users SET last_login_at=$2 WHERE id=$1")
        .bind(user.user_id)
        .bind(now())
        .execute(&state.pool)
        .await?;
    let (value, max_age) = create_session(&state, user.user_id, identity.sid, &tokens).await?;
    Ok(redirect(
        &return_to,
        vec![
            set_cookie(&state, SESSION_COOKIE, &value, max_age, "/"),
            set_cookie(&state, FLOW_COOKIE, "", 0, "/auth"),
        ],
    ))
}

fn token_error(error: TokenError) -> ApiError {
    match error {
        TokenError::Rejected(message) => {
            login_failed(&format!("Identity provider refused: {message}"))
        }
        TokenError::Unavailable(message) => {
            tracing::warn!(%message, "token endpoint failed");
            idp_unavailable()
        }
    }
}

fn expiry(tokens: &TokenSet) -> (NaiveDateTime, NaiveDateTime) {
    let created = now();
    let access = created + Duration::seconds(tokens.expires_in.max(1));
    let session = if tokens.refresh_token.is_none() {
        access
    } else if tokens.refresh_expires_in > 0 {
        created + Duration::seconds(tokens.refresh_expires_in).min(Duration::days(MAX_SESSION_DAYS))
    } else {
        created + Duration::days(MAX_SESSION_DAYS)
    };
    (access, session)
}

async fn create_session(
    state: &AppState,
    user_id: i64,
    sid: Option<String>,
    tokens: &TokenSet,
) -> Result<(String, i64)> {
    let value = random_token()?;
    let (access_expires, expires) = expiry(tokens);
    let refresh = tokens
        .refresh_token
        .as_deref()
        .map(|token| state.master_key.encrypt(token))
        .transpose()?;
    let id_token = tokens
        .id_token
        .as_deref()
        .map(|token| state.master_key.encrypt(token))
        .transpose()?;
    sqlx::query("DELETE FROM fullrepo_sessions WHERE expires_at < $1")
        .bind(now())
        .execute(&state.pool)
        .await?;
    sqlx::query(
        "INSERT INTO fullrepo_sessions
         (token_hash,user_id,sid,refresh_token_enc,id_token_enc,access_expires_at,created_at,expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(session_hash(&value))
    .bind(user_id)
    .bind(sid)
    .bind(refresh)
    .bind(id_token)
    .bind(access_expires)
    .bind(now())
    .bind(expires)
    .execute(&state.pool)
    .await?;
    Ok((value, (expires - now()).num_seconds().max(1)))
}

/// CSRF defence for cookie-authenticated requests: state-changing methods must carry a custom
/// header (which a cross-site form cannot set and a cross-origin `fetch` can only send after a
/// CORS preflight) and, when the browser sends an `Origin`, it must be one of ours.
fn check_csrf(state: &AppState, headers: &HeaderMap, method: &Method) -> Result<()> {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(());
    }
    let marked = headers
        .get("x-requested-with")
        .is_some_and(|value| !value.is_empty());
    let origin_ok = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .is_none_or(|origin| {
            origin == public_origin(state)
                || state
                    .config
                    .fullrepo
                    .cors
                    .allowed_origins
                    .split(',')
                    .any(|allowed| allowed.trim() == origin)
        });
    if !marked || !origin_ok {
        return Err(ApiError::new(
            403,
            "csrf_rejected",
            "Cookie-authenticated requests must be same-origin and send the X-Requested-With header",
        ));
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct SessionRow {
    id: i64,
    refresh_token_enc: Option<String>,
    access_expires_at: NaiveDateTime,
    expires_at: NaiveDateTime,
    user_id: i64,
    user_uid: String,
    email: String,
    display_name: Option<String>,
    is_admin: bool,
    is_active: bool,
}

pub async fn authenticate_session(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
    cookie: &str,
) -> Result<User> {
    check_csrf(state, headers, method)?;
    let row: SessionRow = sqlx::query_as(
        "SELECT s.id,s.refresh_token_enc,s.access_expires_at,s.expires_at,
                u.id AS user_id,u.user_uid,u.email,u.display_name,u.is_admin,u.is_active
         FROM fullrepo_sessions s JOIN fullrepo_users u ON u.id=s.user_id WHERE s.token_hash=$1",
    )
    .bind(session_hash(cookie))
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(unauthorized)?;
    if row.expires_at <= now() || !row.is_active {
        drop_session(state, row.id).await?;
        return Err(unauthorized());
    }
    let mut user = User {
        user_id: row.user_id,
        user_uid: row.user_uid.clone(),
        email: row.email.clone(),
        display_name: row.display_name.clone(),
        is_admin: row.is_admin,
        token_id: None,
        credential_fingerprint: None,
        token_name: None,
        token_prefix: None,
        actor_kind: ActorKind::Human,
        agent: None,
        task_branch: None,
        task_repository_id: None,
        auth_method: Via::Session,
        auth_expires_at: None,
        session_id: None,
    };
    if row.access_expires_at <= now() + Duration::seconds(REFRESH_MARGIN_SECONDS) {
        if let Some(refreshed) = renew(state, &row).await? {
            user = refreshed;
        }
    }
    user.session_id = Some(row.id);
    Ok(user)
}

async fn drop_session(state: &AppState, id: i64) -> Result<()> {
    sqlx::query("DELETE FROM fullrepo_sessions WHERE id=$1")
        .bind(id)
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// Renews the Keycloak tokens of a session. A refused refresh token (user logged out elsewhere,
/// disabled, session expired at the IdP) ends the session; an unreachable IdP fails the request
/// without ending it.
async fn renew(state: &AppState, row: &SessionRow) -> Result<Option<User>> {
    let Some(encrypted) = &row.refresh_token_enc else {
        drop_session(state, row.id).await?;
        return Err(unauthorized());
    };
    let Ok(refresh) = state.master_key.decrypt(encrypted) else {
        // Encrypted with another master key (server restarted without a configured key).
        drop_session(state, row.id).await?;
        return Err(unauthorized());
    };
    let tokens = match state.oidc.refresh(&refresh).await {
        Ok(tokens) => tokens,
        Err(TokenError::Rejected(message)) => {
            tracing::info!(%message, "session refresh refused");
            drop_session(state, row.id).await?;
            return Err(unauthorized());
        }
        Err(TokenError::Unavailable(message)) => {
            tracing::warn!(%message, "session refresh failed");
            return Err(idp_unavailable());
        }
    };
    let (access_expires, expires) = expiry(&tokens);
    let new_refresh = match tokens.refresh_token.as_deref() {
        Some(token) => Some(state.master_key.encrypt(token)?),
        None => Some(encrypted.clone()),
    };
    let new_id_token = tokens
        .id_token
        .as_deref()
        .map(|token| state.master_key.encrypt(token))
        .transpose()?;
    sqlx::query(
        "UPDATE fullrepo_sessions SET refresh_token_enc=$2,id_token_enc=coalesce($3,id_token_enc),
         access_expires_at=$4,expires_at=$5,refreshed_at=$6 WHERE id=$1",
    )
    .bind(row.id)
    .bind(new_refresh)
    .bind(new_id_token)
    .bind(access_expires)
    .bind(expires)
    .bind(now())
    .execute(&state.pool)
    .await?;
    // Keep email/name in sync with the identity provider.
    if let Some(id_token) = tokens.id_token.as_deref() {
        if let Ok(claims) = state
            .oidc
            .validate(id_token, &state.config.fullrepo.auth.web_client_id)
            .await
        {
            if let Ok(identity) = claims.identity() {
                return Ok(Some(provision(state, &identity, Via::Session).await?));
            }
        }
    }
    Ok(None)
}

/// RP-initiated logout: ends the local session, then sends the browser through Keycloak's logout
/// endpoint so the shared SSO session (and other applications via backchannel logout) ends too.
async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response> {
    let mut id_token = None;
    if let Some(value) = cookie(&headers, SESSION_COOKIE) {
        let row: Option<(Option<String>,)> = sqlx::query_as(
            "DELETE FROM fullrepo_sessions WHERE token_hash=$1 RETURNING id_token_enc",
        )
        .bind(session_hash(&value))
        .fetch_optional(&state.pool)
        .await?;
        id_token = row
            .and_then(|(token,)| token)
            .and_then(|token| state.master_key.decrypt(&token).ok());
    }
    let auth = &state.config.fullrepo.auth;
    let mut url =
        url::Url::parse(&state.oidc.public_endpoint("logout")).map_err(ApiError::internal)?;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("client_id", &auth.web_client_id)
            .append_pair(
                "post_logout_redirect_uri",
                &format!("{}/", auth.public_base_url.trim_end_matches('/')),
            );
        if let Some(token) = &id_token {
            query.append_pair("id_token_hint", token);
        }
    }
    Ok(redirect(
        url.as_str(),
        vec![set_cookie(&state, SESSION_COOKIE, "", 0, "/")],
    ))
}

/// OIDC back-channel logout: Keycloak posts a signed `logout_token`; every session of that
/// Keycloak session (`sid`), or of the subject when there is no `sid`, is removed.
async fn backchannel_logout(State(state): State<AppState>, body: Bytes) -> Result<Response> {
    let token = url::form_urlencoded::parse(&body)
        .find(|(key, _)| key == "logout_token")
        .map(|(_, value)| value.into_owned())
        .ok_or_else(|| invalid_logout("logout_token is required"))?;
    let claims = state
        .oidc
        .validate_with(&token, &state.config.fullrepo.auth.web_client_id, false)
        .await
        .map_err(|_| invalid_logout("logout_token is not valid"))?;
    let is_logout = claims
        .events
        .as_ref()
        .is_some_and(|events| events.get(BACKCHANNEL_EVENT).is_some());
    if !is_logout || claims.nonce.is_some() || (claims.sid.is_none() && claims.sub.is_empty()) {
        return Err(invalid_logout("not a back-channel logout token"));
    }
    if let Some(sid) = &claims.sid {
        sqlx::query("DELETE FROM fullrepo_sessions WHERE sid=$1")
            .bind(sid)
            .execute(&state.pool)
            .await?;
    } else {
        sqlx::query("DELETE FROM fullrepo_sessions WHERE user_id IN (SELECT id FROM fullrepo_users WHERE user_uid=$1)")
            .bind(&claims.sub)
            .execute(&state.pool)
            .await?;
    }
    let mut response = StatusCode::OK.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn invalid_logout(message: &str) -> ApiError {
    ApiError::new(400, "invalid_logout_token", message)
}
