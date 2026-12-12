//! Release assets (S3.2): files attached to a repository release, such as prebuilt binaries.
//!
//! Each asset is uploaded once with its SHA-256, checked while it streams to disk, and is
//! immutable afterwards: the same name with the same content is accepted again (idempotent
//! publishing), other content under that name is refused. Files are stored by content hash under
//! `<blob path>/.releases/`, a directory no repository key can name, so blob GC never sees them.
//! They are part of the blob volume and therefore of its backup.

use crate::{
    api_date,
    auth::{now, User},
    error::{ApiError, Params, Result},
    repositories::{authorized, check_key, lock, Access},
    AppState,
};
use axum::{
    body::Body,
    extract::{Extension, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::NaiveDateTime;
use futures_util::StreamExt;
use fullrepo_remote::release::{check_asset_name, hex, is_sha256};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::{
    collections::HashMap,
    path::{Path as FsPath, PathBuf},
};
use tokio::io::AsyncWriteExt;

pub const CHECKSUM_HEADER: &str = "x-checksum-sha256";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/releases/{version}/assets", get(list))
        .route(
            "/api/repositories/{key}/releases/{version}/assets/{name}",
            get(download).put(upload).delete(remove),
        )
}

#[derive(Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    #[serde(skip)]
    pub release_id: i64,
    pub name: String,
    pub component: String,
    pub os: String,
    pub arch: String,
    pub target: Option<String>,
    pub agent: Option<bool>,
    pub size: i64,
    pub sha256: String,
    pub content_type: String,
    #[serde(serialize_with = "api_date::required")]
    pub created_at: NaiveDateTime,
}

const SELECT: &str = "SELECT release_id,name,component,os,arch,target,agent,size,sha256,content_type,created_at
    FROM fullrepo_release_assets";

pub async fn of_releases(
    connection: &mut PgConnection,
    ids: &[i64],
) -> Result<HashMap<i64, Vec<Asset>>> {
    let mut by_release = HashMap::<i64, Vec<Asset>>::new();
    for asset in sqlx::query_as::<_, Asset>(&format!(
        "{SELECT} WHERE release_id=ANY($1) ORDER BY name"
    ))
    .bind(ids)
    .fetch_all(connection)
    .await?
    {
        by_release.entry(asset.release_id).or_default().push(asset);
    }
    Ok(by_release)
}

/// Where an asset with this content lives.
pub fn path(base: &FsPath, sha256: &str) -> PathBuf {
    base.join(".releases").join(&sha256[..2]).join(&sha256[2..])
}

async fn release_id(connection: &mut PgConnection, repo: i64, version: &str) -> Result<i64> {
    sqlx::query_scalar("SELECT id FROM fullrepo_releases WHERE repository_id=$1 AND version=$2")
        .bind(repo)
        .bind(version)
        .fetch_optional(connection)
        .await?
        .ok_or_else(|| {
            ApiError::new(404, "release_not_found", format!("Release not found: {version}"))
        })
}

/// A published release is frozen: its assets can be neither added nor removed (withdraw it first),
/// so what installers resolve cannot change under a published version.
async fn ensure_unpublished(connection: &mut PgConnection, release: i64, version: &str) -> Result<()> {
    let published: bool = sqlx::query_scalar(
        "SELECT published_at IS NOT NULL FROM fullrepo_releases WHERE id=$1",
    )
    .bind(release)
    .fetch_one(connection)
    .await?;
    if published {
        return Err(ApiError::new(
            409,
            "release_published",
            format!("Release {version} is published; withdraw it before changing its assets"),
        ));
    }
    Ok(())
}

pub async fn find(connection: &mut PgConnection, release: i64, name: &str) -> Result<Asset> {
    sqlx::query_as(&format!("{SELECT} WHERE release_id=$1 AND name=$2"))
        .bind(release)
        .bind(name)
        .fetch_optional(connection)
        .await?
        .ok_or_else(|| ApiError::new(404, "asset_not_found", format!("Asset not found: {name}")))
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, version)): Path<(String, String)>,
) -> Result<Json<Vec<Asset>>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut connection = state.pool.acquire().await?;
    let release = release_id(&mut connection, repo.id, &version).await?;
    Ok(Json(
        of_releases(&mut connection, &[release])
            .await?
            .remove(&release)
            .unwrap_or_default(),
    ))
}

async fn download(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, version, name)): Path<(String, String, String)>,
) -> Result<Response> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut connection = state.pool.acquire().await?;
    let release = release_id(&mut connection, repo.id, &version).await?;
    let asset = find(&mut connection, release, &name).await?;
    drop(connection);
    serve(&state.config.fullrepo.storage.local.base_path, &asset).await
}

