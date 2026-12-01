use crate::{
    error::{ApiError, Input, Result},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::{header, HeaderMap, StatusCode},
    routing::{delete, get, post},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use chrono::{Duration, Local, NaiveDateTime, Utc};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub user_id: i64,
    pub user_uid: String,
    pub email: String,
    pub token_id: Option<i64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Claims {
    user_id: i64,
    user_uid: String,
    sub: String,
    iat: u64,
    exp: u64,
}

pub fn now() -> NaiveDateTime {
    Local::now().naive_local()
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/auth/register", post(register))
        .route("/api/auth/login", post(login))
        .route("/api/auth/refresh", post(refresh))
        .route("/api/auth/self", get(current_user))
        .route("/api/auth/tokens", post(create_token).get(list_tokens))
        .route("/api/auth/tokens/{token_id}", delete(revoke_token))
}

pub fn unauthorized() -> ApiError {
    ApiError::new(401, "UNAUTHORIZED", "Unauthorized")
}

fn invalid_credentials() -> ApiError {
    ApiError::new(401, "INVALID_CREDENTIALS", "Invalid email or password")
}

pub async fn authenticate(state: &AppState, headers: &HeaderMap) -> Result<User> {
    let value = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(unauthorized)?;
    if let Some(jwt) = value.strip_prefix("Bearer ") {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.leeway = 0;
        let claims = decode::<Claims>(jwt, &DecodingKey::from_secret(&state.jwt_key), &validation)
            .map_err(|_| unauthorized())?
            .claims;
        return Ok(User {
            user_id: claims.user_id,
            user_uid: claims.user_uid,
            email: claims.sub,
            token_id: None,
        });
    }
    let Some((scheme, encoded)) = value.split_once(' ') else {
        return Err(unauthorized());
    };
    if !scheme.eq_ignore_ascii_case("basic") {
        return Err(unauthorized());
    }
    let decoded = STANDARD.decode(encoded).map_err(|_| unauthorized())?;
    let credentials = std::str::from_utf8(&decoded).map_err(|_| unauthorized())?;
    let (identifier, token) = credentials.split_once(':').ok_or_else(unauthorized)?;
    if !token.starts_with("fr_") {
        return Err(unauthorized());
    }

    let prefix: String = token.chars().take(10).collect();
    let candidates = sqlx::query_as::<_, (i64, String, String, i64, String)>(
        "SELECT u.id, u.user_uid, u.email, t.id, t.token_hash
         FROM fullrepo_users u JOIN fullrepo_user_tokens t ON t.user_id = u.id
         WHERE (u.email = $1 OR u.user_uid = $1) AND u.is_active
           AND t.token_prefix = $2 AND NOT t.is_revoked AND (t.expires_at IS NULL OR t.expires_at > $3)",
    ).bind(identifier).bind(prefix).bind(now()).fetch_all(&state.pool).await?;
    for (user_id, user_uid, email, token_id, hash) in candidates {
        if check_password(token.to_owned(), hash).await? {
            let updated = sqlx::query("UPDATE fullrepo_user_tokens SET last_used_at = $2 WHERE id = $1 AND NOT is_revoked")
                .bind(token_id).bind(now()).execute(&state.pool).await?;
            if updated.rows_affected() == 1 {
                return Ok(User {
                    user_id,
                    user_uid,
                    email,
                    token_id: Some(token_id),
                });
            }
        }
    }
    Err(unauthorized())
}

async fn check_password(raw: String, hash: String) -> Result<bool> {
    if raw.len() > 72 {
        return Ok(false);
    }
    tokio::task::spawn_blocking(move || bcrypt::verify(raw, &hash))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)
}

async fn hash_password(raw: String) -> Result<String> {
    if raw.len() > 72 {
        return Err(ApiError::bad("password cannot be more than 72 bytes"));
    }
    tokio::task::spawn_blocking(move || bcrypt::hash_with_result(raw, 10))
        .await
        .map_err(ApiError::internal)?
        .map(|hash| hash.format_for_version(bcrypt::Version::TwoA))
        .map_err(ApiError::internal)
}

fn random_token() -> Result<String> {
    let mut random = [0; 32];
    OsRng
        .try_fill_bytes(&mut random)
        .map_err(ApiError::internal)?;
    Ok(URL_SAFE_NO_PAD.encode(random))
}

