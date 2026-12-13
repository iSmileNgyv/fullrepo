use crate::{
    api_date,
    auth::{now, User},
    error::{ApiError, Input, Params, Result},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool, Row};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories", get(list).post(create))
        .route("/api/repositories/{key}", put(update).delete(remove))
        .route("/api/repositories/{key}/info", get(info))
        .route(
            "/api/repositories/{key}/settings",
            get(get_settings).put(update_settings),
        )
        .route("/api/repositories/{key}/handshake", post(handshake))
        .route(
            "/api/repositories/{key}/permissions/effective",
            get(effective_permissions),
        )
        .route(
            "/api/repositories/{key}/permissions",
            get(list_permissions)
                .put(set_permission)
                .delete(delete_permission),
        )
        .route("/api/auth/tokens/{id}/permissions", get(list_overrides))
        .route(
            "/api/auth/tokens/{id}/permissions/{key}",
            put(set_override).delete(delete_override),
        )
}

#[derive(Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Repository {
    pub id: i64,
    #[sqlx(rename = "repo_key")]
    pub key: String,
    pub name: String,
    pub description: Option<String>,
    #[sqlx(rename = "is_private")]
    private_repo: bool,
    pub default_branch: String,
    pub release_enabled: bool,
    #[serde(skip)]
    pub owner_id: i64,
    owner_uid: String,
    #[serde(serialize_with = "api_date::required")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "api_date::optional")]
    updated_at: Option<NaiveDateTime>,
}

const SELECT: &str =
    "SELECT r.*, u.user_uid AS owner_uid, coalesce(s.release_enabled,false) AS release_enabled
    FROM fullrepo_repositories r JOIN fullrepo_users u ON r.owner_id = u.id
    LEFT JOIN fullrepo_repository_settings s ON s.repository_id = r.id";

pub async fn repository(pool: &PgPool, key: &str) -> Result<Repository> {
    sqlx::query_as(&format!("{SELECT} WHERE r.repo_key = $1"))
        .bind(key)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| ApiError::repository(key))
}

pub(crate) const PERMISSIONS: [(&str, &str); 10] = [
    ("can_read", "canRead"),
    ("can_pull", "canPull"),
    ("can_push", "canPush"),
    ("can_create_branch", "canCreateBranch"),
    ("can_delete_branch", "canDeleteBranch"),
    ("can_merge", "canMerge"),
    ("can_create_tag", "canCreateTag"),
    ("can_delete_tag", "canDeleteTag"),
    ("can_manage_repo", "canManageRepo"),
    ("can_bypass_task_policy", "canBypassTaskPolicy"),
];

#[derive(Clone, Copy)]
pub enum Access {
    Read = 0,
    Pull = 1,
    Push = 2,
    CreateBranch = 3,
    DeleteBranch = 4,
    Merge = 5,
    CreateTag = 6,
    DeleteTag = 7,
    Manage = 8,
}

impl Access {
    pub(crate) fn flag(self) -> &'static str {
        PERMISSIONS[self as usize].1
    }
}

