//! Credentials (§6.4).
//!
//! * Token in the OS keychain (service `fullrepo`, account `<normalized url>|<email>`),
//!   non-secret metadata in `~/.fullrepo/credentials.json` (0600). If the keychain is
//!   unavailable the token goes into that file instead.
//! * `FULLREPO_TOKEN` + `FULLREPO_EMAIL` override everything (CI).
//!
//! All paths and the secret backend are injected, so tests never touch the real home
//! directory or keychain.

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::client::{auth_self, BasicAuth, ClientConfig};
use crate::error::RemoteError;

pub const KEYRING_SERVICE: &str = "fullrepo";
pub const ENV_TOKEN: &str = "FULLREPO_TOKEN";
pub const ENV_EMAIL: &str = "FULLREPO_EMAIL";
/// Set (non-empty) to never use the OS keychain (tokens go to the 0600 file instead).
pub const ENV_NO_KEYRING: &str = "FULLREPO_NO_KEYRING";

// ------------------------------------------------------------------------------------
// Secret
// ------------------------------------------------------------------------------------

/// A token. `Debug`/`Display` never reveal it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Secret(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Where a credential came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    /// Task token from `.fullrepo/task.json` (`fr task start`).
    Task,
    Env,
    Keyring,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credential {
    /// Normalized server URL.
    pub server: String,
    pub email: String,
    pub user_uid: Option<String>,
    pub token: Secret,
    pub source: CredentialSource,
}

#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error("invalid server URL {0:?}: expected http(s)://host[:port][/path]")]
    InvalidUrl(String),
    #[error("both {ENV_TOKEN} and {ENV_EMAIL} must be set (only {0} is set)")]
    IncompleteEnv(&'static str),
    #[error("credentials file {path}: {message}")]
    File { path: PathBuf, message: String },
    #[error("keychain error: {0}")]
    Keyring(String),
    #[error("token for {server} is missing from the OS keychain; run `fullrepo login` again")]
    TokenMissing { server: String },
    #[error("cannot determine the home directory (HOME is not set)")]
    NoHome,
}

// ------------------------------------------------------------------------------------
// URL normalization
// ------------------------------------------------------------------------------------

/// Normalize a server URL for storage/lookup: trim, lowercase scheme and host, drop default
/// ports (`:80` for http, `:443` for https), strip trailing `/`. The path keeps its case.
/// Query strings, fragments and userinfo are rejected.
pub fn normalize_server_url(url: &str) -> Result<String, CredentialError> {
    let bad = || CredentialError::InvalidUrl(url.to_string());
    let u = url.trim();
    let (scheme, rest) = u.split_once("://").ok_or_else(bad)?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(bad());
    }
    if rest.contains(['?', '#', '@', '\\']) || rest.chars().any(char::is_whitespace) {
        return Err(bad());
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(bad());
    }
    let authority = authority.to_ascii_lowercase();
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let close = after_bracket.find(']').ok_or_else(bad)?;
        let host = &authority[..close + 2];
        let rest = &after_bracket[close + 1..];
        let port = match rest {
            "" => None,
            r => Some(r.strip_prefix(':').ok_or_else(bad)?),
        };
        (host, port)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority.as_str(), None),
        }
    };
    if host.is_empty() || host == "[]" {
        return Err(bad());
    }
    let default_port = if scheme == "http" { "80" } else { "443" };
    let port = match port {
        Some(p) if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) => return Err(bad()),
        Some(p) if p == default_port => None,
        p => p,
    };
    let authority = match port {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let path = path.trim_end_matches('/');
    Ok(format!("{scheme}://{authority}{path}"))
}

/// Keychain account name for a server/email pair.
pub fn keyring_account(normalized_server: &str, email: &str) -> String {
    format!("{normalized_server}|{email}")
}

// ------------------------------------------------------------------------------------
// Secret backends
// ------------------------------------------------------------------------------------

/// Storage for tokens. Implementations: [`KeyringBackend`] (OS keychain),
/// [`NoSecretBackend`] (always unavailable → tokens go to the file), [`MemoryBackend`]
/// (tests).
pub trait SecretBackend: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, CredentialError>;
    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError>;
    fn delete(&self, account: &str) -> Result<(), CredentialError>;
}

