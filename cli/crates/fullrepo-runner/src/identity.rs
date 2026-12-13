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
    /// Size of `/tmp` (in memory too): caches of package managers and compilers.
    pub tmp_mb: u64,
    pub exec_timeout_s: u64,
    pub ttl_s: u64,
    pub log_bytes: usize,
    /// Memory left for the host: all workspaces together must fit in the rest.
    pub host_reserve_mb: u64,
    /// Accept a container engine that runs as root directly on this host.
    pub allow_rootful_engine: bool,
    /// The container engine of this runner (`DOCKER_HOST`), e.g. a rootless engine's socket.
    /// Empty: the environment's.
    pub engine_host: String,
    /// Accept an engine that holds workspaces of another runner identity. Off: one engine, one
    /// runner, one owner.
    pub allow_shared_engine: bool,
    /// The runner replaces its key when it is older than this; 0 only on request.
    pub key_max_age_days: u64,
    /// Network access of workspaces: `none`, or `registries`: executions that ask for it reach the
    /// hosts of `egress_hosts` over HTTPS, through the runner. Workspace containers never have a
    /// network interface besides loopback either way.
    pub network: String,
    /// Host names (`pypi.org`) or suffixes (`*.crates.io`) that network executions may reach on
    /// port 443. Empty: none.
    pub egress_hosts: Vec<String>,
    /// Bytes one network execution may transfer in both directions together.
    pub egress_bytes: u64,
}

/// Package registries of the supported toolchains, as a starting point for `egress_hosts`. Never
/// allowed unless the owner puts them into the policy.
pub const REGISTRY_HOSTS: &[&str] = &[
    "pypi.org",
    "files.pythonhosted.org",
    "registry.npmjs.org",
    "index.crates.io",
    "static.crates.io",
    "repo.packagist.org",
    "api.github.com",
    "codeload.github.com",
];

impl Default for Policy {
    fn default() -> Self {
        Self {
            images: [
                ("python", "fullrepo-sandbox-python:1"),
                ("node", "fullrepo-sandbox-node:1"),
                ("rust", "fullrepo-sandbox-rust:1"),
                ("php", "fullrepo-sandbox-php:1"),
            ]
            .map(|(profile, image)| (profile.into(), image.into()))
            .into(),
            max_workspaces: 2,
            cpus: 1.0,
            memory_mb: 512,
            pids: 128,
            disk_mb: 64,
            tmp_mb: 64,
            exec_timeout_s: 600,
            ttl_s: 4 * 3600,
            log_bytes: 1024 * 1024,
            host_reserve_mb: 512,
            allow_rootful_engine: false,
            engine_host: String::new(),
            allow_shared_engine: false,
            key_max_age_days: 30,
            network: "none".into(),
            egress_hosts: Vec::new(),
            egress_bytes: 512 * 1024 * 1024,
        }
    }
}

impl Policy {
    /// A network policy the runner can enforce.
    pub fn check(&self) -> Result<()> {
        match self.network.as_str() {
            "none" => Ok(()),
            "registries" => {
                ensure!(
                    !self.egress_hosts.is_empty(),
                    "The network policy \"registries\" needs egress_hosts"
                );
                for host in &self.egress_hosts {
                    ensure!(
                        crate::egress::valid_pattern(host),
                        "Invalid egress host {host:?}: use a host name such as pypi.org or *.crates.io"
                    );
                }
                Ok(())
            }
            other => bail!("Unknown network policy {other:?}: use \"none\" or \"registries\""),
        }
    }
}

/// A directory a native runner shares (S3.1). Native execution is off unless `exec` is set by the
/// device's owner (`fr agent share --allow-exec`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Project {
    pub path: std::path::PathBuf,
    /// The repository key whose authorization covers this directory.
    pub repository: String,
    #[serde(default = "yes")]
    pub write: bool,
    #[serde(default)]
    pub exec: bool,
    #[serde(default)]
    pub pty: bool,
    /// S4: a browser on this device for AI clients (`fr agent share --allow-browser`).
    #[serde(default)]
    pub browser: bool,
    /// Origins the browser may open besides loopback ones (`http://localhost:*` and the like), as
    /// `scheme://host[:port]`, or `*` for any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub browser_origins: Vec<String>,
}

fn yes() -> bool {
    true
}

pub const SANDBOX: &str = "sandbox";
pub const NATIVE: &str = "native";

fn sandbox_kind() -> String {
    SANDBOX.into()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Config {
    pub runner_id: String,
    /// `sandbox` (containers, S2/S3) or `native` (this machine's own environment, S3.1).
    #[serde(default = "sandbox_kind")]
    pub kind: String,
    /// Native runners: shared directories by name.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub projects: std::collections::BTreeMap<String, Project>,
    /// The owner the server enrolled this runner for. Assignments for anyone else are refused.
    #[serde(default)]
    pub tenant_id: String,
    pub hub_url: Url,
    pub hub_signing_key: String,
    #[serde(default)]
    pub policy: Policy,
    /// Where `config.json` was read from; not stored.
    #[serde(skip)]
    pub state_dir: Option<std::path::PathBuf>,
}

pub const KEY_FILE: &str = "identity.key";
/// A key offered to the server and not yet confirmed.
pub const NEXT_KEY_FILE: &str = "identity.key.next";
/// Present: replace the key at the next opportunity.
pub const ROTATE_REQUEST: &str = "rotate-key";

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
    write_private(path, contents, false)
}

