use crate::{
    api_date, audit,
    auth::{generate_token, lock_token_owner, now, revoke_tree, token_identity, ActorKind, User},
    error::{ApiError, Input, Result},
    path_rules::{validate_rule_path, PathPolicy},
    repositories::{
        check_key, lock, repository, resolve, resolve_member, save_permission, Access, Permissions,
    },
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{delete, get},
    Json, Router,
};
use chrono::{Duration, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/repositories/{key}/task-tokens",
            get(list).post(create),
        )
        .route("/api/repositories/{key}/task-tokens/{id}", delete(revoke))
        .route("/api/repositories/{key}/tokens", get(picker))
}

fn forbidden(message: &str) -> ApiError {
    ApiError::new(403, "forbidden", message)
}

fn token_not_found() -> ApiError {
    ApiError::new(404, "token_not_found", "Task token not found")
}

fn default_ttl() -> i64 {
    120
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    name: String,
    kind: Option<String>,
    agent: Option<String>,
    #[serde(default = "default_ttl")]
    ttl_minutes: i64,
    writable_paths: Vec<String>,
    #[serde(default)]
    can_merge: bool,
}

impl Create {
    fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty()
            || self.name.contains('\0')
            || self.name.chars().count() > 255
        {
            return Err(ApiError::validation(
                "name",
                "Use a non-empty name of at most 255 characters",
            ));
        }
        if !(1..=10080).contains(&self.ttl_minutes) {
            return Err(ApiError::validation(
                "ttlMinutes",
                "Use a lifetime between 1 and 10080 minutes",
            ));
        }
        if !(1..=50).contains(&self.writable_paths.len()) {
            return Err(ApiError::validation(
                "writablePaths",
                "Specify between 1 and 50 paths",
            ));
        }
        for path in &self.writable_paths {
            validate_rule_path("writablePaths", path)?;
        }
        Ok(())
    }
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Create>,
) -> Result<(StatusCode, Json<Value>)> {
    check_key(&key)?;
    input.validate()?;
    if user.actor_kind == ActorKind::Ai && input.kind.as_deref() == Some("human") {
        return Err(ApiError::validation(
            "kind",
            "AI tokens may only create AI task tokens",
        ));
    }
    let agent = input.agent.or_else(|| {
        if user.actor_kind == ActorKind::Ai {
            user.agent.clone()
        } else {
            None
        }
    });
    let (kind, agent) = token_identity(input.kind.as_deref(), ActorKind::Ai, agent)?;
    let repo = repository(&state.pool, &key).await?;
    let (token, prefix, hash) = generate_token().await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    lock_token_owner(&mut tx, user.user_id).await?;

    let (source, _) = resolve(&mut tx, &user, &repo).await.map_err(|error| {
        if error.code() == "permission_denied" {
            forbidden("Push access is required to create a task token")
        } else {
            error
        }
    })?;
    if !source.allows(Access::Push) {
        return Err(forbidden("Push access is required to create a task token"));
    }
    if !PathPolicy::load(&mut tx, &repo, &user)
        .await?
        .permits_patterns(&input.writable_paths)
    {
        return Err(forbidden(
            "Requested writable paths exceed the caller's write access",
        ));
    }

    let member = resolve_member(&mut *tx, &user, &repo).await?.0;
    let mut scope = [false; 10];
    for access in [
        Access::Read,
        Access::Pull,
        Access::Push,
        Access::CreateBranch,
        Access::DeleteBranch,
        Access::CreateTag,
        Access::DeleteTag,
    ] {
        scope[access as usize] = true;
    }
    scope[Access::Merge as usize] = input.can_merge;
    let permissions = Permissions(scope).intersect(source).intersect(member);

    let created = now();
    let mut expires = created + Duration::minutes(input.ttl_minutes);
    if let Some(parent) = user.token_id {
        let (parent_expiry, active): (Option<NaiveDateTime>, bool) = sqlx::query_as(
            "SELECT min(expires_at), coalesce(bool_and(NOT is_revoked AND
                     (expires_at IS NULL OR expires_at > $2)), false)
             FROM fullrepo_token_lineage($1)",
        )
        .bind(parent)
        .bind(created)
        .fetch_one(&mut *tx)
        .await?;
        if !active {
            return Err(forbidden("Parent token is no longer active"));
        }
        if let Some(parent_expiry) = parent_expiry {
            expires = expires.min(parent_expiry);
        }
    }

    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fullrepo_user_tokens
             (user_id,token_name,token_hash,token_prefix,created_at,expires_at,is_revoked,repository_id,parent_token_id,kind,agent)
         VALUES ($1,$2,$3,$4,$5,$6,false,$7,$8,$9,$10) RETURNING id",
    )
    .bind(user.user_id).bind(&input.name).bind(hash).bind(prefix).bind(created).bind(expires)
    .bind(repo.id).bind(user.token_id).bind(kind.as_str()).bind(&agent).fetch_one(&mut *tx).await?;
    save_permission(&mut *tx, repo.id, id, permissions, true).await?;
    // Insert the root read rule first so an explicit "/" grant can take precedence.
    sqlx::query(
        "INSERT INTO fullrepo_path_rules (repository_id,token_id,path,access,created_at,task_scope)
         SELECT $1,$2,path,CASE WHEN position=1 THEN 'read' ELSE 'write' END,$3,true
         FROM unnest(array_prepend('/'::text,$4::text[])) WITH ORDINALITY AS entry(path,position)
         ORDER BY position",
    )
    .bind(repo.id)
    .bind(id)
    .bind(created)
    .bind(&input.writable_paths)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let can_merge = permissions.allows(Access::Merge);
    let expires_at = api_date::format(expires);
    audit::allowed(&state.pool, &user, Some(repo.id), "token.create", &input.name,
        json!({"tokenId":id,"kind":kind,"agent":agent,"writablePaths":input.writable_paths.iter().take(20).collect::<Vec<_>>(),
               "canMerge":can_merge,"expiresAt":expires_at})).await;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id, "name": input.name, "token": token, "email": user.email,
            "expiresAt": expires_at, "repoKey": repo.key, "writablePaths": input.writable_paths,
            "canMerge": can_merge, "kind": kind, "agent": agent
        })),
    ))
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Summary {
    id: i64,
    kind: String,
    agent: Option<String>,
    name: String,
    owner_email: String,
    prefix: String,
    writable_paths: Vec<String>,
    can_merge: bool,
    #[serde(serialize_with = "api_date::required")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "api_date::required")]
    expires_at: NaiveDateTime,
    #[serde(serialize_with = "api_date::optional")]
    last_used_at: Option<NaiveDateTime>,
    revoked: bool,
    parent_token_id: Option<i64>,
}

