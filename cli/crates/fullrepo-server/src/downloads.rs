//! Version and public downloads (S3.2).
//!
//! `GET /api/version` is always on. The downloads are on when `releases.downloads-repository` names a
//! repository: its **published** releases, their notes and assets are then readable without signing
//! in, so a new device can install `fr` before it has credentials. Nothing else of that repository
//! (code, history, pull requests) becomes public. These endpoints are also the backend of a future
//! Downloads and Releases page.

use crate::{
    api_date,
    error::{ApiError, Params, Result},
    releases::assets::{self, Asset},
    AppState,
};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::NaiveDateTime;
use fullrepo_remote::release::{
    self, Artifact, Compatibility, Manifest, ServerVersion, MANIFEST_SCHEMA, PRODUCT,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/version", get(version))
        .route("/api/downloads", get(overview))
        .route("/api/downloads/manifest", get(manifest))
        .route("/api/downloads/resolve", get(resolve))
        .route("/api/downloads/homebrew/fullrepo.rb", get(homebrew))
        .route("/api/downloads/{version}/{name}", get(download))
        .route("/install.sh", get(install_script))
}

/// What this server is and which clients it accepts.
pub fn server_version(state: &AppState) -> ServerVersion {
    ServerVersion {
        product: PRODUCT.into(),
        version: release::VERSION.into(),
        commit: release::COMMIT.map(str::to_owned),
        runner_protocol: fullrepo_runner::protocol::PROTOCOL,
        minimum_client: state.config.fullrepo.releases.minimum_client.clone(),
        downloads: !state.config.fullrepo.releases.downloads_repository.is_empty(),
    }
}

async fn version(State(state): State<AppState>) -> Json<ServerVersion> {
    Json(server_version(&state))
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    version: String,
    channel: String,
    message: Option<String>,
    snapshot_commit_id: Option<String>,
    source_commit: Option<String>,
    compatibility: Option<Value>,
    published_at: Option<NaiveDateTime>,
}

/// Published releases of the downloads repository, newest semantic version first, with assets.
async fn published(state: &AppState) -> Result<Vec<(Row, Vec<Asset>)>> {
    let key = &state.config.fullrepo.releases.downloads_repository;
    if key.is_empty() {
        return Err(ApiError::new(
            404,
            "downloads_disabled",
            "This server does not publish downloads",
        ));
    }
    let mut connection = state.pool.acquire().await?;
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT r.id,r.version,r.channel,r.message,r.snapshot_commit_id,r.source_commit,r.compatibility,r.published_at
        FROM fullrepo_releases r JOIN fullrepo_repositories p ON p.id=r.repository_id
        WHERE p.repo_key=$1 AND r.published_at IS NOT NULL",
    )
    .bind(key)
    .fetch_all(&mut *connection)
    .await?;
    let mut rows: Vec<(release::Version, Row)> = rows
        .into_iter()
        .filter_map(|row| Some((release::parse_version(&row.version).ok()?, row)))
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    let ids: Vec<i64> = rows.iter().map(|(_, row)| row.id).collect();
    let mut files = assets::of_releases(&mut connection, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|(_, row)| {
            let files = files.remove(&row.id).unwrap_or_default();
            (row, files)
        })
        .collect())
}

/// The external address of this server: the configured public URL, else the request's host.
fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    let configured = state.config.fullrepo.auth.public_base_url.trim_end_matches('/');
    if !configured.is_empty() {
        return configured.to_owned();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("localhost");
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .filter(|value| matches!(*value, "http" | "https"))
        .unwrap_or("http");
    format!("{scheme}://{host}")
}

fn to_manifest(row: &Row, files: &[Asset], base: &str) -> Manifest {
    Manifest {
        schema: MANIFEST_SCHEMA,
        product: PRODUCT.into(),
        version: row.version.clone(),
        channel: row.channel.clone(),
        commit: row.source_commit.clone().or_else(|| row.snapshot_commit_id.clone()),
        published_at: row.published_at.map(api_date::format),
        notes: row.message.clone(),
        compatibility: row
            .compatibility
            .clone()
            .and_then(|value| serde_json::from_value::<Compatibility>(value).ok())
            .unwrap_or_default(),
        artifacts: files
            .iter()
            .map(|asset| Artifact {
                name: asset.name.clone(),
                component: asset.component.clone(),
                os: asset.os.clone(),
                arch: asset.arch.clone(),
                target: asset.target.clone(),
                agent: asset.agent,
                size: asset.size as u64,
                sha256: asset.sha256.clone(),
                url: Some(format!(
                    "{base}/api/downloads/{}/{}",
                    row.version, asset.name
                )),
            })
            .collect(),
    }
}

#[derive(Deserialize)]
struct Pick {
    channel: Option<String>,
    version: Option<String>,
}

/// The release a request names: `version`, else the newest on `channel` (default stable).
fn pick<'a>(
    releases: &'a [(Row, Vec<Asset>)],
    query: &Pick,
) -> Result<&'a (Row, Vec<Asset>)> {
    if let Some(version) = query.version.as_deref().filter(|v| !v.is_empty()) {
        return releases
            .iter()
            .find(|(row, _)| row.version == version)
            .ok_or_else(|| {
                ApiError::new(404, "release_not_found", format!("Release not published: {version}"))
            });
    }
    let channel = query.channel.as_deref().unwrap_or(release::STABLE);
    release::newest(releases, channel, |(row, _)| (&row.version, &row.channel))
        .map_err(ApiError::bad)?
        .ok_or_else(|| {
            ApiError::new(
                404,
                "release_not_found",
                format!("No release published on the {channel} channel"),
            )
        })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Overview {
    product: &'static str,
    server: ServerVersion,
    latest: Value,
    releases: Vec<Manifest>,
}

