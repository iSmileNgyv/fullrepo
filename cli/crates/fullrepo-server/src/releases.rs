use crate::{
    api_date,
    auth::{now, User},
    commits,
    error::{ApiError, Input, Params, Result},
    repositories::{authorized, check_key, lock, Access},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use std::collections::{HashMap, HashSet};

pub mod assets;

/// Creates the S3.2 columns and the asset table (idempotent).
pub async fn prepare(pool: &PgPool) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(12100314)")
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("releases/schema.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(assets::routes())
        .route("/api/repositories/{key}/releases", get(list).post(create))
        .route("/api/repositories/{key}/releases/latest", get(latest))
        .route(
            "/api/repositories/{key}/releases/{version}",
            get(get_version),
        )
        .route("/api/repositories/{key}/releases/recommend", get(recommend))
        .route(
            "/api/repositories/{key}/releases/{version}/publish",
            axum::routing::post(publish).delete(withdraw),
        )
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Release {
    id: i64,
    version: String,
    version_type: Option<String>,
    message: Option<String>,
    snapshot_commit_id: Option<String>,
    created_by: Option<String>,
    #[serde(serialize_with = "api_date::optional")]
    created_at: Option<NaiveDateTime>,
    channel: String,
    compatibility: Option<Value>,
    source_commit: Option<String>,
    #[serde(serialize_with = "api_date::optional")]
    published_at: Option<NaiveDateTime>,
    #[sqlx(skip)]
    tasks: Vec<Task>,
    #[sqlx(skip)]
    assets: Vec<assets::Asset>,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Task {
    #[serde(skip)]
    release_id: i64,
    jira_issue_key: String,
    jira_issue_type: Option<String>,
    version_type: Option<String>,
}

const SELECT: &str = "SELECT r.id,r.version,r.version_type,r.message,r.snapshot_commit_id,
    u.email AS created_by,r.created_at,r.channel,r.compatibility,r.source_commit,r.published_at FROM fullrepo_releases r LEFT JOIN fullrepo_users u ON r.created_by=u.id";

async fn tasks(connection: &mut PgConnection, releases: &mut [Release]) -> Result<()> {
    let ids: Vec<_> = releases.iter().map(|release| release.id).collect();
    let mut by_release = HashMap::<i64, Vec<Task>>::new();
    for task in sqlx::query_as::<_, Task>(
        "SELECT release_id,jira_issue_key,jira_issue_type,version_type
        FROM fullrepo_release_tasks WHERE release_id=ANY($1) ORDER BY id",
    )
    .bind(&ids)
    .fetch_all(&mut *connection)
    .await?
    {
        by_release.entry(task.release_id).or_default().push(task);
    }
    let mut files = assets::of_releases(&mut *connection, &ids).await?;
    for release in releases {
        release.tasks = by_release.remove(&release.id).unwrap_or_default();
        release.assets = files.remove(&release.id).unwrap_or_default();
    }
    Ok(())
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Vec<Release>>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut connection = state.pool.acquire().await?;
    let mut releases = sqlx::query_as(&format!(
        "{SELECT} WHERE r.repository_id=$1 ORDER BY r.created_at DESC"
    ))
    .bind(repo.id)
    .fetch_all(&mut *connection)
    .await?;
    tasks(&mut connection, &mut releases).await?;
    Ok(Json(releases))
}

async fn find(
    pool: &PgPool,
    user: &User,
    key: &str,
    version: Option<&str>,
    channel: Option<&str>,
) -> Result<Json<Release>> {
    check_key(key)?;
    let repo = authorized(pool, user, key, Access::Read).await?;
    let mut connection = pool.acquire().await?;
    let mut release = match channel {
        // Newest by semantic version among the releases the channel receives.
        Some(channel) => {
            let candidates: Vec<(i64, String, String)> =
                sqlx::query_as("SELECT id,version,channel FROM fullrepo_releases WHERE repository_id=$1")
                    .bind(repo.id)
                    .fetch_all(&mut *connection)
                    .await?;
            let newest = fullrepo_remote::release::newest(&candidates, channel, |r| (&r.1, &r.2))
                .map_err(ApiError::bad)?
                .map(|r| r.0);
            match newest {
                Some(id) => sqlx::query_as(&format!("{SELECT} WHERE r.id=$1"))
                    .bind(id)
                    .fetch_optional(&mut *connection)
                    .await?,
                None => None,
            }
        }
        None => sqlx::query_as(&format!(
            "{SELECT} WHERE r.repository_id=$1
            AND ($2::varchar IS NULL OR r.version=$2) ORDER BY r.created_at DESC LIMIT 1"
        ))
        .bind(repo.id)
        .bind(version)
        .fetch_optional(&mut *connection)
        .await?,
    }
    .ok_or_else(|| {
        ApiError::new(
            404,
            "release_not_found",
            match version {
                Some(version) => format!("Release not found: {version}"),
                None => format!("No releases found for repository: {key}"),
            },
        )
    })?;
    tasks(&mut connection, std::slice::from_mut(&mut release)).await?;
    Ok(Json(release))
}

#[derive(Deserialize)]
struct Latest {
    channel: Option<String>,
}

/// The newest release: by creation time, or with `?channel=` by semantic version on that channel.
async fn latest(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<Latest>,
) -> Result<Json<Release>> {
    find(&state.pool, &user, &key, None, query.channel.as_deref()).await
}

async fn get_version(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, version)): Path<(String, String)>,
) -> Result<Json<Release>> {
    find(&state.pool, &user, &key, Some(&version), None).await
}

async fn current(connection: &mut PgConnection, repo: i64) -> Result<String> {
    Ok(sqlx::query_scalar("SELECT version FROM fullrepo_releases WHERE repository_id=$1 ORDER BY created_at DESC LIMIT 1")
        .bind(repo).fetch_optional(connection).await?.unwrap_or_else(|| "0.0.0".into()))
}

fn increment(version: &str, kind: &str) -> Result<String> {
    let parts: std::result::Result<Vec<i32>, _> = version
        .trim()
        .split_terminator('.')
        .map(str::parse)
        .collect();
    let parts =
        parts.map_err(|_| ApiError::bad(format!("Invalid semantic version format: {version}")))?;
    let [major, minor, patch] = parts.as_slice() else {
        return Err(ApiError::bad(format!(
            "Invalid semantic version format: {version}"
        )));
    };
    match kind.to_ascii_uppercase().as_str() {
        "MAJOR" => Ok(format!("{}.0.0", major.wrapping_add(1))),
        "MINOR" => Ok(format!("{major}.{}.0", minor.wrapping_add(1))),
        "PATCH" => Ok(format!("{major}.{minor}.{}", patch.wrapping_add(1))),
        _ => Err(ApiError::bad(format!("Invalid version type: {kind}"))),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recommendation {
    jira_issues: Option<String>,
}

async fn recommend(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<Recommendation>,
) -> Result<Json<Value>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut connection = state.pool.acquire().await?;
    let current_version = current(&mut connection, repo.id).await?;
    let tasks = query
        .jira_issues
        .filter(|value| !value.is_empty())
        .map_or(0, |value| value.split(',').count());
    let (version_type, reason) = if tasks > 0 {
        ("MINOR", format!("{tasks} new feature(s) added"))
    } else {
        ("PATCH", "0 bug fix(es)".into())
    };
    Ok(Json(
        json!({"currentVersion":current_version,"recommendedVersion":increment(&current_version,version_type)?,
        "versionType":version_type,"reason":reason,"breakdown":{"MAJOR":0,"PATCH":0,"MINOR":tasks}}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    version: Option<String>,
    version_type: Option<String>,
    message: Option<String>,
    jira_issue_keys: Option<Vec<String>>,
    /// `stable` (default) or `beta`; a pre-release version defaults to and must be `beta`.
    channel: Option<String>,
    compatibility: Option<fullrepo_remote::release::Compatibility>,
    /// The commit the release's binaries were built from, when it is not the snapshot.
    source_commit: Option<String>,
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Create>,
) -> Result<(StatusCode, Json<Release>)> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let (branch,enabled): (String,bool) = sqlx::query_as("SELECT r.default_branch,coalesce(s.release_enabled,false)
        FROM fullrepo_repositories r LEFT JOIN fullrepo_repository_settings s ON s.repository_id=r.id WHERE r.id=$1")
        .bind(repo.id).fetch_one(&mut *tx).await?;
    if !enabled {
        return Err(ApiError::bad("Release is disabled for this repository"));
    }
    let user_id: i64 =
        sqlx::query_scalar("SELECT id FROM fullrepo_users WHERE email=$1 AND is_active")
            .bind(&user.email)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ApiError::internal("release author not found"))?;
    let head = commits::head(&mut tx, repo.id, &branch)
        .await?
        .ok_or_else(|| ApiError::bad("Cannot create release: default branch has no commits"))?;
    let version = match input
        .version
        .as_deref()
        .map(str::trim)
        .filter(|version| !version.is_empty())
    {
        Some(version) => version.to_owned(),
        None => increment(
            &current(&mut tx, repo.id).await?,
            input.version_type.as_deref().unwrap_or("MINOR"),
        )?,
    };
    let channel = channel_of(&version, input.channel.as_deref())?;
    let compatibility = match &input.compatibility {
        Some(compatibility) => {
            for minimum in [&compatibility.minimum_server, &compatibility.minimum_cli]
                .into_iter()
                .flatten()
            {
                fullrepo_remote::release::parse_version(minimum)
                    .map_err(|error| ApiError::validation("compatibility", &error))?;
            }
            Some(serde_json::to_value(compatibility).map_err(ApiError::internal)?)
        }
        None => None,
    };
    if let Some(commit) = &input.source_commit {
        if commit.is_empty()
            || commit.len() > 128
            || !commit.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
        {
            return Err(ApiError::validation("sourceCommit", "Invalid commit id"));
        }
    }
    let created_at = now();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fullrepo_releases
        (repository_id,version,version_type,message,snapshot_commit_id,created_by,created_at,channel,compatibility,source_commit)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT(repository_id,version) DO NOTHING RETURNING id",
    )
    .bind(repo.id)
    .bind(&version)
    .bind(&input.version_type)
    .bind(&input.message)
    .bind(&head)
    .bind(user_id)
    .bind(created_at)
    .bind(&channel)
    .bind(&compatibility)
    .bind(&input.source_commit)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        ApiError::new(
            409,
            "release_already_exists",
            format!("Release version already exists: {version}"),
        )
    })?;
    let mut issues = HashSet::new();
    let mut tasks = Vec::new();
    for issue in input.jira_issue_keys.unwrap_or_default() {
        if !issues.insert(issue.clone()) {
            return Err(ApiError::bad(format!("Duplicate release task: {issue}")));
        }
        sqlx::query("INSERT INTO fullrepo_release_tasks (release_id,jira_issue_key,jira_issue_type,version_type)
            VALUES ($1,$2,'Story','MINOR')").bind(id).bind(&issue).execute(&mut *tx).await?;
        tasks.push(Task {
            release_id: id,
            jira_issue_key: issue,
            jira_issue_type: Some("Story".into()),
            version_type: Some("MINOR".into()),
        });
    }
    crate::webhooks::release_created(
        &mut tx,
        &repo,
        &user,
        json!({"id":id,"version":version,"versionType":input.version_type,"message":input.message,
            "snapshotCommitId":head,"createdBy":user.email,"channel":channel}),
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(Release {
            id,
            version,
            version_type: input.version_type,
            message: input.message,
            snapshot_commit_id: Some(head),
            created_by: Some(user.email),
            created_at: Some(created_at),
            channel,
            compatibility,
            source_commit: input.source_commit,
            published_at: None,
            tasks,
            assets: Vec::new(),
        }),
    ))
}

/// The channel of a new release. Without one: `beta` for a semantic pre-release, else `stable`
/// (versions that are not semantic versions keep working as before).
fn channel_of(version: &str, requested: Option<&str>) -> Result<String> {
    use fullrepo_remote::release::{check_channel, parse_version, BETA, STABLE};
    match requested.map(str::trim).filter(|channel| !channel.is_empty()) {
        Some(channel) => {
            check_channel(version, channel).map_err(|error| ApiError::validation("channel", &error))?;
            Ok(channel.to_owned())
        }
        None => Ok(match parse_version(version) {
            Ok(parsed) if !parsed.pre.is_empty() => BETA,
            _ => STABLE,
        }
        .to_owned()),
    }
}

/// `POST .../releases/{version}/publish`: offers a complete release at `/api/downloads` (when this
/// repository is the downloads repository). It needs a semantic version and at least one asset.
async fn publish(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, version)): Path<(String, String)>,
) -> Result<Json<Release>> {
    check_key(&key)?;
    // Publishing makes the assets downloadable without sign-in: repository managers only.
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let (id, channel): (i64, String) = sqlx::query_as(
        "SELECT id,channel FROM fullrepo_releases WHERE repository_id=$1 AND version=$2",
    )
    .bind(repo.id)
    .bind(&version)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::new(404, "release_not_found", format!("Release not found: {version}")))?;
    fullrepo_remote::release::check_channel(&version, &channel)
        .map_err(|error| ApiError::validation("version", &error))?;
    let assets: i64 =
        sqlx::query_scalar("SELECT count(*) FROM fullrepo_release_assets WHERE release_id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if assets == 0 {
        return Err(ApiError::new(
            409,
            "release_incomplete",
            "Upload the release's assets before publishing it",
        ));
    }
    // The assets must form a valid manifest (one build per component and platform, valid hashes).
    let files = assets::of_releases(&mut tx, &[id]).await?.remove(&id).unwrap_or_default();
    let mut seen = HashSet::new();
    for file in &files {
        if file.component != "checksums" && !seen.insert((&file.component, &file.os, &file.arch)) {
            return Err(ApiError::new(
                409,
                "release_ambiguous",
                format!("More than one {} asset for {} {}", file.component, file.os, file.arch),
            ));
        }
    }
    sqlx::query("UPDATE fullrepo_releases SET published_at=coalesce(published_at,$2) WHERE id=$1")
        .bind(id)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(repo = %key, %version, "release published");
    find(&state.pool, &user, &key, Some(&version), None).await
}

/// `DELETE .../releases/{version}/publish`: withdraws a published release from the downloads
/// (repository managers). Its assets stay; the previous release becomes the newest again.
async fn withdraw(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, version)): Path<(String, String)>,
) -> Result<Json<Release>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let updated = sqlx::query(
        "UPDATE fullrepo_releases SET published_at=NULL WHERE repository_id=$1 AND version=$2",
    )
    .bind(repo.id)
    .bind(&version)
    .execute(&state.pool)
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(ApiError::new(404, "release_not_found", format!("Release not found: {version}")));
    }
    tracing::info!(repo = %key, %version, "release withdrawn from downloads");
    find(&state.pool, &user, &key, Some(&version), None).await
}
