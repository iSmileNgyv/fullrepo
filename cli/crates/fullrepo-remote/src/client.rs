//! Blocking HTTP client for the sync endpoints (§6.2) and the API routes the CLI uses.

use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::time::Duration;

use base64::Engine;
use fullrepo_core::path_access::EffectiveAccess;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::credentials::Credential;
use crate::error::RemoteError;
use crate::id::{CommitId, ObjectId};
use crate::pack::{PackReader, CONTENT_TYPE};
use crate::protocol::*;

/// Maximum ids per `missing` / `download` request accepted by the server.
pub const MAX_IDS_PER_REQUEST: usize = 10_000;
/// Largest JSON response body we are willing to parse.
const MAX_JSON_BODY: u64 = 1 << 30;
/// Error bodies are truncated to this many bytes in error messages.
const MAX_ERROR_BODY: u64 = 8 * 1024;

/// Body reader type handed to pack consumers.
pub type BodyReader = Box<dyn Read + Send + Sync + 'static>;

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub connect_timeout: Duration,
    /// Per-read/-write socket inactivity timeout (not a whole-transfer timeout, so large
    /// packs are fine).
    pub io_timeout: Duration,
    /// Additional attempts for idempotent requests (DESIGN §6.3: 3).
    pub retries: u32,
    /// First backoff delay; doubles per attempt.
    pub backoff: Duration,
    pub user_agent: String,
    /// Maximum simultaneous upload requests.
    pub upload_jobs: usize,
}

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            connect_timeout: Duration::from_secs(15),
            io_timeout: Duration::from_secs(120),
            retries: 3,
            backoff: Duration::from_millis(250),
            user_agent: format!("fullrepo-rs/{}", env!("CARGO_PKG_VERSION")),
            upload_jobs: std::env::var("FULLREPO_UPLOAD_JOBS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(4),
        }
    }
}

/// HTTP Basic credentials (`email:token` or `userUid:token`).
#[derive(Clone)]
pub struct BasicAuth {
    pub(crate) header: String,
}

impl std::fmt::Debug for BasicAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BasicAuth(<redacted>)")
    }
}

impl BasicAuth {
    pub fn new(username: &str, token: &str) -> Result<Self, RemoteError> {
        if username.trim().is_empty() {
            return Err(RemoteError::Usage(
                "no email or userUid configured for credentials".into(),
            ));
        }
        if token.trim().is_empty() {
            return Err(RemoteError::Usage(
                "no token configured for credentials".into(),
            ));
        }
        let raw = format!("{username}:{token}");
        Ok(BasicAuth {
            header: format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
            ),
        })
    }

    /// Username: email if present, else userUid.
    pub fn from_credential(c: &Credential) -> Result<Self, RemoteError> {
        let user = match (&c.email, &c.user_uid) {
            (e, _) if !e.trim().is_empty() => e.as_str(),
            (_, Some(u)) if !u.trim().is_empty() => u.as_str(),
            _ => "",
        };
        BasicAuth::new(user, c.token.expose())
    }
}

/// Percent-encode one URL path segment (RFC 3986 unreserved characters pass through).
/// `.` and `..` are fully escaped so they can never act as dot-segments.
pub fn encode_path_segment(s: &str) -> String {
    if s == "." || s == ".." {
        return s.replace('.', "%2E");
    }
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn build_agent(cfg: &ClientConfig) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(cfg.connect_timeout)
        .timeout_read(cfg.io_timeout)
        .timeout_write(cfg.io_timeout)
        // Never follow redirects: they would replay POST bodies as GET and could carry the
        // Basic credentials to another host. A redirect surfaces as an error instead.
        .redirects(0)
        .user_agent(&cfg.user_agent)
        .try_proxy_from_env(true)
        .build()
}

fn strip_trailing_slashes(s: &str) -> &str {
    s.trim().trim_end_matches('/')
}

/// Client bound to one repository on one server.
#[derive(Clone)]
pub struct RemoteClient {
    agent: ureq::Agent,
    base_url: String,
    repo_key: String,
    auth: Option<BasicAuth>,
    cfg: ClientConfig,
}

impl std::fmt::Debug for RemoteClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteClient")
            .field("base_url", &self.base_url)
            .field("repo_key", &self.repo_key)
            .finish_non_exhaustive()
    }
}