/// No keychain: every `set` fails, so the store falls back to the file.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoSecretBackend;

impl SecretBackend for NoSecretBackend {
    fn get(&self, _: &str) -> Result<Option<String>, CredentialError> {
        Ok(None)
    }
    fn set(&self, _: &str, _: &str) -> Result<(), CredentialError> {
        Err(CredentialError::Keyring("no keychain available".into()))
    }
    fn delete(&self, _: &str) -> Result<(), CredentialError> {
        Ok(())
    }
}

/// In-memory backend (tests / embedding). `unavailable` simulates a missing keychain.
#[derive(Debug, Default)]
pub struct MemoryBackend {
    pub entries: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
    pub unavailable: bool,
}

impl SecretBackend for MemoryBackend {
    fn get(&self, account: &str) -> Result<Option<String>, CredentialError> {
        if self.unavailable {
            return Err(CredentialError::Keyring("unavailable".into()));
        }
        Ok(self.entries.lock().map_err(poisoned)?.get(account).cloned())
    }
    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError> {
        if self.unavailable {
            return Err(CredentialError::Keyring("unavailable".into()));
        }
        self.entries
            .lock()
            .map_err(poisoned)?
            .insert(account.to_string(), secret.to_string());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        if self.unavailable {
            return Err(CredentialError::Keyring("unavailable".into()));
        }
        self.entries.lock().map_err(poisoned)?.remove(account);
        Ok(())
    }
}

fn poisoned<T>(_: T) -> CredentialError {
    CredentialError::Keyring("lock poisoned".into())
}

/// OS keychain through the `keyring` crate.
#[cfg(feature = "os-keyring")]
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringBackend;

#[cfg(feature = "os-keyring")]
impl SecretBackend for KeyringBackend {
    fn get(&self, account: &str) -> Result<Option<String>, CredentialError> {
        let e = keyring::Entry::new(KEYRING_SERVICE, account)
            .map_err(|e| CredentialError::Keyring(e.to_string()))?;
        match e.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(CredentialError::Keyring(e.to_string())),
        }
    }
    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError> {
        keyring::Entry::new(KEYRING_SERVICE, account)
            .and_then(|e| e.set_password(secret))
            .map_err(|e| CredentialError::Keyring(e.to_string()))
    }
    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        let e = keyring::Entry::new(KEYRING_SERVICE, account)
            .map_err(|e| CredentialError::Keyring(e.to_string()))?;
        match e.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(CredentialError::Keyring(e.to_string())),
        }
    }
}

/// The platform default backend.
pub fn default_backend() -> Box<dyn SecretBackend> {
    #[cfg(feature = "os-keyring")]
    {
        Box::new(KeyringBackend)
    }
    #[cfg(not(feature = "os-keyring"))]
    {
        Box::new(NoSecretBackend)
    }
}

// ------------------------------------------------------------------------------------
// Paths / env
// ------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CredentialPaths {
    /// `~/.fullrepo/credentials.json`
    pub store_file: PathBuf,
}

impl CredentialPaths {
    pub fn for_home(home: &Path) -> Self {
        CredentialPaths {
            store_file: home.join(".fullrepo").join("credentials.json"),
        }
    }

    /// Paths under the user's real home directory.
    pub fn from_home_env() -> Result<Self, CredentialError> {
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
            .ok_or(CredentialError::NoHome)?;
        Ok(Self::for_home(Path::new(&home)))
    }
}

/// Snapshot of the override environment variables.
#[derive(Debug, Clone, Default)]
pub struct EnvOverride {
    pub token: Option<Secret>,
    pub email: Option<String>,
}

impl EnvOverride {
    pub fn from_process_env() -> Self {
        let get = |k| {
            std::env::var(k)
                .ok()
                .filter(|v: &String| !v.trim().is_empty())
        };
        EnvOverride {
            token: get(ENV_TOKEN).map(Secret::new),
            email: get(ENV_EMAIL),
        }
    }
}

// ------------------------------------------------------------------------------------
// Store file format
// ------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenStorage {
    Keyring,
    File,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoreEntry {
    server: String,
    email: String,
    #[serde(default)]
    user_uid: Option<String>,
    token_storage: TokenStorage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default = "one")]
    version: u32,
    #[serde(default)]
    servers: Vec<StoreEntry>,
}