/// The asset's bytes with its length, type and SHA-256 (`X-Checksum-Sha256`, `ETag`).
pub async fn serve(base: &FsPath, asset: &Asset) -> Result<Response> {
    let file = tokio::fs::File::open(path(base, &asset.sha256))
        .await
        .map_err(|error| {
            tracing::error!(asset = %asset.name, sha256 = %asset.sha256, %error, "release asset file missing");
            ApiError::new(500, "asset_unavailable", format!("Asset file unavailable: {}", asset.name))
        })?;
    let mut response =
        Body::from_stream(tokio_util::io::ReaderStream::with_capacity(file, 64 * 1024))
            .into_response();
    let headers = response.headers_mut();
    let value = |text: &str| HeaderValue::from_str(text).map_err(ApiError::internal);
    headers.insert(header::CONTENT_TYPE, value(&asset.content_type)?);
    headers.insert(header::CONTENT_LENGTH, value(&asset.size.to_string())?);
    headers.insert(CHECKSUM_HEADER, value(&asset.sha256)?);
    headers.insert(header::ETAG, value(&format!("\"{}\"", asset.sha256))?);
    headers.insert(
        header::CONTENT_DISPOSITION,
        value(&format!("attachment; filename=\"{}\"", asset.name))?,
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=300"));
    Ok(response)
}

#[derive(Deserialize)]
struct Upload {
    component: String,
    os: Option<String>,
    arch: Option<String>,
    target: Option<String>,
    agent: Option<bool>,
}

fn check_field(field: &str, value: &str, allowed: Option<&[&str]>) -> Result<()> {
    let valid = match allowed {
        Some(allowed) => allowed.contains(&value),
        None => {
            (1..=64).contains(&value.len())
                && value
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.'))
        }
    };
    if valid {
        Ok(())
    } else {
        Err(ApiError::validation(field, "Invalid value"))
    }
}

fn content_type(name: &str) -> &'static str {
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") || name.ends_with(".gz") {
        "application/gzip"
    } else if name.ends_with(".zip") || name.ends_with(".vsix") {
        "application/zip"
    } else if name.ends_with(".json") {
        "application/json"
    } else if name.ends_with(".txt") || name.ends_with(".md") || name == "SHA256SUMS" {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

/// `PUT .../releases/{version}/assets/{name}?component=&os=&arch=[&target=][&agent=]` with the
/// raw bytes and `X-Checksum-Sha256`. 201 when stored, 200 when the same content is already there.
async fn upload(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, version, name)): Path<(String, String, String)>,
    Params(query): Params<Upload>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<Asset>)> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    check_asset_name(&name).map_err(|error| ApiError::validation("name", &error))?;
    let expected = headers
        .get(CHECKSUM_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_ascii_lowercase)
        .filter(|value| is_sha256(value))
        .ok_or_else(|| {
            ApiError::new(
                400,
                "checksum_required",
                "X-Checksum-Sha256 with the SHA-256 of the body is required",
            )
        })?;
    let os = query.os.unwrap_or_else(|| "any".into());
    let arch = query.arch.unwrap_or_else(|| "any".into());
    check_field("component", &query.component, None)?;
    check_field("os", &os, Some(&["macos", "linux", "windows", "any"]))?;
    check_field("arch", &arch, Some(&["arm64", "x86_64", "any"]))?;
    if let Some(target) = &query.target {
        check_field("target", target, None)?;
    }
    {
        let mut connection = state.pool.acquire().await?;
        let release = release_id(&mut connection, repo.id, &version).await?;
        if let Ok(existing) = find(&mut connection, release, &name).await {
            return if existing.sha256 == expected {
                Ok((StatusCode::OK, Json(existing)))
            } else {
                Err(asset_exists(&name))
            };
        }
        ensure_unpublished(&mut connection, release, &version).await?;
    }
    let base = &state.config.fullrepo.storage.local.base_path;
    let max = state.config.fullrepo.releases.max_asset_bytes;
    let (sha256, size) = store(base, body, max, &expected).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let release = release_id(&mut tx, repo.id, &version).await?;
    ensure_unpublished(&mut tx, release, &version).await?;
    let user_id: Option<i64> =
        sqlx::query_scalar("SELECT id FROM fullrepo_users WHERE email=$1 AND is_active")
            .bind(&user.email)
            .fetch_optional(&mut *tx)
            .await?;
    let inserted: Option<Asset> = sqlx::query_as(
        "INSERT INTO fullrepo_release_assets
        (release_id,name,component,os,arch,target,agent,size,sha256,content_type,uploaded_by,created_at)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT (release_id,name) DO NOTHING
        RETURNING release_id,name,component,os,arch,target,agent,size,sha256,content_type,created_at",
    )
    .bind(release)
    .bind(&name)
    .bind(&query.component)
    .bind(&os)
    .bind(&arch)
    .bind(&query.target)
    .bind(query.agent)
    .bind(i64::try_from(size).map_err(ApiError::internal)?)
    .bind(&sha256)
    .bind(content_type(&name))
    .bind(user_id)
    .bind(now())
    .fetch_optional(&mut *tx)
    .await?;
    let asset = match inserted {
        Some(asset) => asset,
        // Uploaded concurrently under the same name.
        None => {
            let existing = find(&mut tx, release, &name).await?;
            if existing.sha256 != sha256 {
                return Err(asset_exists(&name));
            }
            tx.commit().await?;
            return Ok((StatusCode::OK, Json(existing)));
        }
    };
    tx.commit().await?;
    tracing::info!(repo = %key, %version, asset = %name, %sha256, size, "release asset stored");
    Ok((StatusCode::CREATED, Json(asset)))
}