pub(crate) async fn key_for_id(pool: &PgPool, id: i64) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar("SELECT repo_key FROM fullrepo_repositories WHERE id=$1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

const ACCESS_MESSAGES: [&str; 10] = [
    "Read",
    "Pull",
    "Push",
    "Create branch",
    "Delete branch",
    "Merge",
    "Create tag",
    "Delete tag",
    "Manage",
    "Bypass task policy",
];

#[derive(Clone, Copy)]
pub(crate) struct Permissions(pub(crate) [bool; 10]);

impl Permissions {
    const FULL: Self = Self([true; 10]);

    pub(crate) fn allows(self, access: Access) -> bool {
        self.0[access as usize]
    }

    pub(crate) fn intersect(self, other: Self) -> Self {
        Self(std::array::from_fn(|index| self.0[index] && other.0[index]))
    }

    fn read(row: &sqlx::postgres::PgRow) -> Result<Self> {
        let mut permissions = [false; 10];
        for (flag, (column, _)) in permissions.iter_mut().zip(PERMISSIONS) {
            *flag = row.try_get(column)?;
        }
        Ok(Self(permissions))
    }

    fn parse(value: &Value) -> Result<Self> {
        let mut permissions = [false; 10];
        for (flag, (_, field)) in permissions.iter_mut().zip(PERMISSIONS) {
            *flag = value[field]
                .as_bool()
                .ok_or_else(|| ApiError::validation(field, "must not be null"))?;
        }
        Ok(Self(permissions))
    }

    fn add_to(self, mut object: Value) -> Value {
        for (flag, (_, field)) in self.0.into_iter().zip(PERMISSIONS) {
            object[field] = json!(flag);
        }
        object
    }
}

pub(crate) async fn resolve(
    conn: &mut PgConnection,
    user: &User,
    repo: &Repository,
) -> Result<(Permissions, &'static str)> {
    if user.task_repository_id.is_some() {
        return resolve_task(conn, user, repo).await;
    }
    if let Some(token_id) = user.token_id {
        let row = sqlx::query(
            "SELECT * FROM fullrepo_token_permissions WHERE repository_id=$1 AND token_id=$2",
        )
        .bind(repo.id)
        .bind(token_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(row) = row {
            return Ok((Permissions::read(&row)?, "TOKEN_OVERRIDE"));
        }
        return if repo.owner_id == user.user_id {
            Ok((Permissions::FULL, "OWNER"))
        } else {
            Err(ApiError::forbidden(format!(
                "Token has no permissions for repository: {}",
                repo.key
            )))
        };
    }
    resolve_member(conn, user, repo).await
}

async fn resolve_task(
    conn: &mut PgConnection,
    user: &User,
    repo: &Repository,
) -> Result<(Permissions, &'static str)> {
    let denied = || {
        ApiError::forbidden(format!(
            "Task token has no access to repository: {}",
            repo.key
        ))
    };
    if user.task_repository_id != Some(repo.id) {
        return Err(denied());
    }
    let mut permissions = resolve_member(&mut *conn, user, repo).await?.0;
    let rows = sqlx::query(
        "SELECT t.repository_id AS token_repository_id, t.is_revoked, t.expires_at, p.*
         FROM fullrepo_token_lineage($1) t
         LEFT JOIN fullrepo_token_permissions p ON p.token_id=t.id AND p.repository_id=$2",
    )
    .bind(user.token_id)
    .bind(repo.id)
    .fetch_all(conn)
    .await?;
    let current = now();
    if rows.is_empty() {
        return Err(denied());
    }
    for row in rows {
        if row.try_get::<bool, _>("is_revoked")?
            || row
                .try_get::<Option<NaiveDateTime>, _>("expires_at")?
                .is_some_and(|expiry| expiry <= current)
        {
            return Err(denied());
        }
        if row.try_get::<Option<i64>, _>("id")?.is_some() {
            permissions = permissions.intersect(Permissions::read(&row)?);
        } else if row
            .try_get::<Option<i64>, _>("token_repository_id")?
            .is_some()
            || repo.owner_id != user.user_id
        {
            return Err(denied());
        }
    }
    Ok((permissions, "TOKEN_OVERRIDE"))
}

pub(crate) async fn resolve_member<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    user: &User,
    repo: &Repository,
) -> Result<(Permissions, &'static str)> {
    if repo.owner_id == user.user_id {
        return Ok((Permissions::FULL, "OWNER"));
    }
    if user.is_admin {
        return Ok((Permissions::FULL, "PLATFORM_ADMIN"));
    }
    let row = sqlx::query(
        "SELECT * FROM fullrepo_repo_permissions WHERE repository_id=$1 AND user_id=$2",
    )
    .bind(repo.id)
    .bind(user.user_id)
    .fetch_optional(executor)
    .await?
    .ok_or_else(|| {
        ApiError::forbidden(format!(
            "No permissions configured for this user on repository: {}",
            repo.key
        ))
    })?;
    Ok((Permissions::read(&row)?, "USER_REPO"))
}

pub async fn authorized(
    pool: &PgPool,
    user: &User,
    key: &str,
    access: Access,
) -> Result<Repository> {
    if !valid_key(key) {
        return Err(ApiError::bad(format!("Invalid repository key: {key}")));
    }
    require(pool, user, key, access, None).await
}

pub async fn require(
    pool: &PgPool,
    user: &User,
    key: &str,
    access: Access,
    denial: Option<&str>,
) -> Result<Repository> {
    let repo = repository(pool, key).await?;
    let (permissions, _) = resolve(&mut *pool.acquire().await?, user, &repo).await?;
    if !permissions.0[access as usize] {
        if let Some(message) = denial {
            return Err(ApiError::forbidden(message));
        }
        return Err(ApiError::forbidden(format!(
            "{} access denied for repository: {key}",
            ACCESS_MESSAGES[access as usize]
        )));
    }
    Ok(repo)
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoRequest {
    name: Option<String>,
    description: Option<String>,
    private_repo: Option<bool>,
    default_branch: Option<String>,
    release_enabled: Option<bool>,
}

/// Top-level web pages: a repository with one of these keys would be hidden behind the page.
const RESERVED_KEYS: &[&str] = &[
    "api",
    "auth",
    "mcp",
    "runner",
    "healthz",
    "login",
    "connect",
    "devices",
    "workspaces",
    "executions",
    "tasks",
    "checkpoints",
    "downloads",
    "settings",
];

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'))
}

pub fn check_key(key: &str) -> Result<()> {
    if !valid_key(key) {
        return Err(ApiError::validation("repoKey", "Invalid repository key"));
    }
    Ok(())
}

impl RepoRequest {
    fn validate(&self) -> Result<()> {
        if let Some(name) = &self.name {
            if !(3..=100).contains(&name.encode_utf16().count()) {
                return Err(ApiError::validation(
                    "name",
                    "Repository name must be between 3 and 100 characters",
                ));
            }
            if !valid_key(name) {
                return Err(ApiError::validation(
                    "name",
                    "Repository name can only contain letters, numbers, underscores and hyphens",
                ));
            }
        }
        if self
            .description
            .as_ref()
            .is_some_and(|value| value.encode_utf16().count() > 500)
        {
            return Err(ApiError::validation(
                "description",
                "Description must not exceed 500 characters",
            ));
        }
        if let Some(branch) = &self.default_branch {
            if !(1..=50).contains(&branch.encode_utf16().count()) {
                return Err(ApiError::validation(
                    "defaultBranch",
                    "Branch name must be between 1 and 50 characters",
                ));
            }
            fullrepo_core::paths::validate_branch_name(branch)
                .map_err(|error| ApiError::validation("defaultBranch", &error.to_string()))?;
        }
        Ok(())
    }
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> Result<Json<Vec<Repository>>> {
    Ok(Json(sqlx::query_as(&format!("{SELECT}
        WHERE r.owner_id = $1 OR $2 OR EXISTS (SELECT 1 FROM fullrepo_repo_permissions p WHERE p.repository_id=r.id AND p.user_id=$1)
        ORDER BY (r.owner_id=$1) DESC,r.id"))
        .bind(user.user_id).bind(user.is_admin).fetch_all(&state.pool).await?))
}

async fn info(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Repository>> {
    check_key(&key)?;
    Ok(Json(
        authorized(&state.pool, &user, &key, Access::Read).await?,
    ))
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Input(input): Input<RepoRequest>,
) -> Result<(StatusCode, Json<Value>)> {
    input.validate()?;
    let name = input
        .name
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| ApiError::validation("name", "Repository name is required"))?;
    let key = name
        .split(['_', '-'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    if key.is_empty() {
        return Err(ApiError::validation("name", "Invalid repository key"));
    }
    if RESERVED_KEYS.contains(&key.as_str()) {
        return Err(ApiError::validation(
            "name",
            "This name is used by a FullRepo page: choose another",
        ));
    }
    let branch = input.default_branch.as_deref().unwrap_or("main");
    let private = input.private_repo.unwrap_or(true);
    let release_enabled = input.release_enabled.unwrap_or(false);
    let created = now();
    let mut tx = state.pool.begin().await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fullrepo_repositories
        (repo_key,name,description,is_private,default_branch,owner_id,created_at)
        VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (repo_key) DO NOTHING RETURNING id",
    )
    .bind(&key)
    .bind(&name)
    .bind(&input.description)
    .bind(private)
    .bind(branch)
    .bind(user.user_id)
    .bind(created)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        ApiError::new(
            409,
            "repository_already_exists",
            format!("Repository already exists: {key}"),
        )
    })?;
    sqlx::query("INSERT INTO fullrepo_repository_settings (repository_id,release_enabled,task_required,auto_increment,enforce_semantic_versioning,created_at)
        VALUES ($1,$2,false,true,true,$3)").bind(id).bind(release_enabled).bind(created).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(
            json!({"id":id,"key":key,"name":name,"description":input.description,
        "privateRepo":private,"defaultBranch":branch,"releaseEnabled":release_enabled,
        "ownerUid":user.user_uid,"createdAt":api_date::format(created)}),
        ),
    ))
}

async fn update(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<RepoRequest>,
) -> Result<Json<Repository>> {
    check_key(&key)?;
    input.validate()?;
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE fullrepo_repositories SET name=coalesce($2,name),description=coalesce($3,description),
        is_private=coalesce($4,is_private),default_branch=coalesce($5,default_branch),
        updated_at=$6 WHERE id=$1")
        .bind(repo.id).bind(input.name).bind(input.description).bind(input.private_repo)
        .bind(&input.default_branch).bind(now())
        .execute(&mut *tx).await?;
    if let Some(branch) = input.default_branch {
        sqlx::query(
            "INSERT INTO fullrepo_branch_heads (repository_id,branch,updated_at)
            VALUES ($1,$2,$3) ON CONFLICT (repository_id,branch) DO NOTHING",
        )
        .bind(repo.id)
        .bind(branch)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Json(repository(&state.pool, &key).await?))
}

async fn delete_releases(connection: &mut PgConnection, id: i64) -> Result<()> {
    sqlx::query("DELETE FROM fullrepo_release_tasks WHERE release_id IN (SELECT id FROM fullrepo_releases WHERE repository_id=$1)")
        .bind(id).execute(&mut *connection).await?;
    sqlx::query("DELETE FROM fullrepo_releases WHERE repository_id=$1")
        .bind(id)
        .execute(connection)
        .await?;
    Ok(())
}

pub async fn lock(connection: &mut PgConnection, id: i64) -> Result<()> {
    sqlx::query_scalar::<_, i64>("SELECT id FROM fullrepo_repositories WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(connection)
        .await?;
    Ok(())
}

async fn remove(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<StatusCode> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let removed_assets = crate::releases::assets::hashes_of_repository(&mut tx, repo.id).await?;
    delete_releases(&mut tx, repo.id).await?;
    for table in [
        "pull_requests",
        "pending_invites",
        "token_permissions",
        "repo_permissions",
        "repository_settings",
        "branch_heads",
        "commits",
        "blobs",
        "blob_deletions",
    ] {
        sqlx::query(&format!(
            "DELETE FROM fullrepo_{table} WHERE repository_id=$1"
        ))
        .bind(repo.id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("DELETE FROM fullrepo_repositories WHERE id=$1")
        .bind(repo.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::releases::assets::remove_unused_files(&state, removed_assets).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Default, Deserialize, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Settings {
    release_enabled: Option<bool>,
    /// Changing `releaseEnabled` deletes the repository's releases: only with this set to true, and
    /// never while a release is published (S3.2).
    #[sqlx(skip)]
    #[serde(default, skip_serializing)]
    delete_releases: Option<bool>,
    task_required: Option<bool>,
    auto_increment: Option<bool>,
    enforce_semantic_versioning: Option<bool>,
}

impl Settings {
    fn response(self) -> Json<Value> {
        Json(
            json!({"releaseEnabled":self.release_enabled.unwrap_or(false),"taskRequired":self.task_required.unwrap_or(false),
            "autoIncrement":self.auto_increment.unwrap_or(false),"enforceSemanticVersioning":self.enforce_semantic_versioning.unwrap_or(false)}),
        )
    }
}

async fn ensure_settings(connection: &mut PgConnection, repo: i64) -> Result<()> {
    sqlx::query("INSERT INTO fullrepo_repository_settings
        (repository_id,release_enabled,task_required,auto_increment,enforce_semantic_versioning,created_at)
        VALUES ($1,false,false,true,true,$2) ON CONFLICT (repository_id) DO NOTHING")
        .bind(repo).bind(now()).execute(connection).await?;
    Ok(())
}

async fn get_settings(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let mut connection = state.pool.acquire().await?;
    ensure_settings(&mut connection, repo.id).await?;
    let settings: Settings =
        sqlx::query_as("SELECT * FROM fullrepo_repository_settings WHERE repository_id=$1")
            .bind(repo.id)
            .fetch_one(&mut *connection)
            .await?;
    Ok(settings.response())
}

async fn update_settings(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Settings>,
) -> Result<Json<Value>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    ensure_settings(&mut tx, repo.id).await?;
    let previous: Option<bool> = sqlx::query_scalar(
        "SELECT release_enabled FROM fullrepo_repository_settings WHERE repository_id=$1",
    )
    .bind(repo.id)
    .fetch_one(&mut *tx)
    .await?;
    let settings: Settings = sqlx::query_as("UPDATE fullrepo_repository_settings SET release_enabled=coalesce($2,release_enabled),
        task_required=coalesce($3,task_required), auto_increment=coalesce($4,auto_increment),
        enforce_semantic_versioning=coalesce($5,enforce_semantic_versioning),updated_at=$6 WHERE repository_id=$1 RETURNING *")
        .bind(repo.id).bind(input.release_enabled).bind(input.task_required).bind(input.auto_increment)
        .bind(input.enforce_semantic_versioning).bind(now()).fetch_one(&mut *tx).await?;
    let mut removed_assets = Vec::new();
    if input.release_enabled.is_some() && input.release_enabled != previous {
        let (releases, published): (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(published_at) FROM fullrepo_releases WHERE repository_id=$1",
        )
        .bind(repo.id)
        .fetch_one(&mut *tx)
        .await?;
        if published > 0 {
            return Err(ApiError::new(
                409,
                "releases_published",
                format!(
                    "{published} release(s) are published for download; withdraw them \
                     (DELETE .../releases/{{version}}/publish) before changing release mode"
                ),
            ));
        }
        if releases > 0 && input.delete_releases != Some(true) {
            return Err(ApiError::new(
                409,
                "releases_exist",
                format!(
                    "Changing release mode deletes the repository's {releases} release(s) and their assets; \
                     send \"deleteReleases\": true to confirm"
                ),
            ));
        }
        removed_assets = crate::releases::assets::hashes_of_repository(&mut tx, repo.id).await?;
        delete_releases(&mut tx, repo.id).await?;
        if releases > 0 {
            tracing::warn!(repo = %key, releases, user = %user.email, "release mode changed: releases deleted");
        }
    }
    tx.commit().await?;
    crate::releases::assets::remove_unused_files(&state, removed_assets).await;
    Ok(settings.response())
}

async fn handshake(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = repository(&state.pool, &key).await?;
    let (permissions, _) = resolve(&mut *state.pool.acquire().await?, &user, &repo).await?;
    Ok(Json(
        json!({"user":{"id":user.user_id,"userUid":user.user_uid,"email":user.email},
        "repository":{"id":repo.id,"repoKey":repo.key,"name":repo.name,"description":repo.description,
            "privateRepo":repo.private_repo,"defaultBranch":repo.default_branch},
        "permissions":permissions.add_to(json!({}))}),
    ))
}

async fn effective_permissions(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = repository(&state.pool, &key).await?;
    let (permissions, source) = resolve(&mut *state.pool.acquire().await?, &user, &repo).await?;
    Ok(Json(
        json!({"source":source,"tokenId":user.token_id,"permissions":permissions.add_to(json!({}))}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subject {
    user_email: Option<String>,
    user_uid: Option<String>,
}

enum Resolved {
    Member(i64, String, String),
    /// Email of someone who cannot be granted access yet (never logged in, or email unverified).
    Invite(String),
}

async fn subject(pool: &PgPool, target: Subject) -> Result<Resolved> {
    let (column, value) =
        if let Some(email) = target.user_email.filter(|value| !value.trim().is_empty()) {
            ("email", email.trim().to_lowercase())
        } else if let Some(uid) = target.user_uid.filter(|value| !value.trim().is_empty()) {
            ("user_uid", uid)
        } else {
            return Err(ApiError::bad("userEmail or userUid is required"));
        };
    let found: Option<(i64, String, String, bool)> = sqlx::query_as(&format!(
        "SELECT id,user_uid,email,email_verified FROM fullrepo_users WHERE {column}=$1"
    ))
    .bind(&value)
    .fetch_optional(pool)
    .await?;
    match found {
        // An unverified email proves nothing about who owns it, so access is never granted to it
        // directly: it becomes a pending invite that binds once the email is verified.
        Some((id, uid, email, verified)) if verified || column == "user_uid" => {
            Ok(Resolved::Member(id, uid, email))
        }
        _ if column == "email" => {
            if value.encode_utf16().count() > 255 || !value.contains('@') {
                return Err(ApiError::validation("userEmail", "Email must be valid"));
            }
            Ok(Resolved::Invite(value))
        }
        _ => Err(ApiError::bad("User not found")),
    }
}

async fn list_permissions(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Vec<Value>>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let fields = PERMISSIONS
        .map(|(col, _)| format!("coalesce(p.{col},true) AS {col}"))
        .join(",");
    let rows = sqlx::query(&format!("SELECT u.id,u.user_uid,u.email,{fields}
        FROM fullrepo_users u LEFT JOIN fullrepo_repo_permissions p ON p.user_id=u.id AND p.repository_id=$1
        WHERE u.id=$2 OR p.id IS NOT NULL ORDER BY (u.id=$2) DESC,p.id"))
        .bind(repo.id).bind(repo.owner_id).fetch_all(&state.pool).await?;
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        values.push(Permissions::read(&row)?.add_to(json!({"repoKey":key,"userUid":row.try_get::<String,_>("user_uid")?,
            "userEmail":row.try_get::<String,_>("email")?,"owner":repo.owner_id==row.try_get::<i64,_>("id")?})));
    }
    let pending = sqlx::query(&format!(
        "SELECT email,{} FROM fullrepo_pending_invites WHERE repository_id=$1 ORDER BY id",
        PERMISSIONS.map(|(col, _)| col).join(",")
    ))
    .bind(repo.id)
    .fetch_all(&state.pool)
    .await?;
    for row in pending {
        values.push(
            Permissions::read(&row)?.add_to(json!({"repoKey":key,"userUid":null,
            "userEmail":row.try_get::<String,_>("email")?,"owner":false,"pending":true})),
        );
    }
    Ok(Json(values))
}

pub(crate) async fn save_permission<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    repo: i64,
    id: i64,
    permissions: Permissions,
    token: bool,
) -> Result<()> {
    let (table, column) = if token {
        ("fullrepo_token_permissions", "token_id")
    } else {
        ("fullrepo_repo_permissions", "user_id")
    };
    let columns = PERMISSIONS.map(|(column, _)| column).join(",");
    let assignments = PERMISSIONS
        .map(|(column, _)| format!("{column}=excluded.{column}"))
        .join(",");
    let statement = format!("INSERT INTO {table} (repository_id,{column},created_at,{columns})
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
        ON CONFLICT (repository_id,{column}) DO UPDATE SET updated_at=excluded.created_at,{assignments}");
    let mut query = sqlx::query(&statement).bind(repo).bind(id).bind(now());
    for flag in permissions.0 {
        query = query.bind(flag);
    }
    query.execute(executor).await?;
    Ok(())
}

async fn set_permission(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Value>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let permissions = Permissions::parse(&input)?;
    let target = serde_json::from_value(input)
        .map_err(|error| ApiError::bad(format!("Invalid permission subject: {error}")))?;
    match subject(&state.pool, target).await? {
        Resolved::Member(id, uid, email) => {
            let mut tx = state.pool.begin().await?;
            lock(&mut tx, repo.id).await?;
            save_permission(&mut *tx, repo.id, id, permissions, false).await?;
            tx.commit().await?;
            Ok(Json(permissions.add_to(
                json!({"repoKey":key,"userUid":uid,"userEmail":email,"owner":repo.owner_id==id}),
            )))
        }
        Resolved::Invite(email) => {
            let columns = PERMISSIONS.map(|(column, _)| column).join(",");
            let assignments = PERMISSIONS
                .map(|(column, _)| format!("{column}=excluded.{column}"))
                .join(",");
            let statement = format!(
                "INSERT INTO fullrepo_pending_invites (repository_id,email,invited_by,created_at,{columns})
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
                 ON CONFLICT (repository_id,email) DO UPDATE SET {assignments}"
            );
            let mut query = sqlx::query(&statement)
                .bind(repo.id)
                .bind(&email)
                .bind(user.user_id)
                .bind(now());
            for flag in permissions.0 {
                query = query.bind(flag);
            }
            query.execute(&state.pool).await?;
            Ok(Json(permissions.add_to(
                json!({"repoKey":key,"userUid":null,"userEmail":email,"owner":false,"pending":true}),
            )))
        }
    }
}

async fn delete_permission(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(target): Params<Subject>,
) -> Result<StatusCode> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let (member, email) = match subject(&state.pool, target).await {
        Ok(Resolved::Member(id, _, email)) => (Some(id), email),
        Ok(Resolved::Invite(email)) => (None, email),
        Err(error) => return Err(error),
    };
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    if let Some(id) = member {
        sqlx::query("DELETE FROM fullrepo_repo_permissions WHERE repository_id=$1 AND user_id=$2")
            .bind(repo.id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM fullrepo_pending_invites WHERE repository_id=$1 AND email=$2")
        .bind(repo.id)
        .bind(email)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn ensure_token(pool: &PgPool, user: &User, id: i64) -> Result<()> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM fullrepo_user_tokens WHERE id=$1 AND user_id=$2 AND repository_id IS NULL)",
    )
    .bind(id)
    .bind(user.user_id)
    .fetch_one(pool)
    .await?;
    if !exists {
        return Err(ApiError::bad("Token not found"));
    }
    Ok(())
}

async fn list_overrides(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<Value>>> {
    ensure_token(&state.pool, &user, id).await?;
    let rows = sqlx::query(
        "SELECT p.*,r.repo_key FROM fullrepo_token_permissions p
        JOIN fullrepo_repositories r ON r.id=p.repository_id WHERE token_id=$1 ORDER BY p.id",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    let values = rows
        .iter()
        .map(|row| {
            Ok(Permissions::read(row)?
                .add_to(json!({"repoKey":row.try_get::<String,_>("repo_key")?})))
        })
        .collect::<Result<_>>()?;
    Ok(Json(values))
}

async fn set_override(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((id, key)): Path<(i64, String)>,
    Input(input): Input<Value>,
) -> Result<Json<Value>> {
    ensure_token(&state.pool, &user, id).await?;
    let permissions = Permissions::parse(&input)?;
    let repo = repository(&state.pool, &key).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let (source, _) = resolve(&mut tx, &user, &repo).await?;
    for (index, (_, field)) in PERMISSIONS.into_iter().enumerate() {
        if permissions.0[index] && !source.0[index] {
            return Err(ApiError::bad(format!(
                "Cannot grant {field} without permission"
            )));
        }
    }
    save_permission(&mut *tx, repo.id, id, permissions, true).await?;
    tx.commit().await?;
    Ok(Json(permissions.add_to(json!({"repoKey":key}))))
}

async fn delete_override(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((id, key)): Path<(i64, String)>,
) -> Result<StatusCode> {
    ensure_token(&state.pool, &user, id).await?;
    let repo_id: i64 = sqlx::query_scalar("SELECT id FROM fullrepo_repositories WHERE repo_key=$1")
        .bind(&key)
        .fetch_optional(&state.pool)
        .await?
        .ok_or_else(|| ApiError::bad(format!("Repository not found: {key}")))?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo_id).await?;
    sqlx::query("DELETE FROM fullrepo_token_permissions WHERE repository_id=$1 AND token_id=$2")
        .bind(repo_id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