impl RemoteClient {
    pub fn new(
        base_url: &str,
        repo_key: &str,
        auth: Option<BasicAuth>,
        cfg: ClientConfig,
    ) -> Result<Self, RemoteError> {
        let base = strip_trailing_slashes(base_url);
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(RemoteError::Usage(format!(
                "invalid server URL {base_url:?}: must start with http:// or https://"
            )));
        }
        if repo_key.trim().is_empty() {
            return Err(RemoteError::Usage("repository key is empty".into()));
        }
        Ok(RemoteClient {
            agent: build_agent(&cfg),
            base_url: base.to_string(),
            repo_key: repo_key.to_string(),
            auth,
            cfg,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn repo_key(&self) -> &str {
        &self.repo_key
    }

    pub(crate) fn upload_jobs(&self) -> usize {
        self.cfg.upload_jobs.clamp(1, 16)
    }

    fn sync_url(&self, path: &str) -> String {
        format!(
            "{}/api/repositories/{}/sync/{}",
            self.base_url,
            encode_path_segment(&self.repo_key),
            path
        )
    }

    fn api_url(&self, path: &str) -> String {
        format!(
            "{}/api/repositories/{}/{}",
            self.base_url,
            encode_path_segment(&self.repo_key),
            path
        )
    }

    fn request(&self, method: &str, url: &str) -> ureq::Request {
        let mut r = self.agent.request(method, url);
        if let Some(a) = &self.auth {
            r = r.set("Authorization", &a.header);
        }
        r
    }

    /// Run `op`; when `idempotent`, retry retryable failures with exponential backoff.
    fn with_retry<T>(
        &self,
        idempotent: bool,
        op: impl FnMut() -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        self.with_retry_when(|error| idempotent && error.is_retryable(), op)
    }

    fn with_retry_when<T>(
        &self,
        retryable: impl Fn(&RemoteError) -> bool,
        mut op: impl FnMut() -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        let mut attempt = 0u32;
        loop {
            match op() {
                Ok(v) => return Ok(v),
                Err(e) if attempt < self.cfg.retries && retryable(&e) => {
                    let delay = self.cfg.backoff.saturating_mul(1u32 << attempt.min(16));
                    std::thread::sleep(delay);
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T, RemoteError> {
        self.with_retry(true, || {
            let resp = send(
                self.request("GET", url).set("Accept", "application/json"),
                Body::Empty,
            )?;
            read_json(resp)
        })
    }

    fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        url: &str,
        body: &B,
        idempotent: bool,
    ) -> Result<T, RemoteError> {
        let bytes = serde_json::to_vec(body)
            .map_err(|e| RemoteError::Protocol(format!("cannot encode request: {e}")))?;
        self.with_retry(idempotent, || {
            let resp = send(
                self.request("POST", url)
                    .set("Accept", "application/json")
                    .set("Content-Type", "application/json"),
                Body::Bytes(&bytes),
            )?;
            read_json(resp)
        })
    }

    // ---------------------------------- sync -----------------------------------------

    /// `GET /refs`.
    pub fn refs(&self) -> Result<RefsResponse, RemoteError> {
        self.get_json(&self.sync_url("refs"))
    }

    /// `POST /objects/missing`, chunked at 10 000 ids. Result order follows the input.
    pub fn objects_missing(&self, ids: &[ObjectId]) -> Result<Vec<ObjectId>, RemoteError> {
        let url = self.sync_url("objects/missing");
        let mut out = Vec::new();
        for chunk in ids.chunks(MAX_IDS_PER_REQUEST) {
            let r: MissingObjectsResponse =
                self.post_json(&url, &HashesRequest { hashes: chunk }, true)?;
            let asked: std::collections::HashSet<&ObjectId> = chunk.iter().collect();
            if let Some(bad) = r.missing.iter().find(|m| !asked.contains(m)) {
                return Err(RemoteError::Protocol(format!(
                    "objects/missing returned an id that was not asked for: {bad}"
                )));
            }
            let missing: std::collections::HashSet<ObjectId> = r.missing.into_iter().collect();
            out.extend(chunk.iter().filter(|id| missing.contains(id)).copied());
        }
        Ok(out)
    }

    /// `POST /commits/missing`, chunked at 10 000 ids. Result order follows the input.
    pub fn commits_missing(&self, ids: &[CommitId]) -> Result<Vec<CommitId>, RemoteError> {
        let url = self.sync_url("commits/missing");
        let mut out = Vec::new();
        for chunk in ids.chunks(MAX_IDS_PER_REQUEST) {
            let r: MissingCommitsResponse =
                self.post_json(&url, &IdsRequest { ids: chunk }, true)?;
            let missing: std::collections::HashSet<CommitId> = r.missing.into_iter().collect();
            if let Some(bad) = missing.iter().find(|m| !chunk.contains(m)) {
                return Err(RemoteError::Protocol(format!(
                    "commits/missing returned an id that was not asked for: {bad}"
                )));
            }
            out.extend(chunk.iter().filter(|id| missing.contains(id)).cloned());
        }
        Ok(out)
    }

    /// `POST /commits/fetch`.
    pub fn commits_fetch(
        &self,
        wants: &[CommitId],
        haves: &[CommitId],
        limit: Option<u32>,
    ) -> Result<CommitsFetchResponse, RemoteError> {
        let r: CommitsFetchResponse = self.post_json(
            &self.sync_url("commits/fetch"),
            &CommitsFetchRequest {
                wants,
                haves,
                limit,
            },
            true,
        )?;
        Ok(r)
    }

    /// `POST /objects/download` for at most 10 000 ids. `consume` receives the streaming
    /// pack; on a retryable failure (connection reset, 5xx) the whole request is retried and
    /// `consume` is called again with a fresh pack, so it must be idempotent (storing
    /// content-addressed blobs is).
    pub fn objects_download<F>(&self, ids: &[ObjectId], mut consume: F) -> Result<(), RemoteError>
    where
        F: FnMut(&mut PackReader<BodyReader>) -> Result<(), RemoteError>,
    {
        if ids.len() > MAX_IDS_PER_REQUEST {
            return Err(RemoteError::Usage(format!(
                "objects/download accepts at most {MAX_IDS_PER_REQUEST} ids"
            )));
        }
        let url = self.sync_url("objects/download");
        let bytes = serde_json::to_vec(&HashesRequest { hashes: ids })
            .map_err(|e| RemoteError::Protocol(e.to_string()))?;
        self.with_retry(true, || {
            let resp = send(
                self.request("POST", &url)
                    .set("Accept", CONTENT_TYPE)
                    .set("Content-Type", "application/json"),
                Body::Bytes(&bytes),
            )?;
            let ct = resp.content_type().to_string();
            if ct != CONTENT_TYPE {
                return Err(RemoteError::Protocol(format!(
                    "objects/download answered with content type {ct:?}, expected {CONTENT_TYPE}"
                )));
            }
            let mut pack = PackReader::new(resp.into_reader())?;
            consume(&mut pack)
        })
    }

    /// `POST /objects/upload` with an already encoded pack of `len` bytes. Upload is
    /// idempotent (content-addressed), so it is retried; `body` is rewound per attempt.
    pub fn objects_upload<B: Read + Seek>(
        &self,
        body: &mut B,
        len: u64,
    ) -> Result<UploadResponse, RemoteError> {
        let url = self.sync_url("objects/upload");
        self.with_retry_when(
            |error| {
                error.is_retryable() || matches!(error, RemoteError::Server { status: 429, .. })
            },
            || {
                body.seek(SeekFrom::Start(0))
                    .map_err(|e| RemoteError::local(format!("cannot rewind pack spool: {e}")))?;
                let resp = send(
                    self.request("POST", &url)
                        .set("Accept", "application/json")
                        .set("Content-Type", CONTENT_TYPE)
                        .set("Content-Length", &len.to_string()),
                    Body::Reader(&mut *body),
                )?;
                read_json(resp)
            },
        )
    }

    /// `POST /push`. Never retried.
    pub fn push(&self, req: &PushRequest) -> Result<PushResponse, RemoteError> {
        self.post_json(&self.sync_url("push"), req, false)
    }

    // ---------------------------------- API routes ----------------------------------

    /// `POST /api/repositories/{repoKey}/handshake`.
    pub fn handshake(&self) -> Result<HandshakeResponse, RemoteError> {
        let url = self.api_url("handshake");
        self.with_retry(true, || {
            let resp = send(
                self.request("POST", &url).set("Accept", "application/json"),
                Body::Empty,
            )?;
            read_json(resp)
        })
    }

    /// `GET /api/repositories/{repoKey}/info`.
    pub fn effective_access(&self) -> Result<Option<EffectiveAccess>, RemoteError> {
        match self.get_json(&self.api_url("path-rules/effective")) {
            Ok(access) => Ok(Some(access)),
            Err(RemoteError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// `GET {server}{path}` (not repository scoped, e.g. `/api/auth/self`). Returns the JSON
    /// body and the `Date` response header.
    pub fn server_get(
        &self,
        path: &str,
    ) -> Result<(serde_json::Value, Option<String>), RemoteError> {
        let url = format!("{}{}", self.base_url, path);
        self.with_retry(true, || {
            let resp = send(
                self.request("GET", &url).set("Accept", "application/json"),
                Body::Empty,
            )?;
            let date = resp.header("Date").map(str::to_string);
            Ok((read_json(resp)?, date))
        })
    }

    /// `GET /api/repositories/{repoKey}/{tail}` as JSON.
    pub fn api_get(&self, tail: &str) -> Result<serde_json::Value, RemoteError> {
        self.get_json(&self.api_url(tail))
    }

    /// `POST /api/repositories/{repoKey}/{tail}` with a JSON body (never retried).
    pub fn api_post(
        &self,
        tail: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, RemoteError> {
        self.post_json(&self.api_url(tail), body, false)
    }

    pub fn repository_info(&self) -> Result<RepositoryInfo, RemoteError> {
        self.get_json(&self.api_url("info"))
    }

    pub fn create_tag(
        &self,
        name: &str,
        commit_id: &str,
        message: Option<&str>,
    ) -> Result<(), RemoteError> {
        let url = self.api_url(&format!("tags/{}", encode_path_segment(name)));
        let _: serde_json::Value = self.post_json(
            &url,
            &serde_json::json!({"commitId": commit_id, "message": message}),
            false,
        )?;
        Ok(())
    }

    pub fn delete_tag(&self, name: &str) -> Result<(), RemoteError> {
        let url = self.api_url(&format!("tags/{}", encode_path_segment(name)));
        send(self.request("DELETE", &url), Body::Empty)?;
        Ok(())
    }

    /// `GET /api/repositories/{repoKey}/releases/latest` (version `"latest"`) or
    /// `/releases/{version}`.
    pub fn release(&self, version: &str) -> Result<ReleaseInfo, RemoteError> {
        let v = version.trim();
        if v.is_empty() {
            return Err(RemoteError::Usage("release version is empty".into()));
        }
        let path = if v.eq_ignore_ascii_case("latest") {
            "releases/latest".to_string()
        } else {
            format!("releases/{}", encode_path_segment(v))
        };
        self.get_json(&self.api_url(&path))
    }
}

/// `GET {server}/api/auth/self` with Basic `username:token` — the call `login` uses to
/// validate a token and learn the user's uid/email.
pub fn auth_self(
    server: &str,
    auth: &BasicAuth,
    cfg: &ClientConfig,
) -> Result<SelfResponse, RemoteError> {
    let base = strip_trailing_slashes(server);
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(RemoteError::Usage(format!(
            "invalid server URL {server:?}: must start with http:// or https://"
        )));
    }
    let agent = build_agent(cfg);
    let url = format!("{base}/api/auth/self");
    let resp = send(
        agent
            .get(&url)
            .set("Authorization", &auth.header)
            .set("Accept", "application/json"),
        Body::Empty,
    )?;
    read_json(resp)
}

// ------------------------------------ plumbing -----------------------------------------

enum Body<'a> {
    Empty,
    Bytes(&'a [u8]),
    Reader(&'a mut dyn Read),
}

fn send(req: ureq::Request, body: Body<'_>) -> Result<ureq::Response, RemoteError> {
    let res = match body {
        Body::Empty => req.call(),
        Body::Bytes(b) => req.send_bytes(b),
        Body::Reader(r) => req.send(r),
    };
    match res {
        Ok(resp) => {
            let status = resp.status();
            if (200..300).contains(&status) {
                Ok(resp)
            } else {
                Err(status_error(status, resp))
            }
        }
        Err(ureq::Error::Status(status, resp)) => Err(status_error(status, resp)),
        Err(ureq::Error::Transport(t)) => Err(RemoteError::Network(t.to_string())),
    }
}

fn read_json<T: DeserializeOwned>(resp: ureq::Response) -> Result<T, RemoteError> {
    let reader = BufReader::new(resp.into_reader().take(MAX_JSON_BODY));
    serde_json::from_reader(reader).map_err(|e| {
        if e.is_io() {
            RemoteError::Network(e.to_string())
        } else {
            RemoteError::Protocol(format!("malformed JSON response: {e}"))
        }
    })
}

fn status_error(status: u16, resp: ureq::Response) -> RemoteError {
    let mut buf = Vec::new();
    let _ = resp
        .into_reader()
        .take(MAX_ERROR_BODY)
        .read_to_end(&mut buf)
        .or_else(|e| {
            if e.kind() == io::ErrorKind::Interrupted {
                Ok(0)
            } else {
                Err(e)
            }
        });
    let body = String::from_utf8_lossy(&buf).into_owned();
    let json: Option<serde_json::Value> = serde_json::from_slice(&buf).ok();
    let field = |k: &str| {
        json.as_ref()
            .and_then(|j| j.get(k))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    // Error body: {"error": code, "message": text, ...}.
    let code = field("error");
    let message = field("message").unwrap_or_default();
    let missing: Vec<String> = json
        .as_ref()
        .and_then(|j| j.get("missing"))
        .and_then(|m| m.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    match (status, code.as_deref()) {
        (409, Some("non_fast_forward")) => RemoteError::NonFastForward {
            current_head: field("currentHead").and_then(|h| CommitId::new(h).ok()),
            local: false,
        },
        (404, Some("object_not_found" | "commit_not_found")) | (422, _) => {
            RemoteError::MissingObjects {
                code: code.unwrap_or_else(|| "unprocessable".into()),
                message,
                missing,
            }
        }
        (401, _) => RemoteError::Unauthorized { message },
        (403, _) => {
            let strings = |v: &serde_json::Value| -> Vec<String> {
                v.as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let mut detail: Vec<String> = Vec::new();
            if let Some(j) = &json {
                if let Some(vs) = j.get("violations").and_then(|v| v.as_array()) {
                    for v in vs {
                        if let Some(r) = v.get("rule").and_then(|r| r.as_str()) {
                            if !detail.iter().any(|d| d == r) {
                                detail.push(r.to_string());
                            }
                        }
                    }
                }
                if let Some(p) = j.get("paths") {
                    detail.extend(strings(p));
                }
            }
            RemoteError::Forbidden {
                message,
                code,
                detail,
            }
        }
        (404, _) => RemoteError::NotFound {
            message: if message.is_empty() { body } else { message },
        },
        _ => RemoteError::Server { status, body },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_segment_encoding() {
        assert_eq!(encode_path_segment("my-repo_1.x~"), "my-repo_1.x~");
        assert_eq!(encode_path_segment("a/b c"), "a%2Fb%20c");
        assert_eq!(encode_path_segment(".."), "%2E%2E");
        assert_eq!(encode_path_segment("1.0.0"), "1.0.0");
    }

    #[test]
    fn basic_auth_header() {
        let a = BasicAuth::new("me@x.io", "tok").unwrap();
        assert_eq!(a.header, "Basic bWVAeC5pbzp0b2s=");
        assert!(!format!("{a:?}").contains("tok"));
        assert!(BasicAuth::new("", "t").is_err());
        assert!(BasicAuth::new("u", " ").is_err());
    }

    #[test]
    fn rejects_bad_base_url() {
        assert!(RemoteClient::new("ftp://x", "r", None, ClientConfig::default()).is_err());
        let c =
            RemoteClient::new("http://h:1/base//", "r k", None, ClientConfig::default()).unwrap();
        assert_eq!(
            c.sync_url("refs"),
            "http://h:1/base/api/repositories/r%20k/sync/refs"
        );
        assert_eq!(
            c.api_url("releases/latest"),
            "http://h:1/base/api/repositories/r%20k/releases/latest"
        );
    }
}