fn asset_exists(name: &str) -> ApiError {
    ApiError::new(
        409,
        "asset_exists",
        format!("Asset {name} already exists with other content; assets are immutable (delete it first)"),
    )
}

/// Streams `body` to a temporary file, hashing it; keeps it under its hash when the hash and the
/// size limit hold.
async fn store(base: &FsPath, body: Body, max: u64, expected: &str) -> Result<(String, u64)> {
    let dir = base.join(".releases");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(ApiError::internal)?;
    let temp = tempfile::Builder::new()
        .prefix("upload-")
        .tempfile_in(&dir)
        .map_err(ApiError::internal)?;
    let (std_file, temp_path) = temp.into_parts();
    let mut file = tokio::fs::File::from_std(std_file);
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| ApiError::bad(format!("Upload interrupted: {error}")))?;
        size += chunk.len() as u64;
        if size > max {
            return Err(ApiError::new(
                413,
                "asset_too_large",
                format!("Assets are limited to {max} bytes"),
            ));
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(ApiError::internal)?;
    }
    let sha256 = hex(&hasher.finalize());
    if sha256 != expected {
        return Err(ApiError::new(
            400,
            "checksum_mismatch",
            format!("The body's SHA-256 is {sha256}, not {expected}"),
        ));
    }
    if size == 0 {
        return Err(ApiError::bad("Empty asset"));
    }
    file.sync_all().await.map_err(ApiError::internal)?;
    drop(file);
    let target = path(base, &sha256);
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(ApiError::internal)?;
    }
    // Same content, same name: an existing file is identical, so keeping either is right.
    temp_path
        .persist(&target)
        .map_err(|error| ApiError::internal(error.error))?;
    Ok((sha256, size))
}

/// SHA-256 of every asset of a repository's releases (before they are deleted).
pub async fn hashes_of_repository(connection: &mut PgConnection, repo: i64) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT a.sha256 FROM fullrepo_release_assets a JOIN fullrepo_releases r ON r.id=a.release_id
        WHERE r.repository_id=$1",
    )
    .bind(repo)
    .fetch_all(connection)
    .await?)
}

/// Removes the files of `hashes` that no remaining asset uses (after their rows were deleted).
pub async fn remove_unused_files(state: &AppState, hashes: Vec<String>) {
    for sha256 in hashes {
        let used = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM fullrepo_release_assets WHERE sha256=$1)",
        )
        .bind(&sha256)
        .fetch_one(&state.pool)
        .await;
        if !matches!(used, Ok(false)) || !is_sha256(&sha256) {
            continue;
        }
        let file = path(&state.config.fullrepo.storage.local.base_path, &sha256);
        if let Err(error) = tokio::fs::remove_file(&file).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%sha256, %error, "release asset file not deleted");
            }
        }
    }
}

/// `DELETE .../assets/{name}`: repository managers only. The file goes when no asset uses it.
async fn remove(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, version, name)): Path<(String, String, String)>,
) -> Result<StatusCode> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let release = release_id(&mut tx, repo.id, &version).await?;
    ensure_unpublished(&mut tx, release, &version).await?;
    let asset = find(&mut tx, release, &name).await?;
    sqlx::query("DELETE FROM fullrepo_release_assets WHERE release_id=$1 AND name=$2")
        .bind(release)
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    let still_used: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fullrepo_release_assets WHERE sha256=$1)",
    )
    .bind(&asset.sha256)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    if !still_used {
        let file = path(&state.config.fullrepo.storage.local.base_path, &asset.sha256);
        if let Err(error) = tokio::fs::remove_file(&file).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(asset = %name, %error, "release asset file not deleted");
            }
        }
    }
    tracing::info!(repo = %key, %version, asset = %name, "release asset deleted");
    Ok(StatusCode::NO_CONTENT)
}
