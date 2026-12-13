mod access;
mod api_date;
mod audit;
mod auth;
mod authoring;
mod authors;
pub mod automations;
pub mod backoff;
mod branches;
mod browse;
pub mod checkpoints;
mod commits;
pub mod config;
mod context;
mod diff;
mod docs;
mod downloads;
mod error;
mod files;
mod findings;
pub mod gc;
pub mod generated;
pub mod graph;
mod image_probe;
mod integrations;
mod mcp;
mod merge;
mod oidc;
mod path_rules;
mod pulls;
pub mod releases;
mod repositories;
mod rules;
pub mod runners;
pub mod search;
mod security;
mod stats;
mod storage;
mod sync;
mod tags;
mod task_tokens;
mod tasks;
mod web;
mod web_auth;
pub mod webhooks;

use anyhow::{ensure, Result};
use axum::{extract::DefaultBodyLimit, middleware, Extension, Router};
use config::Config;
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::{sync::Arc, time::Duration};

pub const MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<Config>,
    master_key: Arc<integrations::MasterKey>,
    oidc: Arc<oidc::Oidc>,
    security: Arc<security::Security>,
    uploads: Arc<storage::Uploads>,
    search_cache: Arc<search::SnapshotCache>,
    graph: Arc<graph::Runtime>,
    mcp_timeout: Duration,
    runners: Arc<runners::Hub>,
    automation_event_slots: Arc<tokio::sync::Semaphore>,
}

