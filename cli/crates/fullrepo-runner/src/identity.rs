//! The runner's key, enrollment and local policy, kept in a private state directory.

use crate::protocol::{encode_public, public_key, tool, EnrollRequest, Enrollment};
use anyhow::{bail, ensure, Context, Result};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{io::Write, path::Path, time::Duration};
use url::Url;

/// Limits set by the runner's owner. The server may ask for less, never for more.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Policy {
    /// Image per execution profile. Images are never pulled by the runner.
    pub images: std::collections::BTreeMap<String, String>,
    pub max_workspaces: usize,
    pub cpus: f64,
    pub memory_mb: u64,
    pub pids: u64,
    /// Size of the workspace file system (in memory, so it also counts towards `memory_mb`).
    pub disk_mb: u64,
    pub exec_timeout_s: u64,
    pub ttl_s: u64,
    pub log_bytes: usize,
    /// Memory left for the host: all workspaces together must fit in the rest.
    pub host_reserve_mb: u64,
    /// Accept a container engine that runs as root directly on this host.
    pub allow_rootful_engine: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            images: [("python".into(), "python:3.12-slim".into())].into(),
            max_workspaces: 2,
            cpus: 1.0,
            memory_mb: 512,
            pids: 128,
            disk_mb: 64,
            exec_timeout_s: 600,
            ttl_s: 4 * 3600,
            log_bytes: 1024 * 1024,
            host_reserve_mb: 512,
            allow_rootful_engine: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Config {
    pub runner_id: String,
    pub hub_url: Url,
    pub hub_signing_key: String,
    #[serde(default)]
    pub policy: Policy,
}

/// The server URL for `path`. Plain HTTP is accepted only for loopback tests.
pub fn endpoint(hub: &Url, path: &str, websocket: bool) -> Result<Url> {
    let loopback = match hub.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    ensure!(
        hub.username().is_empty() && hub.password().is_none(),
        "The server URL must not contain credentials"
    );
    let scheme = match (hub.scheme(), websocket) {
        ("https", false) => "https",
        ("https", true) => "wss",
        ("http", false) if loopback => "http",
        ("http", true) if loopback => "ws",
        _ => bail!("The server URL must use HTTPS (HTTP is allowed for loopback tests)"),
    };
    let mut url = hub.clone();
    url.set_scheme(scheme)
        .map_err(|()| anyhow::anyhow!("Invalid server URL"))?;
    url.set_path(path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn private_file(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path.parent().context("Missing state directory")?;
    // Temporary files are created with mode 0600.
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)
        .with_context(|| format!("Could not create {}", path.display()))?;
    Ok(())
}

pub fn load(directory: &Path) -> Result<(Config, SigningKey)> {
    let path = directory.join("identity.key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::symlink_metadata(&path)
            .context("This runner is not enrolled")?
            .permissions()
            .mode();
        ensure!(mode & 0o777 == 0o600, "The runner key must have mode 0600");
    }
    let key: [u8; 32] = std::fs::read(path)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("Invalid runner key"))?;
    let config: Config = serde_json::from_slice(&std::fs::read(directory.join("config.json"))?)
        .context("Invalid config.json")?;
    public_key(&config.hub_signing_key)?;
    Ok((config, SigningKey::from_bytes(&key)))
}

/// Exchanges a one-time token for an identity. The private key never leaves the state directory.
pub fn enroll(directory: &Path, hub: Url, token: &str, policy: Policy) -> Result<Config> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)?;
    ensure!(
        !directory.join("config.json").exists(),
        "This runner is already enrolled"
    );
    let url = endpoint(&hub, "/runner/v1/enroll", false)?;
    let mut secret = [0; 32];
    getrandom::getrandom(&mut secret).map_err(|error| anyhow::anyhow!("{error}"))?;
    let key = SigningKey::from_bytes(&secret);
    let response: Enrollment = match ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(30))
        .build()
        .post(url.as_str())
        .send_json(EnrollRequest {
            enroll_token: token.into(),
            public_key: encode_public(&key),
            kind: "sandbox".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            capabilities: tool::ALL.map(String::from).to_vec(),
            host: json!({"os":std::env::consts::OS,"arch":std::env::consts::ARCH}),
        }) {
        Ok(response) => response.into_json()?,
        Err(ureq::Error::Status(status, response)) => {
            bail!(
                "Enrollment was refused ({status}): {}",
                response.into_string().unwrap_or_default()
            )
        }
        Err(error) => return Err(error.into()),
    };
    public_key(&response.hub_signing_key)?;
    let config = Config {
        runner_id: response.runner_id,
        hub_url: hub,
        hub_signing_key: response.hub_signing_key,
        policy,
    };
    // A key left by an interrupted enrollment was never accepted by the server.
    let path = directory.join("identity.key");
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    private_file(&path, &secret)?;
    private_file(
        &directory.join("config.json"),
        &serde_json::to_vec_pretty(&config)?,
    )?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_http_is_only_for_loopback() {
        let url = |text: &str| endpoint(&Url::parse(text).unwrap(), "/runner/v1", true);
        assert_eq!(
            url("https://repo.example").unwrap().as_str(),
            "wss://repo.example/runner/v1"
        );
        assert_eq!(
            url("http://127.0.0.1:8081/x?y").unwrap().as_str(),
            "ws://127.0.0.1:8081/runner/v1"
        );
        assert!(url("http://repo.example").is_err());
        assert!(url("http://localhost.example").is_err());
        assert!(url("https://user:secret@repo.example").is_err());
    }
}
