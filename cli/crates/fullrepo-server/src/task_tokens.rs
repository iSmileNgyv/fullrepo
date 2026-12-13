use crate::{
    api_date, audit,
    auth::{generate_token, lock_token_owner, now, revoke_tree, token_identity, ActorKind, User},
    branches,
    browse::branch_name,
    commits,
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
    routing::{delete, get, post},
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
        .route(
            "/api/repositories/{key}/task-tokens/{id}/finish",
            post(finish),
        )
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
    task_ref: Option<String>,
    from: Option<String>,
}

pub(crate) fn valid_task_ref(task_ref: &str) -> bool {
    let mut chars = task_ref.chars();
    task_ref.len() <= 100
        && chars
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

impl Create {
    fn validate(&self) -> Result<()> {
        if let Some(task_ref) = &self.task_ref {
            if !valid_task_ref(task_ref) || branch_name(&format!("ai/{task_ref}")).is_err() {
                return Err(ApiError::validation(
                    "taskRef",
                    "Use 1-100 letters, digits, '.', '_' or '-', starting with a letter or digit",
                ));
            }
        }
        branches::validate_start(self.from.as_deref())?;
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

    // A token derived from a branch-locked token stays on the same task and branch.
    let (task_ref, task_branch, new_branch) = match (&user.task_branch, user.token_id) {
        (Some(locked), Some(parent)) => {
            let inherited: Option<String> =
                sqlx::query_scalar("SELECT task_ref FROM fullrepo_user_tokens WHERE id=$1")
                    .bind(parent)
                    .fetch_one(&mut *tx)
                    .await?;
            if input.task_ref.is_some() && input.task_ref != inherited {
                return Err(user.forbid_outside_task_branch().unwrap_err());
            }
            (inherited, Some(locked.clone()), None)
        }
        _ => match &input.task_ref {
            Some(task_ref) => {
                let name = format!("ai/{task_ref}");
                let new_branch = if branches::read(&mut *tx, repo.id, &name).await?.is_some() {
                    None
                } else {
                    if !source.allows(Access::CreateBranch) {
                        return Err(forbidden(
                            "Branch creation access is required to start a task branch",
                        ));
                    }
                    let head = match input.from.as_deref().filter(|from| !from.trim().is_empty()) {
                        Some(reference) => {
                            Some(crate::files::resolve(&state.pool, repo.id, reference).await?)
                        }
                        None => commits::head(&mut tx, repo.id, &repo.default_branch).await?,
                    };
                    branches::insert(&mut tx, repo.id, &name, head.as_deref()).await?;
                    crate::webhooks::branch_created(&mut tx, &repo, &user, &name, head.as_deref())
                        .await?;
                    Some(name.clone())
                };
                (Some(task_ref.clone()), Some(name), new_branch)
            }
            None => (None, None, None),
        },
    };

    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fullrepo_user_tokens
             (user_id,token_name,token_hash,token_prefix,created_at,expires_at,is_revoked,repository_id,parent_token_id,kind,agent,task_ref,task_branch)
         VALUES ($1,$2,$3,$4,$5,$6,false,$7,$8,$9,$10,$11,$12) RETURNING id",
    )
    .bind(user.user_id).bind(&input.name).bind(hash).bind(prefix).bind(created).bind(expires)
    .bind(repo.id).bind(user.token_id).bind(kind.as_str()).bind(&agent)
    .bind(&task_ref).bind(&task_branch).fetch_one(&mut *tx).await?;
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
    if let Some(name) = &new_branch {
        audit::allowed(
            &state.pool,
            &user,
            Some(repo.id),
            "branch.create",
            name,
            json!({}),
        )
        .await;
    }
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
            "canMerge": can_merge, "kind": kind, "agent": agent,
            "taskRef": task_ref, "branch": task_branch, "finishedAt": null, "finishStatus": null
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
    task_ref: Option<String>,
    branch: Option<String>,
    #[serde(serialize_with = "api_date::optional")]
    finished_at: Option<NaiveDateTime>,
    finish_status: Option<String>,
}

const SUMMARY: &str = "SELECT t.id,t.token_name AS name,u.email AS owner_email,t.token_prefix AS prefix,
                ARRAY(SELECT path FROM fullrepo_path_rules
                      WHERE token_id=t.id AND task_scope AND access='write' ORDER BY id) AS writable_paths,
                p.can_merge,t.created_at,t.expires_at,t.last_used_at,t.is_revoked AS revoked,t.parent_token_id,t.kind,t.agent,
                t.task_ref,t.task_branch AS branch,t.finished_at,t.finish_status
         FROM fullrepo_user_tokens t
         JOIN fullrepo_users u ON u.id=t.user_id
         JOIN fullrepo_token_permissions p ON p.token_id=t.id AND p.repository_id=t.repository_id";

#[derive(Serialize)]
struct Tokens<T> {
    tokens: Vec<T>,
}

pub(crate) async fn visibility(state: &AppState, user: &User, key: &str) -> Result<(i64, bool)> {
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
    let tokens = sqlx::query_as(&format!(
        "{SUMMARY} WHERE t.repository_id=$1 AND ($2 OR t.user_id=$3)
         ORDER BY t.created_at DESC,t.id DESC"
    ))
    .bind(repo_id)
    .bind(manage)
    .bind(user.user_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(Tokens { tokens }))
}

/// Tokens of one task that the caller may see (own, or all for a manager).
pub(crate) async fn task_summaries(
    pool: &PgPool,
    repo_id: i64,
    task_ref: &str,
    manage: bool,
    user_id: i64,
) -> Result<Vec<Value>> {
    let tokens: Vec<Summary> = sqlx::query_as(&format!(
        "{SUMMARY} WHERE t.repository_id=$1 AND t.task_ref=$4 AND ($2 OR t.user_id=$3)
         ORDER BY t.created_at DESC,t.id DESC"
    ))
    .bind(repo_id)
    .bind(manage)
    .bind(user_id)
    .bind(task_ref)
    .fetch_all(pool)
    .await?;
    Ok(tokens
        .iter()
        .map(|token| serde_json::to_value(token).expect("summary serializes"))
        .collect())
}

#[derive(Deserialize)]
struct Finish {
    status: String,
    summary: String,
}

async fn finish(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(input): Input<Finish>,
) -> Result<Json<Value>> {
    let (repo_id, manage) = visibility(&state, &user, &key).await?;
    if !matches!(input.status.as_str(), "done" | "failed" | "cancelled") {
        return Err(ApiError::validation(
            "status",
            "Use done, failed or cancelled",
        ));
    }
    if !(1..=50_000).contains(&input.summary.chars().count())
        || input.summary.trim().is_empty()
        || input.summary.contains('\0')
    {
        return Err(ApiError::validation(
            "summary",
            "Use 1-50000 characters without NUL",
        ));
    }
    let repo = repository(&state.pool, &key).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo_id).await?;
    let owner: i64 = sqlx::query_scalar(
        "SELECT user_id FROM fullrepo_user_tokens WHERE repository_id=$1 AND id=$2",
    )
    .bind(repo_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(token_not_found)?;
    lock_token_owner(&mut tx, owner).await?;
    let (task_ref, task_branch, revoked, finished): (Option<String>, Option<String>, bool, bool) =
        sqlx::query_as(
            "SELECT task_ref,task_branch,is_revoked,finished_at IS NOT NULL
             FROM fullrepo_user_tokens WHERE id=$1 FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    // A task token may only finish itself; a person must own the token or manage the repository.
    let allowed = if user.task_repository_id.is_some() {
        user.token_id == Some(id)
    } else {
        owner == user.user_id || manage
    };
    if !allowed {
        return Err(forbidden(
            "Only the task token, its owner or a repository manager may finish it",
        ));
    }
    let Some(task_ref) = task_ref else {
        return Err(ApiError::bad("Token has no taskRef"));
    };
    if revoked || finished {
        return Err(ApiError::new(
            409,
            "task_already_finished",
            "Task token is already finished or revoked",
        ));
    }
    let branch = task_branch.unwrap_or_else(|| format!("ai/{task_ref}"));
    let (page_id, version) = crate::docs::save_report(
        &mut tx,
        repo_id,
        &user,
        &task_ref,
        &input.summary,
        &format!("Task {task_ref} finished: {}", input.status),
    )
    .await?;
    let finished_at = now();
    sqlx::query("UPDATE fullrepo_user_tokens SET finished_at=$2,finish_status=$3 WHERE id=$1")
        .bind(id)
        .bind(finished_at)
        .bind(&input.status)
        .execute(&mut *tx)
        .await?;
    revoke_tree(&mut tx, id).await?;
    crate::webhooks::task_finished(
        &mut tx,
        &repo,
        &user,
        &task_ref,
        &branch,
        &input.status,
        id,
        page_id,
        version,
        &api_date::format(finished_at),
    )
    .await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo_id),
        "task.finish",
        &task_ref,
        json!({"tokenId":id,"taskRef":task_ref,"status":input.status,"reportPageId":page_id}),
    )
    .await;
    let token: Summary = sqlx::query_as(&format!("{SUMMARY} WHERE t.id=$1"))
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    Ok(Json(
        json!({"token":token,"report":{"pageId":page_id,"version":version}}),
    ))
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