impl AppState {
    pub async fn connect(config: Config) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(24)
            .connect_with(config.postgres()?)
            .await?;
        MIGRATOR.run(&pool).await?;
        releases::prepare(&pool).await?;
        checkpoints::prepare(&pool).await?;
        if config.fullrepo.runners.enabled {
            runners::prepare(&pool).await?;
        }
        Self::new(pool, config)
    }

    pub fn new(pool: PgPool, mut config: Config) -> Result<Self> {
        let auth = &config.fullrepo.auth;
        ensure!(
            auth.issuer.starts_with("http://") || auth.issuer.starts_with("https://"),
            "fullrepo.auth.issuer must be an http(s) URL"
        );
        ensure!(
            !auth.audience.is_empty(),
            "fullrepo.auth.audience is required"
        );
        url::Url::parse(&auth.public_base_url)
            .map_err(|error| anyhow::anyhow!("invalid fullrepo.auth.public-base-url: {error}"))?;
        let releases = &config.fullrepo.releases;
        fullrepo_remote::release::parse_version(&releases.minimum_client).map_err(|error| {
            anyhow::anyhow!("invalid fullrepo.releases.minimum-client: {error}")
        })?;
        ensure!(
            releases.downloads_repository.is_empty()
                || repositories::check_key(&releases.downloads_repository).is_ok(),
            "fullrepo.releases.downloads-repository is not a repository key"
        );
        let mcp = &mut config.fullrepo.mcp;
        if mcp.audience.is_empty() {
            mcp.audience = format!("{}/mcp", auth.public_base_url.trim_end_matches('/'));
        }
        ensure!(
            !mcp.required_scope.is_empty()
                && mcp
                    .required_scope
                    .bytes()
                    .all(|byte| matches!(byte, b'!' | b'#'..=b'[' | b']'..=b'~')),
            "fullrepo.mcp.required-scope must be a single OAuth scope token"
        );
        let mcp_timeout = config::duration(&mcp.call_timeout)?;
        ensure!(
            !mcp_timeout.is_zero()
                && mcp.calls_per_minute > 0
                && mcp.max_request_bytes > 0
                && mcp.max_response_bytes > 0,
            "MCP limits must be positive"
        );
        let gc = &config.fullrepo.gc;
        config::duration(&gc.grace_period)?;
        ensure!(
            !config::duration(&gc.interval)?.is_zero(),
            "GC interval must be positive"
        );
        let automations = &config.fullrepo.automations;
        ensure!(
            automations.tick_seconds > 0
                && automations.lease_minutes > 0
                && automations.max_attempts > 0
                && automations.queue_ttl_hours > 0,
            "Automation limits must be positive"
        );
        let search = &config.fullrepo.search;
        ensure!(
            search.max_file_bytes > 0
                && search.max_file_bytes <= i32::MAX as usize
                && search.interval_ms > 0
                && search.timeout_ms > 0,
            "Search limits must be positive and max-file-bytes must fit in an integer"
        );
        ensure!(
            (1..=tokio::sync::Semaphore::MAX_PERMITS)
                .contains(&search.snapshot_cache.max_concurrent_builds),
            "fullrepo.search.snapshot-cache.max-concurrent-builds is outside the supported range"
        );
        let search_cache = Arc::new(search::SnapshotCache::new(search));
        let graph_config = &config.fullrepo.graph;
        ensure!(
            graph_config.interval_ms > 0
                && graph_config.request_build_timeout_ms > 0
                && graph_config.max_build_ms > 0
                && graph_config.max_stored_per_repo > 0
                && graph_config.max_impact_depth > 0,
            "Graph limits must be positive"
        );
        let graph = Arc::new(graph::Runtime::new(graph_config));
        let master_key = Arc::new(integrations::MasterKey::new(
            &config.fullrepo.security.master_key,
        )?);
        let oidc = Arc::new(oidc::Oidc::new(config.fullrepo.auth.clone()));
        ensure!(
            !config::duration(&config.fullrepo.webhooks.poll_interval)?.is_zero(),
            "webhooks poll interval must be positive"
        );
        let runners = Arc::new(runners::Hub::new(&config.fullrepo.runners)?);
        Ok(Self {
            pool,
            config: Arc::new(config),
            oidc,
            master_key,
            security: Arc::default(),
            uploads: Arc::default(),
            search_cache,
            graph,
            mcp_timeout,
            runners,
            automation_event_slots: Arc::new(tokio::sync::Semaphore::new(2)),
        })
    }

    pub fn router(&self) -> Result<Router> {
        let cors = security::cors(&self.config.fullrepo.cors)?;
        let method_not_allowed =
            || async { error::ApiError::new(405, "method_not_allowed", "Method not allowed") };
        let public = auth::public_routes()
            .merge(mcp::public_routes())
            .merge(runners::public_routes(&self.config.fullrepo.runners))
            .merge(
                web_auth::routes().route_layer(middleware::from_fn_with_state(
                    self.clone(),
                    security::throttle,
                )),
            )
            .merge(downloads::routes())
            .route("/healthz", axum::routing::get(|| async { "ok" }))
            .method_not_allowed_fallback(method_not_allowed);
        let router = Router::new()
            .merge(auth::routes())
            .merge(audit::routes())
            .merge(automations::routes())
            .merge(tasks::routes())
            .merge(access::routes())
            .merge(authoring::routes())
            .merge(branches::routes())
            .merge(checkpoints::routes())
            .merge(files::routes())
            .merge(findings::routes())
            .merge(docs::routes())
            .merge(stats::routes())
            .merge(search::routes())
            .merge(graph::routes())
            .merge(context::routes())
            .merge(diff::routes())
            .merge(integrations::routes())
            .merge(mcp::routes(&self.config.fullrepo.mcp))
            .merge(pulls::routes())
            .merge(rules::routes())
            .merge(runners::routes(&self.config.fullrepo.runners))
            .merge(path_rules::routes())
            .merge(sync::routes())
            .merge(browse::routes())
            .merge(tags::routes())
            .merge(task_tokens::routes())
            .merge(releases::routes())
            .merge(webhooks::routes())
            .merge(repositories::routes())
            .method_not_allowed_fallback(method_not_allowed)
            .route_layer(middleware::from_fn(security::task_scope))
            .route_layer(middleware::from_fn_with_state(self.clone(), audit::observe))
            .layer(DefaultBodyLimit::max(128 * 1024 * 1024))
            .route_layer(middleware::from_fn_with_state(
                self.clone(),
                security::authenticate,
            ))
            .merge(public)
            .fallback(web::fallback)
            .layer(cors)
            .layer(middleware::from_fn_with_state(
                self.clone(),
                security::request,
            ))
            .with_state(self.clone());
        // Cache the app routes for MCP dispatch before adding the extension that holds them.
        Ok(router.clone().layer(Extension(router)))
    }
}
