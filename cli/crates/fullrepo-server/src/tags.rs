use crate::{
    audit,
    auth::User,
    browse::{commit_id, commit_not_found},
    error::{ApiError, Input, Result},
    repositories::{authorized, lock, Access},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use fullrepo_core::paths::remote_branch_error;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::BTreeMap;

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/repositories/{key}/tags/{*name}",
        post(create).delete(remove),
    )
}

fn validate_name(name: &str) -> Result<()> {
    if let Some(reason) = remote_branch_error(name) {
        return Err(ApiError::new(
            422,
            "invalid_request",
            format!("Invalid tag name '{name}': {reason}"),
        ));
    }
    Ok(())
}

pub async fn refs(pool: &PgPool, repo: i64) -> Result<BTreeMap<String, String>> {
    Ok(sqlx::query_as::<_, (String, String)>(
        "SELECT name, commit_id FROM fullrepo_tags WHERE repository_id=$1",
    )
    .bind(repo)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect())
}

pub async fn resolve<'a>(
    db: impl sqlx::PgExecutor<'a>,
    repo: i64,
    name: &str,
) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar(
            "SELECT commit_id FROM fullrepo_tags WHERE repository_id=$1 AND name=$2",
        )
        .bind(repo)
        .bind(name)
        .fetch_optional(db)
        .await?,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    commit_id: String,
    message: Option<String>,
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, name)): Path<(String, String)>,
    Input(input): Input<Create>,
) -> Result<(StatusCode, Json<Value>)> {
    let repo = authorized(&state.pool, &user, &key, Access::CreateTag).await?;
    user.forbid_outside_task_branch()?;
    validate_name(&name)?;
    commit_id(&input.commit_id)?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let affected = sqlx::query(
        "INSERT INTO fullrepo_tags (repository_id,name,commit_id,message)
         SELECT repository_id,$2,commit_id,$4 FROM fullrepo_commits
         WHERE repository_id=$1 AND commit_id=$3
         ON CONFLICT (repository_id,name) DO NOTHING",
    )
    .bind(repo.id)
    .bind(&name)
    .bind(&input.commit_id)
    .bind(&input.message)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if affected == 0 {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM fullrepo_tags WHERE repository_id=$1 AND name=$2)",
        )
        .bind(repo.id)
        .bind(&name)
        .fetch_one(&mut *tx)
        .await?;
        return Err(if exists {
            ApiError::new(
                409,
                "tag_already_exists",
                format!("Tag already exists: {name}"),
            )
        } else {
            commit_not_found(&input.commit_id)
        });
    }
    crate::webhooks::tag_created(
        &mut tx,
        &repo,
        &user,
        &name,
        &input.commit_id,
        input.message.as_deref(),
    )
    .await?;
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "tag.create",
        &name,
        json!({}),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(json!({"name":name,"commitId":input.commit_id,"message":input.message})),
    ))
}

async fn remove(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, name)): Path<(String, String)>,
) -> Result<StatusCode> {
    let repo = authorized(&state.pool, &user, &key, Access::DeleteTag).await?;
    user.forbid_outside_task_branch()?;
    validate_name(&name)?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let affected = sqlx::query("DELETE FROM fullrepo_tags WHERE repository_id=$1 AND name=$2")
        .bind(repo.id)
        .bind(&name)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if affected == 0 {
        return Err(ApiError::new(
            404,
            "tag_not_found",
            format!("Tag not found: {name}"),
        ));
    }
    tx.commit().await?;
    audit::allowed(
        &state.pool,
        &user,
        Some(repo.id),
        "tag.delete",
        &name,
        json!({}),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}
