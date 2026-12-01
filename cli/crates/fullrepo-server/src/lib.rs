mod api_date;
mod auth;
mod authoring;
mod branches;
mod commits;
pub mod config;
mod diff;
mod error;
mod files;
pub mod gc;
mod integrations;
mod merge;
mod pulls;
mod releases;
mod repositories;
mod security;
mod storage;
mod tags;
mod v1;
mod v2;

use anyhow::{ensure, Result};
use axum::{extract::DefaultBodyLimit, middleware, Router};
use base64::{engine::general_purpose::STANDARD, Engine};
use config::Config;
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::sync::Arc;

pub const MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<Config>,
    jwt_key: Arc<[u8]>,
    master_key: Arc<integrations::MasterKey>,
    security: Arc<security::Security>,
    uploads: Arc<storage::Uploads>,
}

impl AppState {
    pub async fn connect(config: Config) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(24)
            .connect_with(config.postgres()?)
            .await?;
        MIGRATOR.run(&pool).await?;
        Self::new(pool, config)
    }

    pub fn new(pool: PgPool, config: Config) -> Result<Self> {
        let jwt_key = STANDARD.decode(&config.fullrepo.security.jwt.secret)?;
        ensure!(
            jwt_key.len() >= 32,
            "JWT secret must decode to at least 32 bytes"
        );
        let gc = &config.fullrepo.gc;
        config::duration(&gc.grace_period)?;
        ensure!(
            !config::duration(&gc.interval)?.is_zero(),
            "GC interval must be positive"
        );
        let master_key = Arc::new(integrations::MasterKey::new(
            &config.fullrepo.security.master_key,
        )?);
        Ok(Self {
            pool,
            config: Arc::new(config),
            jwt_key: jwt_key.into(),
            master_key,
            security: Arc::new(security::Security::new()?),
            uploads: Arc::default(),
        })
    }

    pub fn router(&self) -> Result<Router> {
        let cors = security::cors(&self.config.fullrepo.cors)?;
        Ok(Router::new()
            .merge(auth::routes())
            .merge(authoring::routes())
            .merge(branches::routes())
            .merge(files::routes())
            .merge(diff::routes())
            .merge(integrations::routes())
            .merge(pulls::routes())
            .merge(v2::routes())
            .merge(v1::routes())
            .merge(tags::routes())
            .merge(releases::routes())
            .merge(repositories::routes())
            .layer(DefaultBodyLimit::max(128 * 1024 * 1024))
            .route_layer(middleware::from_fn_with_state(
                self.clone(),
                security::authenticate,
            ))
            .route("/healthz", axum::routing::get(|| async { "ok" }))
            .fallback(|| async { error::ApiError::new(404, "NOT_FOUND", "Route not found") })
            .method_not_allowed_fallback(|| async {
                error::ApiError::new(405, "METHOD_NOT_ALLOWED", "Method not allowed")
            })
            .layer(cors)
            .layer(middleware::from_fn_with_state(
                self.clone(),
                security::request,
            ))
            .with_state(self.clone()))
    }
}