#[derive(Serialize)]
struct Tokens<T> {
    tokens: Vec<T>,
}

async fn visibility(state: &AppState, user: &User, key: &str) -> Result<(i64, bool)> {
    check_key(key)?;
    let repo = repository(&state.pool, key).await?;
    if user.task_repository_id.is_some_and(|id| id != repo.id) {
        return Err(forbidden("Task token is scoped to a different repository"));
    }
    let manage = match resolve(&mut *state.pool.acquire().await?, user, &repo).await {
        Ok((flags, _)) => flags.allows(Access::Manage),
        Err(error) if error.code() == "permission_denied" => false,
        Err(error) => return Err(error),
    };
    Ok((repo.id, manage))
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Tokens<Summary>>> {
    let (repo_id, manage) = visibility(&state, &user, &key).await?;
    let tokens = sqlx::query_as(
        "SELECT t.id,t.token_name AS name,u.email AS owner_email,t.token_prefix AS prefix,
                ARRAY(SELECT path FROM fullrepo_path_rules
                      WHERE token_id=t.id AND task_scope AND access='write' ORDER BY id) AS writable_paths,
                p.can_merge,t.created_at,t.expires_at,t.last_used_at,t.is_revoked AS revoked,t.parent_token_id,t.kind,t.agent
         FROM fullrepo_user_tokens t
         JOIN fullrepo_users u ON u.id=t.user_id
         JOIN fullrepo_token_permissions p ON p.token_id=t.id AND p.repository_id=t.repository_id
         WHERE t.repository_id=$1 AND ($2 OR t.user_id=$3)
         ORDER BY t.created_at DESC,t.id DESC",
    )
    .bind(repo_id).bind(manage).bind(user.user_id).fetch_all(&state.pool).await?;
    Ok(Json(Tokens { tokens }))
}

async fn revoke(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<StatusCode> {
    let (repo_id, manage) = visibility(&state, &user, &key).await?;
    let mut tx = state.pool.begin().await?;
    let (owner, name): (i64, String) = sqlx::query_as(
        "SELECT user_id,token_name FROM fullrepo_user_tokens WHERE repository_id=$1 AND id=$2",
    )
    .bind(repo_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(token_not_found)?;
    if owner != user.user_id && !manage {
        return Err(forbidden(
            "Only the token owner or a repository manager may revoke it",
        ));
    }
    lock_token_owner(&mut tx, owner).await?;
    revoke_tree(&mut tx, id).await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo_id),
        "token.revoke",
        &name,
        json!({"tokenId":id}),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct PickerToken {
    id: i64,
    name: String,
    owner_email: String,
    prefix: String,
    #[serde(serialize_with = "api_date::optional")]
    expires_at: Option<NaiveDateTime>,
    revoked: bool,
}

async fn picker(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Tokens<PickerToken>>> {
    let (repo_id, manage) = visibility(&state, &user, &key).await?;
    if !manage {
        return Err(forbidden("Repository manage access is required"));
    }
    let tokens = sqlx::query_as(
        "SELECT t.id,t.token_name AS name,u.email AS owner_email,t.token_prefix AS prefix,
                t.expires_at,t.is_revoked AS revoked
         FROM fullrepo_user_tokens t
         JOIN fullrepo_users u ON u.id=t.user_id
         JOIN fullrepo_repositories r ON r.id=$1
         WHERE (t.repository_id IS NULL OR t.repository_id=$1)
           AND (r.owner_id=t.user_id OR EXISTS (
                SELECT 1 FROM fullrepo_repo_permissions WHERE repository_id=$1 AND user_id=t.user_id))
           AND u.is_active AND NOT t.is_revoked AND (t.expires_at IS NULL OR t.expires_at > $2)
           AND NOT EXISTS (SELECT 1 FROM fullrepo_token_lineage(t.parent_token_id)
                           WHERE is_revoked OR expires_at <= $2)
         ORDER BY t.created_at DESC,t.id DESC",
    )
    .bind(repo_id).bind(now()).fetch_all(&state.pool).await?;
    Ok(Json(Tokens { tokens }))
}

pub(crate) async fn purge(
    pool: &PgPool,
    cutoff: NaiveDateTime,
) -> std::result::Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM fullrepo_user_tokens t WHERE t.repository_id IS NOT NULL
         AND EXISTS (SELECT 1 FROM fullrepo_token_lineage(t.id)
                     WHERE expires_at <= $1 OR revoked_at <= $1)",
    )
    .bind(cutoff)
    .execute(pool)
    .await?;
    Ok(())
}