fn refresh_hash(token: &str) -> String {
    STANDARD.encode(Sha256::digest(token))
}

async fn session(
    state: &AppState,
    connection: &mut PgConnection,
    user: User,
) -> Result<Json<Value>> {
    let refresh_token = random_token()?;
    let created = now();
    let ttl = Duration::try_seconds(state.config.fullrepo.security.jwt.refresh_ttl_seconds)
        .and_then(|ttl| created.checked_add_signed(ttl))
        .ok_or_else(|| ApiError::internal("invalid refresh TTL"))?;
    sqlx::query("INSERT INTO fullrepo_refresh_tokens (user_id,token_hash,created_at,expires_at) VALUES ($1,$2,$3,$4)")
        .bind(user.user_id).bind(refresh_hash(&refresh_token)).bind(created).bind(ttl)
        .execute(connection).await?;
    let iat = Utc::now().timestamp() as u64;
    let mut header = Header::new(Algorithm::HS256);
    header.typ = None;
    let claims = Claims {
        user_id: user.user_id,
        user_uid: user.user_uid,
        sub: user.email,
        iat,
        exp: iat.saturating_add(state.config.fullrepo.security.jwt.access_ttl_seconds),
    };
    let access_token = encode(&header, &claims, &EncodingKey::from_secret(&state.jwt_key))
        .map_err(ApiError::internal)?;
    Ok(Json(
        json!({"accessToken":access_token,"refreshToken":refresh_token,"email":claims.sub,"userUid":claims.user_uid}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credentials {
    email: Option<String>,
    password: Option<String>,
    display_name: Option<String>,
}

impl Credentials {
    fn validate(self, registering: bool) -> Result<(String, String, Option<String>)> {
        let email = self
            .email
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ApiError::validation("email", "Email is required"))?;
        if email.encode_utf16().count() > 255 {
            return Err(ApiError::validation(
                "email",
                "Email must not exceed 255 characters",
            ));
        }
        if email.split_once('@').is_none_or(|(local, domain)| {
            local.is_empty()
                || domain.is_empty()
                || domain.contains('@')
                || domain.starts_with('.')
                || domain.ends_with('.')
                || domain.contains("..")
                || email
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control())
        }) {
            return Err(ApiError::validation("email", "Email must be valid"));
        }
        let password = self
            .password
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ApiError::validation("password", "Password is required"))?;
        let minimum = if registering { 6 } else { 1 };
        if !(minimum..=255).contains(&password.encode_utf16().count()) {
            return Err(ApiError::validation(
                "password",
                &format!("Password must be between {minimum} and 255 characters"),
            ));
        }
        if registering
            && self
                .display_name
                .as_ref()
                .is_some_and(|value| value.encode_utf16().count() > 255)
        {
            return Err(ApiError::validation(
                "displayName",
                "Display name must not exceed 255 characters",
            ));
        }
        Ok((email, password, self.display_name))
    }
}

async fn register(
    State(state): State<AppState>,
    Input(input): Input<Credentials>,
) -> Result<Json<Value>> {
    let (email, password, display_name) = input.validate(true)?;
    let password_hash = hash_password(password).await?;
    let mut tx = state.pool.begin().await?;
    let user_uid = uuid::Uuid::new_v4().to_string();
    let user_id = sqlx::query_scalar(
        "INSERT INTO fullrepo_users (email,password_hash,display_name,user_uid,is_active,email_verified,created_at)
         VALUES ($1,$2,$3,$4,true,false,$5) ON CONFLICT (email) DO NOTHING RETURNING id",
    ).bind(&email).bind(password_hash).bind(display_name).bind(&user_uid).bind(now())
        .fetch_optional(&mut *tx).await?.ok_or_else(invalid_credentials)?;
    let response = session(
        &state,
        &mut tx,
        User {
            user_id,
            user_uid,
            email,
            token_id: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(response)
}

async fn login(
    State(state): State<AppState>,
    Input(input): Input<Credentials>,
) -> Result<Json<Value>> {
    let (email, password, _) = input.validate(false)?;
    let (user_id, user_uid, hash) = sqlx::query_as::<_, (i64, String, Option<String>)>(
        "SELECT id,user_uid,password_hash FROM fullrepo_users WHERE email = $1 AND is_active",
    )
    .bind(&email)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(invalid_credentials)?;
    if !check_password(password, hash.ok_or_else(invalid_credentials)?).await? {
        return Err(invalid_credentials());
    }
    let mut tx = state.pool.begin().await?;
    let response = session(
        &state,
        &mut tx,
        User {
            user_id,
            user_uid,
            email,
            token_id: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(response)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Refresh {
    refresh_token: Option<String>,
}

async fn refresh(
    State(state): State<AppState>,
    Input(input): Input<Refresh>,
) -> Result<Json<Value>> {
    let token = input
        .refresh_token
        .ok_or_else(|| ApiError::validation("refreshToken", "refreshToken is required"))?;
    let mut tx = state.pool.begin().await?;
    let user_id = sqlx::query_scalar(
        "UPDATE fullrepo_refresh_tokens SET revoked_at = $2, updated_at = $2
         WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > $2 RETURNING user_id",
    )
    .bind(refresh_hash(&token))
    .bind(now())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(invalid_credentials)?;
    let (user_uid, email) =
        sqlx::query_as("SELECT user_uid,email FROM fullrepo_users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
    let response = session(
        &state,
        &mut tx,
        User {
            user_id,
            user_uid,
            email,
            token_id: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(response)
}

async fn current_user(Extension(user): Extension<User>) -> Json<User> {
    Json(user)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenRequest {
    token_name: Option<String>,
    expires_in_days: Option<i32>,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct TokenSummary {
    id: i64,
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

pub async fn new_token(
    pool: &PgPool,
    user: &User,
    input: TokenRequest,
    validate: bool,
) -> Result<Value> {
    let name = input
        .token_name
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| {
            if validate {
                ApiError::validation("tokenName", "Token name is required")
            } else {
                ApiError::bad("Token name cannot be empty")
            }
        })?;
    if validate {
        if !(3..=100).contains(&name.encode_utf16().count()) {
            return Err(ApiError::validation(
                "tokenName",
                "Token name must be between 3 and 100 characters",
            ));
        }
        if let Some(days) = input.expires_in_days {
            if days < 1 {
                return Err(ApiError::validation(
                    "expiresInDays",
                    "Expiration must be at least 1 day",
                ));
            }
            if days > 3650 {
                return Err(ApiError::validation(
                    "expiresInDays",
                    "Expiration cannot exceed 3650 days (10 years)",
                ));
            }
        }
    }
    let raw_token = format!("fr_{}", random_token()?);
    let prefix: String = raw_token.chars().take(10).collect();
    let hash = hash_password(raw_token.clone()).await?;
    let created = now();
    let expires = input
        .expires_in_days
        .filter(|&days| days > 0)
        .map(|days| {
            created
                .checked_add_signed(Duration::days(i64::from(days)))
                .ok_or_else(|| ApiError::bad("Expiration out of range"))
        })
        .transpose()?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fullrepo_user_tokens (user_id,token_name,token_hash,token_prefix,created_at,expires_at,is_revoked)
         VALUES ($1,$2,$3,$4,$5,$6,false) RETURNING id",
    ).bind(user.user_id).bind(&name).bind(hash).bind(&prefix).bind(created).bind(expires).fetch_one(pool).await?;
    Ok(
        json!({"id":id,"tokenName":name,"rawToken":raw_token,"tokenPrefix":prefix,
        "expiresAt":expires.map(crate::api_date::format),"createdAt":crate::api_date::format(created),
        "lastUsedAt":null,"revoked":false}),
    )
}

async fn create_token(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Input(input): Input<TokenRequest>,
) -> Result<Json<Value>> {
    Ok(Json(new_token(&state.pool, &user, input, false).await?))
}

async fn list_tokens(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> Result<Json<Vec<TokenSummary>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT id,token_name,token_prefix,expires_at,created_at,last_used_at,is_revoked
         FROM fullrepo_user_tokens WHERE user_id = $1 ORDER BY created_at DESC",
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
    let updated = sqlx::query(
        "UPDATE fullrepo_user_tokens SET is_revoked = true WHERE user_id = $1 AND id = $2",
    )
    .bind(user.user_id)
    .bind(token_id)
    .execute(&state.pool)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(ApiError::bad("Token not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}