/// Written completely or not at all, mode 0600.
pub(crate) fn write_private(path: &Path, contents: &[u8], replace: bool) -> Result<()> {
    let parent = path.parent().context("Missing state directory")?;
    // Temporary files are created with mode 0600.
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(path)
            .with_context(|| format!("Could not write {}", path.display()))?;
    } else {
        file.persist_noclobber(path)
            .with_context(|| format!("Could not create {}", path.display()))?;
    }
    Ok(())
}

fn read_key(path: &Path) -> Result<SigningKey> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::symlink_metadata(path).context("This runner is not enrolled")?;
        ensure!(metadata.is_file(), "The runner key must be a regular file");
        ensure!(
            metadata.permissions().mode() & 0o777 == 0o600,
            "The runner key must have mode 0600"
        );
    }
    let key: [u8; 32] = std::fs::read(path)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("Invalid runner key"))?;
    Ok(SigningKey::from_bytes(&key))
}

pub fn load(directory: &Path) -> Result<(Config, SigningKey)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(directory)?.permissions().mode();
        ensure!(
            mode & 0o077 == 0,
            "The state directory must not be accessible to other users (mode 0700)"
        );
    }
    let key = read_key(&directory.join(KEY_FILE))?;
    let mut config: Config = serde_json::from_slice(&std::fs::read(directory.join("config.json"))?)
        .context("Invalid config.json")?;
    public_key(&config.hub_signing_key)?;
    if config.kind == SANDBOX {
        config.policy.check()?;
    }
    config.state_dir = Some(directory.to_owned());
    Ok((config, key))
}

/// Stores a changed configuration, such as a new hub key.
pub fn save(config: &Config) -> Result<()> {
    let directory = config
        .state_dir
        .as_deref()
        .context("The configuration has no state directory")?;
    write_private(
        &directory.join("config.json"),
        &serde_json::to_vec_pretty(config)?,
        true,
    )
}

/// Whether the key should be replaced now: on request, or by age.
pub fn rotation_due(directory: &Path, policy: &Policy) -> bool {
    if directory.join(ROTATE_REQUEST).exists() || directory.join(NEXT_KEY_FILE).exists() {
        return true;
    }
    if policy.key_max_age_days == 0 {
        return false;
    }
    std::fs::metadata(directory.join(KEY_FILE))
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age.as_secs() > policy.key_max_age_days * 86_400)
}

/// The key to offer: one offered before and not confirmed, or a new one. It replaces the current
/// key only after the server confirms it ([`commit_rotation`]), so a crash in between loses nothing.
pub fn next_key(directory: &Path) -> Result<SigningKey> {
    let path = directory.join(NEXT_KEY_FILE);
    if path.exists() {
        return read_key(&path);
    }
    let mut secret = [0; 32];
    getrandom::getrandom(&mut secret).map_err(|error| anyhow::anyhow!("{error}"))?;
    private_file(&path, &secret)?;
    Ok(SigningKey::from_bytes(&secret))
}

/// The server confirmed `confirmed`: it becomes the key.
pub fn commit_rotation(directory: &Path, confirmed: &SigningKey) -> Result<()> {
    let next = directory.join(NEXT_KEY_FILE);
    ensure!(
        read_key(&next)?.verifying_key() == confirmed.verifying_key(),
        "The confirmed key is not the offered key"
    );
    std::fs::rename(&next, directory.join(KEY_FILE))?;
    if let Ok(dir) = std::fs::File::open(directory) {
        let _ = dir.sync_all();
    }
    let _ = std::fs::remove_file(directory.join(ROTATE_REQUEST));
    Ok(())
}

/// Exchanges a one-time token for an identity. The private key never leaves the state directory.
pub fn enroll(
    directory: &Path,
    hub: Url,
    token: &str,
    policy: Policy,
    kind: &str,
) -> Result<Config> {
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
            kind: kind.into(),
            version: crate::protocol::VERSION.into(),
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
        kind: kind.into(),
        projects: Default::default(),
        tenant_id: response.tenant_id,
        hub_url: hub,
        hub_signing_key: response.hub_signing_key,
        policy,
        state_dir: Some(directory.to_owned()),
    };
    // A key left by an interrupted enrollment was never accepted by the server.
    let path = directory.join(KEY_FILE);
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
    fn a_rotation_survives_a_crash_and_only_the_confirmed_key_is_kept() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        private_file(&dir.join(KEY_FILE), &[9; 32]).unwrap();
        let policy = Policy {
            key_max_age_days: 0,
            ..Policy::default()
        };
        assert!(!rotation_due(dir, &policy));
        std::fs::write(dir.join(ROTATE_REQUEST), b"").unwrap();
        assert!(rotation_due(dir, &policy));
        let offered = next_key(dir).unwrap();
        // A crash before the confirmation: the same key is offered again.
        assert_eq!(
            next_key(dir).unwrap().verifying_key(),
            offered.verifying_key()
        );
        assert!(commit_rotation(dir, &SigningKey::from_bytes(&[3; 32])).is_err());
        commit_rotation(dir, &offered).unwrap();
        assert_eq!(
            read_key(&dir.join(KEY_FILE)).unwrap().verifying_key(),
            offered.verifying_key()
        );
        assert!(!dir.join(NEXT_KEY_FILE).exists());
        assert!(!rotation_due(dir, &policy));
    }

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
