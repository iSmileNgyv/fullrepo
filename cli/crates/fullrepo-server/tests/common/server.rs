use fullrepo_server::{config::Config, AppState, MIGRATOR};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    ConnectOptions,
};
use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tracing::{instrument::WithSubscriber, Dispatch, Event};
use tracing_subscriber::{
    layer::{Context, SubscriberExt},
    Layer, Registry,
};

#[derive(Clone, Default)]
pub struct Queries(Arc<AtomicUsize>);

impl Queries {
    pub fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

impl Layer<Registry> for Queries {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, Registry>) {
        if event.metadata().target() == "sqlx::query" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

const DATABASE: &str = "postgres://fullrepo_user@localhost:55432/fullrepo_rs_test";

pub struct Server {
    pub address: SocketAddr,
    pub idp: super::idp::Idp,
    pub state: AppState,
    schema: String,
    admin: sqlx::PgPool,
    _directory: tempfile::TempDir,
    worker: tokio::task::JoinHandle<()>,
}

impl Server {
    pub async fn start() -> Self {
        Self::start_with(None, None, None, |_| {}).await
    }

    /// Server whose configuration is adjusted by `tweak` before it starts.
    pub async fn start_config(tweak: impl FnOnce(&mut Config)) -> Self {
        Self::start_with(None, None, None, tweak).await
    }

    /// Server that also serves the web UI from `dir`.
    pub async fn start_web(dir: std::path::PathBuf) -> Self {
        Self::start_with(None, Some(dir), None, |_| {}).await
    }

    pub async fn start_measured() -> (Self, Queries) {
        let queries = Queries::default();
        let subscriber = Dispatch::new(Registry::default().with(queries.clone()));
        // Register a global dispatcher so SQLx's callsites can enable scoped query events.
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| tracing::subscriber::set_global_default(Registry::default()).unwrap());
        (
            Self::start_with(Some(subscriber), None, None, |_| {}).await,
            queries,
        )
    }

    /// Server on a schema and blob directory that already exist, e.g. restored from a backup.
    #[allow(dead_code)]
    pub async fn start_restored(schema: String, blobs: tempfile::TempDir) -> Self {
        Self::start_with(None, None, Some((schema, blobs)), |_| {}).await
    }

    /// The schema name, which a `pg_dump -n` of this server's data selects.
    #[allow(dead_code)]
    pub fn schema(&self) -> &str {
        &self.schema
    }

    async fn start_with(
        subscriber: Option<Dispatch>,
        web_dir: Option<std::path::PathBuf>,
        existing: Option<(String, tempfile::TempDir)>,
        tweak: impl FnOnce(&mut Config),
    ) -> Self {
        let admin = PgPoolOptions::new().connect(DATABASE).await.unwrap();
        // Keep extension objects shared across isolated test schemas and test binaries.
        let mut extensions = admin.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(12100312)")
            .execute(&mut *extensions)
            .await
            .unwrap();
        sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA public")
            .execute(&mut *extensions)
            .await
            .unwrap();
        extensions.commit().await.unwrap();
        let (schema, directory) = match existing {
            Some(existing) => existing,
            None => {
                let schema = format!("fullrepo_tests_{}", uuid::Uuid::new_v4().simple());
                sqlx::query(&format!("CREATE SCHEMA {schema}"))
                    .execute(&admin)
                    .await
                    .unwrap();
                (schema, tempfile::tempdir().unwrap())
            }
        };
        let mut options = DATABASE
            .parse::<PgConnectOptions>()
            .unwrap()
            .options([("search_path", format!("{schema},public"))]);
        if subscriber.is_some() {
            options = options
                .log_statements("info".parse().unwrap())
                .log_slow_statements("info".parse().unwrap(), std::time::Duration::from_secs(1));
        }
        let pool = PgPoolOptions::new()
            .min_connections(2)
            .max_connections(8)
            .connect_with(options)
            .await
            .unwrap();
        MIGRATOR.run(&pool).await.unwrap();
        fullrepo_server::releases::prepare(&pool).await.unwrap();
        fullrepo_server::checkpoints::prepare(&pool).await.unwrap();
        let idp = super::idp::Idp::start().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = Config::default();
        config.fullrepo.storage.local.base_path = directory.path().to_owned();
        config.fullrepo.web.dir = web_dir;
        let auth = &mut config.fullrepo.auth;
        auth.issuer = idp.issuer.clone();
        auth.web_client_secret = "test-secret".into();
        auth.public_base_url = format!("http://{address}");
        auth.cookie_secure = false;
        auth.jwks_refetch_cooldown_seconds = 0;
        auth.bootstrap_admins = vec!["root@contract.test".into()];
        tweak(&mut config);
        let state = AppState::new(pool, config).unwrap();
        let mut router = state.router().unwrap();
        if let Some(subscriber) = subscriber {
            router = router.layer(axum::middleware::from_fn(
                move |request: axum::extract::Request, next: axum::middleware::Next| {
                    next.run(request).with_subscriber(subscriber.clone())
                },
            ));
        }
        let worker = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self {
            address,
            idp,
            state,
            schema,
            admin,
            _directory: directory,
            worker,
        }
    }

    /// Connection URL of this server's isolated schema, for a separately started process.
    #[allow(dead_code)]
    pub fn database_url(&self) -> String {
        format!(
            "{DATABASE}?options=-c%20search_path%3D{},public",
            self.schema
        )
    }

    #[allow(dead_code)]
    pub fn blob_path(&self) -> &std::path::Path {
        self._directory.path()
    }

    pub fn base(&self) -> String {
        format!("http://{}", self.address)
    }

    pub async fn close(self) {
        self.worker.abort();
        self.idp.stop();
        self.state.pool.close().await;
        sqlx::query(&format!("DROP SCHEMA {} CASCADE", self.schema))
            .execute(&self.admin)
            .await
            .unwrap();
    }
}