fn one() -> u32 {
    1
}

/// Result of [`CredentialStore::save`].
#[derive(Debug, Clone)]
pub struct SaveOutcome {
    pub storage: TokenStorage,
    /// Set when the keychain was unavailable and the token went to the file; print once.
    pub warning: Option<String>,
}

// ------------------------------------------------------------------------------------
// Store
// ------------------------------------------------------------------------------------

pub struct CredentialStore {
    paths: CredentialPaths,
    backend: Box<dyn SecretBackend>,
    env: EnvOverride,
}

impl fmt::Debug for CredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialStore")
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

impl CredentialStore {
    pub fn new(paths: CredentialPaths, backend: Box<dyn SecretBackend>, env: EnvOverride) -> Self {
        CredentialStore {
            paths,
            backend,
            env,
        }
    }

    /// Real home dir, platform keychain (unless `FULLREPO_NO_KEYRING` is set) and process
    /// environment.
    pub fn system() -> Result<Self, CredentialError> {
        let no_keyring = std::env::var_os(ENV_NO_KEYRING).is_some_and(|v| !v.is_empty());
        let backend: Box<dyn SecretBackend> = if no_keyring {
            Box::new(NoSecretBackend)
        } else {
            default_backend()
        };
        Ok(Self::new(
            CredentialPaths::from_home_env()?,
            backend,
            EnvOverride::from_process_env(),
        ))
    }

    pub fn paths(&self) -> &CredentialPaths {
        &self.paths
    }

    fn load_file(&self) -> Result<StoreFile, CredentialError> {
        let p = &self.paths.store_file;
        match fs::read(p) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| CredentialError::File {
                path: p.clone(),
                message: format!("cannot parse: {e}"),
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(StoreFile {
                version: 1,
                servers: vec![],
            }),
            Err(e) => Err(CredentialError::File {
                path: p.clone(),
                message: e.to_string(),
            }),
        }
    }

    fn write_file(&self, store: &StoreFile) -> Result<(), CredentialError> {
        let path = &self.paths.store_file;
        let json =
            serde_json::to_vec_pretty(store).map_err(|error| credential_file(path, error))?;
        write_private_file(path, &json)
    }

    /// Find credentials for `server`: env override → own store.
    pub fn lookup(&self, server: &str) -> Result<Option<Credential>, CredentialError> {
        let server = normalize_server_url(server)?;
        match (&self.env.token, &self.env.email) {
            (Some(t), Some(e)) => {
                return Ok(Some(Credential {
                    server,
                    email: e.clone(),
                    user_uid: None,
                    token: t.clone(),
                    source: CredentialSource::Env,
                }))
            }
            (Some(_), None) => return Err(CredentialError::IncompleteEnv(ENV_TOKEN)),
            (None, Some(_)) => return Err(CredentialError::IncompleteEnv(ENV_EMAIL)),
            (None, None) => {}
        }
        let store = self.load_file()?;
        if let Some(e) = store
            .servers
            .iter()
            .find(|e| normalize_server_url(&e.server).ok().as_deref() == Some(&server))
        {
            let (token, source) = match e.token_storage {
                TokenStorage::File => (e.token.clone(), CredentialSource::File),
                TokenStorage::Keyring => (
                    self.backend.get(&keyring_account(&server, &e.email))?,
                    CredentialSource::Keyring,
                ),
            };
            let token =
                token
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| CredentialError::TokenMissing {
                        server: server.clone(),
                    })?;
            return Ok(Some(Credential {
                server,
                email: e.email.clone(),
                user_uid: e.user_uid.clone(),
                token: Secret::new(token),
                source,
            }));
        }
        Ok(None)
    }

    /// Save credentials for `server` (one entry per server).
    pub fn save(
        &self,
        server: &str,
        email: &str,
        user_uid: Option<&str>,
        token: &Secret,
    ) -> Result<SaveOutcome, CredentialError> {
        let server = normalize_server_url(server)?;
        let mut store = self.load_file()?;
        // Remove previous entries for this server (and their keychain items).
        let (old, keep): (Vec<_>, Vec<_>) = store
            .servers
            .into_iter()
            .partition(|e| normalize_server_url(&e.server).ok().as_deref() == Some(&server));
        store.servers = keep;
        for e in &old {
            if e.token_storage == TokenStorage::Keyring && e.email != email {
                let _ = self.backend.delete(&keyring_account(&server, &e.email));
            }
        }
        let account = keyring_account(&server, email);
        let (storage, file_token, warning) = match self.backend.set(&account, token.expose()) {
            Ok(()) => (TokenStorage::Keyring, None, None),
            Err(e) => (
                TokenStorage::File,
                Some(token.expose().to_string()),
                Some(format!(
                    "warning: OS keychain unavailable ({e}); token stored in {} (mode 0600)",
                    self.paths.store_file.display()
                )),
            ),
        };
        store.servers.push(StoreEntry {
            server,
            email: email.to_string(),
            user_uid: user_uid.map(str::to_string),
            token_storage: storage,
            token: file_token,
        });
        store.version = 1;
        self.write_file(&store)?;
        Ok(SaveOutcome { storage, warning })
    }

    /// Remove stored credentials for `server` (own store only). Returns whether any existed.
    pub fn remove(&self, server: &str) -> Result<bool, CredentialError> {
        let server = normalize_server_url(server)?;
        let mut store = self.load_file()?;
        let before = store.servers.len();
        let mut removed = Vec::new();
        store.servers.retain(|e| {
            let m = normalize_server_url(&e.server).ok().as_deref() == Some(&server);
            if m {
                removed.push(e.clone());
            }
            !m
        });
        for e in removed {
            if e.token_storage == TokenStorage::Keyring {
                self.backend.delete(&keyring_account(&server, &e.email))?;
            }
        }
        if store.servers.len() != before {
            self.write_file(&store)?;
            return Ok(true);
        }
        Ok(false)
    }
}