/// `GET /api/downloads`: newest per channel and the published releases (at most 50).
async fn overview(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Overview>> {
    let releases = published(&state).await?;
    let base = base_url(&state, &headers);
    let newest = |channel| {
        release::newest(&releases, channel, |(row, _)| (&row.version, &row.channel))
            .ok()
            .flatten()
            .map(|(row, _)| row.version.clone())
    };
    let latest = json!({"stable": newest(release::STABLE), "beta": newest(release::BETA)});
    Ok(Json(Overview {
        product: PRODUCT,
        server: server_version(&state),
        latest,
        releases: releases
            .iter()
            .take(50)
            .map(|(row, files)| to_manifest(row, files, &base))
            .collect(),
    }))
}

/// `GET /api/downloads/manifest?channel=stable|beta` or `?version=`.
async fn manifest(
    State(state): State<AppState>,
    headers: HeaderMap,
    Params(query): Params<Pick>,
) -> Result<Json<Manifest>> {
    let releases = published(&state).await?;
    let (row, files) = pick(&releases, &query)?;
    Ok(Json(to_manifest(row, files, &base_url(&state, &headers))))
}

#[derive(Deserialize)]
struct Resolve {
    #[serde(flatten)]
    pick: Pick,
    component: Option<String>,
    os: String,
    arch: String,
}

/// `GET /api/downloads/resolve?os=&arch=[&component=cli][&channel=][&version=]`: one line,
/// `<version> <name> <size> <sha256> <url>`, for shell installers without a JSON parser.
async fn resolve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Params(query): Params<Resolve>,
) -> Result<Response> {
    let releases = published(&state).await?;
    let (row, files) = pick(&releases, &query.pick)?;
    let manifest = to_manifest(row, files, &base_url(&state, &headers));
    let component = query.component.as_deref().unwrap_or(release::COMPONENT_CLI);
    let artifact = manifest
        .select(component, &query.os, &query.arch)
        .ok_or_else(|| {
            ApiError::new(
                404,
                "artifact_not_found",
                format!(
                    "Release {} has no {component} build for {} {}",
                    manifest.version, query.os, query.arch
                ),
            )
        })?;
    let line = format!(
        "{} {} {} {} {}\n",
        manifest.version,
        artifact.name,
        artifact.size,
        artifact.sha256,
        artifact.url.as_deref().unwrap_or_default()
    );
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], line).into_response())
}

/// `GET /api/downloads/homebrew/fullrepo.rb[?channel=]`: a formula for a local tap.
async fn homebrew(
    State(state): State<AppState>,
    headers: HeaderMap,
    Params(query): Params<Pick>,
) -> Result<Response> {
    let releases = published(&state).await?;
    let (row, files) = pick(&releases, &query)?;
    let base = base_url(&state, &headers);
    let manifest = to_manifest(row, files, &base);
    let formula = release::homebrew_formula(&manifest, "Fullrepo", &base)
        .map_err(|error| ApiError::new(404, "artifact_not_found", error))?;
    Ok(([(header::CONTENT_TYPE, "text/x-ruby; charset=utf-8")], formula).into_response())
}

/// `GET /api/downloads/{version}/{name}`: an asset of a published release.
async fn download(
    State(state): State<AppState>,
    Path((version, name)): Path<(String, String)>,
) -> Result<Response> {
    let releases = published(&state).await?;
    let (_, files) = releases
        .iter()
        .find(|(row, _)| row.version == version)
        .ok_or_else(|| {
            ApiError::new(404, "release_not_found", format!("Release not published: {version}"))
        })?;
    let asset = files
        .iter()
        .find(|asset| asset.name == name)
        .ok_or_else(|| ApiError::new(404, "asset_not_found", format!("Asset not found: {name}")))?;
    let mut response = assets::serve(&state.config.fullrepo.storage.local.base_path, asset).await?;
    // Published assets never change under their name.
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400, immutable"),
    );
    Ok(response)
}

const INSTALL_SCRIPT: &str = include_str!("downloads/install.sh");

/// `GET /install.sh`: the installer with this server's address filled in.
async fn install_script(State(state): State<AppState>, headers: HeaderMap) -> Result<Response> {
    if state.config.fullrepo.releases.downloads_repository.is_empty() {
        return Err(ApiError::new(
            404,
            "downloads_disabled",
            "This server does not publish downloads",
        ));
    }
    let base = base_url(&state, &headers);
    // The address is pasted into a single-quoted shell string: plain URL characters only.
    if !base
        .bytes()
        .all(|ch| ch.is_ascii_alphanumeric() || b":/.-_[]".contains(&ch))
    {
        return Err(ApiError::bad("Invalid server address"));
    }
    let script = INSTALL_SCRIPT.replace("__FULLREPO_SERVER__", &base);
    Ok(([(header::CONTENT_TYPE, "text/x-shellscript; charset=utf-8")], script).into_response())
}

#[cfg(test)]
mod tests {
    #[test]
    fn release_manifests_name_the_runner_protocol_the_server_speaks() {
        // Manifests (fullrepo-release) write release::RUNNER_PROTOCOL; agents and the server use
        // fullrepo-runner's. They must not drift apart.
        assert_eq!(
            fullrepo_remote::release::RUNNER_PROTOCOL,
            fullrepo_runner::protocol::PROTOCOL
        );
        assert_eq!(fullrepo_remote::release::VERSION, fullrepo_runner::protocol::VERSION);
    }
}
