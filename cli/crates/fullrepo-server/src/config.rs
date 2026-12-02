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

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Fullrepo {
    pub database: Database,
    pub storage: Storage,
    pub security: Security,
    pub cors: Cors,
    pub rate_limits: RateLimits,
    pub gc: Gc,
    pub web: Web,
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
    pub jwt: Jwt,
    pub master_key: String,
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Jwt {
    pub secret: String,
    pub access_ttl_seconds: u64,
    pub refresh_ttl_seconds: i64,
}

impl Default for Jwt {
    fn default() -> Self {
        Self {
            secret: "VGhpcyBJcyBBIFZlcnkgTG9uZyBBbmQgU2VjdXJlIFNlY3JldCBLZXkgRm9yIENocm9ub1ZDUyBBcHBsaWNhdGlvbiAyMDI1".into(),
            access_ttl_seconds: 900,
            refresh_ttl_seconds: 604800,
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
    pub login: u32,
    pub register: u32,
    pub refresh: u32,
    pub concurrent_uploads: u32,
}

impl Default for RateLimits {
    fn default() -> Self {
        Self {
            login: 5,
            register: 3,
            refresh: 10,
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
            "FULLREPO_JWT_SECRET" => config.fullrepo.security.jwt.secret,
            "FULLREPO_SECURITY_JWT_ACCESS_TTL_SECONDS" => config.fullrepo.security.jwt.access_ttl_seconds,
            "FULLREPO_SECURITY_JWT_REFRESH_TTL_SECONDS" => config.fullrepo.security.jwt.refresh_ttl_seconds,
            "FULLREPO_CORS_ALLOWED_ORIGINS" => config.fullrepo.cors.allowed_origins,
            "FULLREPO_CORS_ALLOWED_METHODS" => config.fullrepo.cors.allowed_methods,
            "FULLREPO_CORS_ALLOWED_HEADERS" => config.fullrepo.cors.allowed_headers,
            "FULLREPO_CORS_EXPOSED_HEADERS" => config.fullrepo.cors.exposed_headers,
            "FULLREPO_CORS_ALLOW_CREDENTIALS" => config.fullrepo.cors.allow_credentials,
            "FULLREPO_CORS_MAX_AGE" => config.fullrepo.cors.max_age,
            "FULLREPO_GC_ENABLED" => config.fullrepo.gc.enabled,
            "FULLREPO_GC_GRACE_PERIOD" => config.fullrepo.gc.grace_period,
            "FULLREPO_GC_INTERVAL" => config.fullrepo.gc.interval,
            "FULLREPO_RATE_LIMITS_LOGIN" => config.fullrepo.rate_limits.login,
            "FULLREPO_RATE_LIMITS_REGISTER" => config.fullrepo.rate_limits.register,
            "FULLREPO_RATE_LIMITS_REFRESH" => config.fullrepo.rate_limits.refresh,
            "FULLREPO_RATE_LIMITS_CONCURRENT_UPLOADS" => config.fullrepo.rate_limits.concurrent_uploads,
        );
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