fn credential_file(path: &Path, error: impl fmt::Display) -> CredentialError {
    CredentialError::File {
        path: path.to_owned(),
        message: error.to_string(),
    }
}

fn write_private_file(path: &Path, contents: &[u8]) -> Result<(), CredentialError> {
    let io = |error| credential_file(path, error);
    let dir = path
        .parent()
        .ok_or_else(|| credential_file(path, "no parent directory"))?;
    create_private_dir(dir).map_err(io)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".credentials-")
        .tempfile_in(dir)
        .map_err(io)?;
    set_private_perms(tmp.path()).map_err(io)?;
    tmp.write_all(contents).map_err(io)?;
    tmp.as_file().sync_all().map_err(io)?;
    tmp.persist(path)
        .map_err(|error| credential_file(path, error))?;
    Ok(())
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if dir.is_dir() {
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(unix)]
fn set_private_perms(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn set_private_perms(_: &Path) -> std::io::Result<()> {
    Ok(())
}

// ------------------------------------------------------------------------------------
// Login
// ------------------------------------------------------------------------------------

/// Result of [`login`].
#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub credential: Credential,
    pub save: SaveOutcome,
}

/// `login --server <url> --email <email>`:
/// `GET {server}/api/auth/self` with Basic `email:token`; on success store the credential
/// with the email and userUid confirmed by the server.
pub fn login(
    store: &CredentialStore,
    server: &str,
    email: &str,
    token: &Secret,
    cfg: &ClientConfig,
) -> Result<LoginOutcome, RemoteError> {
    let server = normalize_server_url(server).map_err(|e| RemoteError::Usage(e.to_string()))?;
    let auth = BasicAuth::new(email, token.expose())?;
    let me = auth_self(&server, &auth, cfg)?;
    let confirmed_email = me
        .email
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| email.to_string());
    let save = store
        .save(&server, &confirmed_email, me.user_uid.as_deref(), token)
        .map_err(|e| RemoteError::local(e.to_string()))?;
    let source = match save.storage {
        TokenStorage::Keyring => CredentialSource::Keyring,
        TokenStorage::File => CredentialSource::File,
    };
    Ok(LoginOutcome {
        credential: Credential {
            server,
            email: confirmed_email,
            user_uid: me.user_uid,
            token: token.clone(),
            source,
        },
        save,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &Path, backend: Box<dyn SecretBackend>, env: EnvOverride) -> CredentialStore {
        CredentialStore::new(CredentialPaths::for_home(dir), backend, env)
    }

    #[test]
    fn url_normalization() {
        let n = |s| normalize_server_url(s).unwrap();
        assert_eq!(n(" HTTP://Example.COM:80/ "), "http://example.com");
        assert_eq!(n("https://h:443/Base/"), "https://h/Base");
        assert_eq!(n("http://localhost:8081"), "http://localhost:8081");
        assert_eq!(n("http://[::1]:8080/"), "http://[::1]:8080");
        for bad in [
            "localhost:8080",
            "ftp://x",
            "http://",
            "http://u@h",
            "http://h?x",
            "http://h:x",
        ] {
            assert!(normalize_server_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn save_and_lookup_keyring() {
        let tmp = tempfile::tempdir().unwrap();
        let s = store(
            tmp.path(),
            Box::<MemoryBackend>::default(),
            EnvOverride::default(),
        );
        let out = s
            .save("http://H:8081/", "a@b", Some("uid"), &Secret::new("tok"))
            .unwrap();
        assert_eq!(out.storage, TokenStorage::Keyring);
        assert!(out.warning.is_none());
        let text = fs::read_to_string(&s.paths().store_file).unwrap();
        assert!(
            !text.contains("tok\""),
            "token must not be in the file: {text}"
        );
        let c = s.lookup("http://h:8081").unwrap().unwrap();
        assert_eq!(c.token.expose(), "tok");
        assert_eq!(c.source, CredentialSource::Keyring);
        assert_eq!(c.user_uid.as_deref(), Some("uid"));
        assert!(s.lookup("http://other").unwrap().is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = fs::metadata(&s.paths().store_file)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o777, 0o600);
        }
        assert!(s.remove("http://h:8081/").unwrap());
        assert!(s.lookup("http://h:8081").unwrap().is_none());
    }

    #[test]
    fn falls_back_to_file_when_keyring_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        let backend = MemoryBackend {
            unavailable: true,
            ..Default::default()
        };
        let s = store(tmp.path(), Box::new(backend), EnvOverride::default());
        let out = s
            .save("http://h", "a@b", None, &Secret::new("tok"))
            .unwrap();
        assert_eq!(out.storage, TokenStorage::File);
        assert!(out.warning.is_some());
        assert!(!out.warning.unwrap().contains("tok "));
        let c = s.lookup("http://h").unwrap().unwrap();
        assert_eq!(c.token.expose(), "tok");
        assert_eq!(c.source, CredentialSource::File);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = fs::metadata(&s.paths().store_file)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o777, 0o600);
        }
    }

    #[test]
    fn missing_keyring_token_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let s = store(
            tmp.path(),
            Box::<MemoryBackend>::default(),
            EnvOverride::default(),
        );
        s.save("http://h", "a@b", None, &Secret::new("tok"))
            .unwrap();
        let s2 = store(
            tmp.path(),
            Box::<MemoryBackend>::default(),
            EnvOverride::default(),
        );
        assert!(matches!(
            s2.lookup("http://h"),
            Err(CredentialError::TokenMissing { .. })
        ));
    }

    #[test]
    fn env_override() {
        let tmp = tempfile::tempdir().unwrap();
        let env = EnvOverride {
            token: Some(Secret::new("envtok")),
            email: Some("ci@x".into()),
        };
        let s = store(tmp.path(), Box::<MemoryBackend>::default(), env);
        let c = s.lookup("http://anything").unwrap().unwrap();
        assert_eq!(c.source, CredentialSource::Env);
        assert_eq!(c.token.expose(), "envtok");
        let half = EnvOverride {
            token: Some(Secret::new("t")),
            email: None,
        };
        let s = store(tmp.path(), Box::<MemoryBackend>::default(), half);
        assert!(matches!(
            s.lookup("http://h"),
            Err(CredentialError::IncompleteEnv(_))
        ));
    }

    #[test]
    fn secret_never_printed() {
        let c = Credential {
            server: "http://h".into(),
            email: "e".into(),
            user_uid: None,
            token: Secret::new("supersecret"),
            source: CredentialSource::File,
        };
        assert!(!format!("{c:?}").contains("supersecret"));
        assert!(!format!("{}", c.token).contains("supersecret"));
    }
}
