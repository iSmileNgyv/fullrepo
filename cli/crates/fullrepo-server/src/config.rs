use anyhow::{bail, Context, Result};
use serde::Deserialize;
use sqlx::postgres::PgConnectOptions;
use std::{env, path::PathBuf, str::FromStr, time::Duration};

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: Server,
    pub fullrepo: Fullrepo,
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct Server {
    pub port: u16,
}

impl Default for Server {
    fn default() -> Self {
        Self { port: 8081 }
    }
}

/// PostgreSQL connection. `username`/`password` override the ones in `url`.
#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct Database {
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl Default for Database {
    fn default() -> Self {
        Self {
            url: "postgres://fullrepo_user:fullrepo_password@localhost:5436/fullrepo_db".into(),
            username: None,
            password: None,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Fullrepo {
    pub database: Database,
    pub storage: Storage,
    pub security: Security,
    pub auth: Auth,
    pub mcp: Mcp,
    pub cors: Cors,
    pub rate_limits: RateLimits,
    pub gc: Gc,
    pub automations: Automations,
    pub search: Search,
    pub graph: Graph,
    pub web: Web,
    pub webhooks: Webhooks,
    pub runners: Runners,
    pub releases: Releases,
    /// Grace period after SIGTERM/SIGINT before the process exits even if a task does not stop.
    pub shutdown_timeout_ms: u64,
}

impl Default for Fullrepo {
    fn default() -> Self {
        Self {
            database: Database::default(),
            storage: Storage::default(),
            security: Security::default(),
            auth: Auth::default(),
            mcp: Mcp::default(),
            cors: Cors::default(),
            rate_limits: RateLimits::default(),
            gc: Gc::default(),
            automations: Automations::default(),
            search: Search::default(),
            graph: Graph::default(),
            web: Web::default(),
            webhooks: Webhooks::default(),
            runners: Runners::default(),
            releases: Releases::default(),
            shutdown_timeout_ms: 10_000,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Mcp {
    pub audience: String,
    pub required_scope: String,
    pub scopes_supported: Vec<String>,
    pub calls_per_minute: u32,
    pub call_timeout: String,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
}

impl Default for Mcp {
    fn default() -> Self {
        Self {
            audience: String::new(),
            required_scope: "mcp:tools".into(),
            scopes_supported: vec!["mcp:tools".into()],
            calls_per_minute: 120,
            call_timeout: "30s".into(),
            max_request_bytes: 1024 * 1024,
            max_response_bytes: 256 * 1024,
        }
    }
}

/// Optional directory with the built web UI (`web/dist`), served at `/`.
#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Web {
    pub dir: Option<PathBuf>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Storage {
    pub local: LocalStorage,
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct LocalStorage {
    pub base_path: PathBuf,
}

impl Default for LocalStorage {
    fn default() -> Self {
        Self {
            base_path: "/app/data/blobs".into(),
        }
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Security {
    pub master_key: String,
}

/// Identity provider (Keycloak, realm `iso`) and web-login settings. Keycloak only says who the
/// caller is; every permission lives in FullRepo's database. Keys may be written in kebab-case
/// (`web-client-id`) or snake_case (`web_client_id`).
#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Auth {
    /// Issuer URL (`iss`); endpoints are derived as `<issuer>/protocol/openid-connect/...`.
    pub issuer: String,
    /// Server-side base for calls to the IdP (JWKS, token endpoint) when it differs from the
    /// public issuer, e.g. a container-network address. Empty = use `issuer`.
    #[serde(alias = "internal_issuer")]
    pub internal_issuer: String,
    /// Required `aud` of bearer tokens.
    pub audience: String,
    /// Confidential client used by the web login (BFF).
    #[serde(alias = "web_client_id")]
    pub web_client_id: String,
    #[serde(alias = "web_client_secret")]
    pub web_client_secret: String,
    /// Public client used by `fr login` (Device Authorization Grant).
    #[serde(alias = "cli_client_id")]
    pub cli_client_id: String,
    /// Emails (verified at the IdP) that become platform admins on first login.
    #[serde(alias = "bootstrap_admins")]
    pub bootstrap_admins: Vec<String>,
    /// Externally visible base URL of this server (redirect, post-logout and cookie origin).
    #[serde(alias = "public_base_url")]
    pub public_base_url: String,
    /// `Secure` attribute of the session cookie. Turn off only for plain-http local development.
    #[serde(alias = "cookie_secure")]
    pub cookie_secure: bool,
    /// Allowed clock skew for `exp`/`nbf`.
    #[serde(alias = "leeway_seconds")]
    pub leeway_seconds: u64,
    /// Minimum time between JWKS refetches triggered by unknown key ids.
    #[serde(alias = "jwks_refetch_cooldown_seconds")]
    pub jwks_refetch_cooldown_seconds: u64,
}

impl Default for Auth {
    fn default() -> Self {
        Self {
            issuer: "https://auth.iso.com.az/realms/iso".into(),
            internal_issuer: String::new(),
            audience: "fullrepo-api".into(),
            web_client_id: "fullrepo-web".into(),
            web_client_secret: String::new(),
            cli_client_id: "fullrepo-cli".into(),
            bootstrap_admins: Vec::new(),
            public_base_url: "http://localhost:8081".into(),
            cookie_secure: true,
            leeway_seconds: 30,
            jwks_refetch_cooldown_seconds: 10,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Cors {
    pub allowed_origins: String,
    pub allowed_methods: String,
    pub allowed_headers: String,
    pub exposed_headers: String,
    pub allow_credentials: bool,
    pub max_age: u64,
}

impl Default for Cors {
    fn default() -> Self {
        Self {
            allowed_origins: "http://localhost:3000,http://localhost:8080".into(),
            allowed_methods: "GET,POST,PUT,DELETE,PATCH,OPTIONS".into(),
            allowed_headers: "*".into(),
            exposed_headers: "Authorization,Content-Type,X-Total-Count".into(),
            allow_credentials: true,
            max_age: 3600,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct RateLimits {
    /// `/auth/login` and `/auth/callback` attempts per IP per minute.
    pub login: u32,
    pub concurrent_uploads: u32,
}

impl Default for RateLimits {
    fn default() -> Self {
        Self {
            login: 30,
            concurrent_uploads: 8,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Gc {
    pub enabled: bool,
    pub grace_period: String,
    pub interval: String,
}

impl Default for Gc {
    fn default() -> Self {
        Self {
            enabled: false,
            grace_period: "24h".into(),
            interval: "1h".into(),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Search {
    pub enabled: bool,
    pub max_file_bytes: usize,
    pub interval_ms: u64,
    pub timeout_ms: i32,
    pub snapshot_cache: SnapshotCache,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            enabled: true,
            max_file_bytes: 1024 * 1024,
            interval_ms: 2000,
            timeout_ms: 3000,
            snapshot_cache: SnapshotCache::default(),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SnapshotCache {
    pub max_entries: usize,
    pub max_bytes: usize,
    pub max_concurrent_builds: usize,
}

impl Default for SnapshotCache {
    fn default() -> Self {
        Self {
            max_entries: 16,
            max_bytes: 128 * 1024 * 1024,
            max_concurrent_builds: 4,
        }
    }
}

/// Repository map and code dependency graph.
#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Graph {
    pub enabled: bool,
    pub interval_ms: u64,
    pub max_stored_per_repo: usize,
    pub request_build_timeout_ms: u64,
    pub max_impact_depth: i64,
    /// A graph build running longer than this is aborted and not retried before a backoff.
    pub max_build_ms: u64,
    /// Test hook: blocking pause per linked file, to simulate a CPU-bound build.
    #[doc(hidden)]
    pub debug_link_delay_ms: u64,
    pub cache: GraphCache,
}

impl Default for Graph {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_ms: 2000,
            max_stored_per_repo: 8,
            request_build_timeout_ms: 3000,
            max_impact_depth: 5,
            max_build_ms: 120_000,
            debug_link_delay_ms: 0,
            cache: GraphCache::default(),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct GraphCache {
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl Default for GraphCache {
    fn default() -> Self {
        Self {
            max_entries: 8,
            max_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Outgoing webhooks. Private, loopback and link-local targets are refused (SSRF) unless
/// `allow-private` is set, e.g. for services inside your own network.
#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Webhooks {
    pub enabled: bool,
    pub allow_private: bool,
    pub poll_interval: String,
}

impl Default for Webhooks {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_private: false,
            poll_interval: "5s".into(),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Automations {
    pub enabled: bool,
    pub tick_seconds: u64,
    pub lease_minutes: u32,
    pub max_attempts: i32,
    pub queue_ttl_hours: u32,
}

impl Default for Automations {
    fn default() -> Self {
        Self {
            enabled: true,
            tick_seconds: 30,
            lease_minutes: 30,
            max_attempts: 3,
            queue_ttl_hours: 24,
        }
    }
}

/// Execution runners and workspaces: experimental, so off unless turned on explicitly.
#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Runners {
    pub enabled: bool,
    /// Base64 of 32 random bytes; signs the assignments sent to runners.
    pub signing_key: String,
    /// The key `signing-key` replaces. While set, it endorses the new key to every runner that
    /// connects, so runners switch without enrolling again (docs/RUNNERS.md).
    pub previous_signing_key: String,
    pub max_workspaces_per_user: i64,
    /// Executions a user may start per minute, over all workspaces.
    pub max_executions_per_minute: i64,
    /// Finished executions, their logs and ended workspaces are deleted after this many days.
    pub retention_days: i64,
    /// Native runners (S3.1, `fr agent`): sessions on devices' own directories, commands with the
    /// device account's permissions. Off: such sessions are refused.
    pub native_enabled: bool,
    /// Absolute lifetime of a command batch in seconds (default 24 h); it never runs a step after it.
    pub batch_max_lifetime_seconds: i64,
}

impl Default for Runners {
    fn default() -> Self {
        Self {
            enabled: false,
            signing_key: String::new(),
            previous_signing_key: String::new(),
            max_workspaces_per_user: 3,
            max_executions_per_minute: 30,
            retention_days: 30,
            native_enabled: false,
            batch_max_lifetime_seconds: 86_400,
        }
    }
}

/// Release assets and public downloads (S3.2).
#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Releases {
    /// The repository whose releases are published without sign-in at `/api/downloads` and
    /// `/install.sh`. Empty: no public downloads.
    pub downloads_repository: String,
    /// Largest release asset accepted.
    pub max_asset_bytes: u64,
    /// The oldest CLI and agent version this server works with, advertised at `/api/version`.
    pub minimum_client: String,
}

impl Default for Releases {
    fn default() -> Self {
        Self {
            downloads_repository: String::new(),
            max_asset_bytes: 512 * 1024 * 1024,
            minimum_client: "0.1.0".into(),
        }
    }
}

pub fn duration(raw: &str) -> Result<Duration> {
    let unit_at = raw
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(raw.len());
    let (value, unit) = raw.split_at(unit_at);
    let value: u64 = value.parse()?;
    let factor = match unit {
        "" | "ms" => return Ok(Duration::from_millis(value)),
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => bail!("invalid duration unit {unit}"),
    };
    Ok(Duration::from_secs(
        value.checked_mul(factor).context("duration overflow")?,
    ))
}

impl Config {
    pub fn load() -> Result<Self> {
        let mut args = env::args_os().skip(1);
        let filename = match args.next() {
            Some(flag) if flag == "--config" => {
                Some(args.next().context("--config requires a path")?)
            }
            Some(_) => bail!("usage: fullrepo-server [--config PATH]"),
            None => env::var_os("FULLREPO_CONFIG"),
        };
        if args.next().is_some() {
            bail!("usage: fullrepo-server [--config PATH]");
        }
        let mut config: Config = if let Some(filename) = filename {
            let filename = PathBuf::from(filename);
            let input = std::fs::read_to_string(&filename)?;
            let substitution = regex::Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*):([^}]*)\}")?;
            let input = substitution.replace_all(&input, |caps: &regex::Captures<'_>| {
                env::var(&caps[1]).unwrap_or_else(|_| caps[2].to_owned())
            });
            match filename.extension().and_then(|ext| ext.to_str()) {
                Some("toml") => toml::from_str(&input)?,
                Some("yaml" | "yml") => serde_yaml::from_str(&input)?,
                _ => bail!("config file must end in .toml, .yaml or .yml"),
            }
        } else {
            Self::default()
        };
        macro_rules! override_from_env {
            ($($name:literal => $field:expr),* $(,)?) => {
                $(if let Ok(value) = env::var($name) {
                    $field = value.parse().with_context(|| format!("invalid {}", $name))?;
                })*
            };
        }
        override_from_env!(
            "FULLREPO_PORT" => config.server.port,
            "FULLREPO_DATABASE_URL" => config.fullrepo.database.url,
            "FULLREPO_BLOB_PATH" => config.fullrepo.storage.local.base_path,
            "FULLREPO_SECURITY_MASTER_KEY" => config.fullrepo.security.master_key,
            "FULLREPO_AUTH_ISSUER" => config.fullrepo.auth.issuer,
            "FULLREPO_AUTH_INTERNAL_ISSUER" => config.fullrepo.auth.internal_issuer,
            "FULLREPO_AUTH_AUDIENCE" => config.fullrepo.auth.audience,
            "FULLREPO_AUTH_WEB_CLIENT_ID" => config.fullrepo.auth.web_client_id,
            "FULLREPO_AUTH_WEB_CLIENT_SECRET" => config.fullrepo.auth.web_client_secret,
            "FULLREPO_AUTH_CLI_CLIENT_ID" => config.fullrepo.auth.cli_client_id,
            "FULLREPO_PUBLIC_BASE_URL" => config.fullrepo.auth.public_base_url,
            "FULLREPO_AUTH_COOKIE_SECURE" => config.fullrepo.auth.cookie_secure,
            "FULLREPO_CORS_ALLOWED_ORIGINS" => config.fullrepo.cors.allowed_origins,
            "FULLREPO_CORS_ALLOWED_METHODS" => config.fullrepo.cors.allowed_methods,
            "FULLREPO_CORS_ALLOWED_HEADERS" => config.fullrepo.cors.allowed_headers,
            "FULLREPO_CORS_EXPOSED_HEADERS" => config.fullrepo.cors.exposed_headers,
            "FULLREPO_CORS_ALLOW_CREDENTIALS" => config.fullrepo.cors.allow_credentials,
            "FULLREPO_CORS_MAX_AGE" => config.fullrepo.cors.max_age,
            "FULLREPO_GC_ENABLED" => config.fullrepo.gc.enabled,
            "FULLREPO_GC_GRACE_PERIOD" => config.fullrepo.gc.grace_period,
            "FULLREPO_GC_INTERVAL" => config.fullrepo.gc.interval,
            "FULLREPO_AUTOMATIONS_ENABLED" => config.fullrepo.automations.enabled,
            "FULLREPO_AUTOMATIONS_TICK_SECONDS" => config.fullrepo.automations.tick_seconds,
            "FULLREPO_AUTOMATIONS_LEASE_MINUTES" => config.fullrepo.automations.lease_minutes,
            "FULLREPO_AUTOMATIONS_MAX_ATTEMPTS" => config.fullrepo.automations.max_attempts,
            "FULLREPO_AUTOMATIONS_QUEUE_TTL_HOURS" => config.fullrepo.automations.queue_ttl_hours,
            "FULLREPO_SEARCH_ENABLED" => config.fullrepo.search.enabled,
            "FULLREPO_SEARCH_MAX_FILE_BYTES" => config.fullrepo.search.max_file_bytes,
            "FULLREPO_SEARCH_INTERVAL_MS" => config.fullrepo.search.interval_ms,
            "FULLREPO_SEARCH_TIMEOUT_MS" => config.fullrepo.search.timeout_ms,
            "FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_ENTRIES" => config.fullrepo.search.snapshot_cache.max_entries,
            "FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_BYTES" => config.fullrepo.search.snapshot_cache.max_bytes,
            "FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_CONCURRENT_BUILDS" => config.fullrepo.search.snapshot_cache.max_concurrent_builds,
            "FULLREPO_GRAPH_ENABLED" => config.fullrepo.graph.enabled,
            "FULLREPO_GRAPH_INTERVAL_MS" => config.fullrepo.graph.interval_ms,
            "FULLREPO_GRAPH_MAX_STORED_PER_REPO" => config.fullrepo.graph.max_stored_per_repo,
            "FULLREPO_GRAPH_REQUEST_BUILD_TIMEOUT_MS" => config.fullrepo.graph.request_build_timeout_ms,
            "FULLREPO_GRAPH_MAX_IMPACT_DEPTH" => config.fullrepo.graph.max_impact_depth,
            "FULLREPO_GRAPH_MAX_BUILD_MS" => config.fullrepo.graph.max_build_ms,
            "FULLREPO_GRAPH_DEBUG_LINK_DELAY_MS" => config.fullrepo.graph.debug_link_delay_ms,
            "FULLREPO_SHUTDOWN_TIMEOUT_MS" => config.fullrepo.shutdown_timeout_ms,
            "FULLREPO_GRAPH_CACHE_MAX_ENTRIES" => config.fullrepo.graph.cache.max_entries,
            "FULLREPO_GRAPH_CACHE_MAX_BYTES" => config.fullrepo.graph.cache.max_bytes,
            "FULLREPO_WEBHOOKS_ENABLED" => config.fullrepo.webhooks.enabled,
            "FULLREPO_WEBHOOKS_ALLOW_PRIVATE" => config.fullrepo.webhooks.allow_private,
            "FULLREPO_WEBHOOKS_POLL_INTERVAL" => config.fullrepo.webhooks.poll_interval,
            "FULLREPO_RUNNERS_ENABLED" => config.fullrepo.runners.enabled,
            "FULLREPO_RUNNERS_SIGNING_KEY" => config.fullrepo.runners.signing_key,
            "FULLREPO_RUNNERS_MAX_WORKSPACES_PER_USER" => config.fullrepo.runners.max_workspaces_per_user,
            "FULLREPO_RUNNERS_PREVIOUS_SIGNING_KEY" => config.fullrepo.runners.previous_signing_key,
            "FULLREPO_RUNNERS_MAX_EXECUTIONS_PER_MINUTE" => config.fullrepo.runners.max_executions_per_minute,
            "FULLREPO_RUNNERS_RETENTION_DAYS" => config.fullrepo.runners.retention_days,
            "FULLREPO_RUNNERS_NATIVE_ENABLED" => config.fullrepo.runners.native_enabled,
            "FULLREPO_RUNNERS_BATCH_MAX_LIFETIME_SECONDS" => config.fullrepo.runners.batch_max_lifetime_seconds,
            "FULLREPO_RELEASES_DOWNLOADS_REPOSITORY" => config.fullrepo.releases.downloads_repository,
            "FULLREPO_RELEASES_MAX_ASSET_BYTES" => config.fullrepo.releases.max_asset_bytes,
            "FULLREPO_RELEASES_MINIMUM_CLIENT" => config.fullrepo.releases.minimum_client,
            "FULLREPO_RATE_LIMITS_LOGIN" => config.fullrepo.rate_limits.login,
            "FULLREPO_RATE_LIMITS_CONCURRENT_UPLOADS" => config.fullrepo.rate_limits.concurrent_uploads,
            "FULLREPO_MCP_AUDIENCE" => config.fullrepo.mcp.audience,
            "FULLREPO_MCP_REQUIRED_SCOPE" => config.fullrepo.mcp.required_scope,
            "FULLREPO_MCP_CALLS_PER_MINUTE" => config.fullrepo.mcp.calls_per_minute,
            "FULLREPO_MCP_CALL_TIMEOUT" => config.fullrepo.mcp.call_timeout,
            "FULLREPO_MCP_MAX_REQUEST_BYTES" => config.fullrepo.mcp.max_request_bytes,
            "FULLREPO_MCP_MAX_RESPONSE_BYTES" => config.fullrepo.mcp.max_response_bytes,
        );
        if let Ok(value) = env::var("FULLREPO_AUTH_BOOTSTRAP_ADMINS") {
            config.fullrepo.auth.bootstrap_admins = value
                .split(',')
                .map(|email| email.trim().to_owned())
                .filter(|email| !email.is_empty())
                .collect();
        }
        if let Ok(value) = env::var("FULLREPO_MCP_SCOPES_SUPPORTED") {
            config.fullrepo.mcp.scopes_supported = value
                .split(',')
                .map(str::trim)
                .filter(|scope| !scope.is_empty())
                .map(str::to_owned)
                .collect();
        }
        if let Ok(value) = env::var("FULLREPO_DB_USERNAME") {
            config.fullrepo.database.username = Some(value);
        }
        if let Ok(value) = env::var("FULLREPO_DB_PASSWORD") {
            config.fullrepo.database.password = Some(value);
        }
        if let Some(dir) = env::var_os("FULLREPO_WEB_DIR").filter(|dir| !dir.is_empty()) {
            config.fullrepo.web.dir = Some(dir.into());
        }
        Ok(config)
    }

    pub fn postgres(&self) -> Result<PgConnectOptions> {
        let database = &self.fullrepo.database;
        let mut options =
            PgConnectOptions::from_str(&database.url).context("invalid database URL")?;
        if let Some(username) = &database.username {
            options = options.username(username);
        }
        if let Some(password) = &database.password {
            options = options.password(password);
        }
        Ok(options)
    }
}
