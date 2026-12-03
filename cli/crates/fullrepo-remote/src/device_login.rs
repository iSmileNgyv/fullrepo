//! `fr login` / `fr logout`: OAuth 2.0 Device Authorization Grant (RFC 8628) against the realm's
//! public `fullrepo-cli` client, then a personal access token (PAT) is minted with the short-lived
//! Keycloak access token and stored in the usual credential store. Every later command keeps
//! using the PAT over HTTP Basic, so nothing else in the CLI deals with token renewal.

use crate::client::{auth_self, BasicAuth, ClientConfig};
use crate::credentials::{login, normalize_server_url, CredentialStore, LoginOutcome, Secret};
use crate::error::RemoteError;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Read;
use std::time::{Duration, Instant};

const MAX_BODY: u64 = 1 << 20;
const DEVICE_GRANT_URN: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// `GET /api/auth/config`: what a client needs to talk to the identity provider.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthConfig {
    pub issuer: String,
    pub cli_client_id: String,
    #[serde(default)]
    pub scopes: Option<String>,
    pub token_endpoint: String,
    pub device_authorization_endpoint: String,
}

/// The device authorization response the user has to act on.
#[derive(Debug, Clone, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    #[serde(default = "default_expires")]
    pub expires_in: u64,
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_expires() -> u64 {
    600
}
fn default_interval() -> u64 {
    5
}

fn agent(cfg: &ClientConfig) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(cfg.connect_timeout)
        .timeout_read(cfg.io_timeout)
        .timeout_write(cfg.io_timeout)
        .redirects(0)
        .user_agent(&cfg.user_agent)
        .try_proxy_from_env(true)
        .build()
}

/// Status plus parsed JSON body (`Null` when the body is not JSON).
fn finish(result: Result<ureq::Response, ureq::Error>) -> Result<(u16, Value), RemoteError> {
    let response = match result {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(error)) => return Err(RemoteError::Network(error.to_string())),
    };
    let status = response.status();
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_BODY)
        .read_to_end(&mut body)
        .map_err(|error| RemoteError::Network(error.to_string()))?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

fn api_error(status: u16, body: &Value) -> RemoteError {
    let message = body["message"].as_str().unwrap_or_default().to_owned();
    match status {
        401 => RemoteError::Unauthorized { message },
        403 => RemoteError::Forbidden {
            message,
            code: None,
            detail: Vec::new(),
        },
        404 => RemoteError::NotFound { message },
        _ => RemoteError::Server {
            status,
            body: body.to_string(),
        },
    }
}

pub fn fetch_config(server: &str, cfg: &ClientConfig) -> Result<AuthConfig, RemoteError> {
    let (status, body) = finish(
        agent(cfg)
            .get(&format!("{server}/api/auth/config"))
            .set("Accept", "application/json")
            .call(),
    )?;
    if status != 200 {
        return Err(api_error(status, &body));
    }
    serde_json::from_value(body)
        .map_err(|error| RemoteError::Protocol(format!("malformed auth config: {error}")))
}

pub fn start_device_flow(auth: &AuthConfig, cfg: &ClientConfig) -> Result<DeviceCode, RemoteError> {
    let scope = auth.scopes.as_deref().unwrap_or("openid profile email");
    let (status, body) = finish(
        agent(cfg)
            .post(&auth.device_authorization_endpoint)
            .send_form(&[("client_id", auth.cli_client_id.as_str()), ("scope", scope)]),
    )?;
    if status != 200 {
        return Err(RemoteError::Usage(format!(
            "the identity provider refused the device login ({status}): {}",
            body["error_description"]
                .as_str()
                .or(body["error"].as_str())
                .unwrap_or("no details")
        )));
    }
    serde_json::from_value(body)
        .map_err(|error| RemoteError::Protocol(format!("malformed device response: {error}")))
}

/// Polls the token endpoint until the user approves (returns the access token), denies, or the
/// code expires. `sleep` is injectable so tests do not wait.
pub fn poll_for_token(
    auth: &AuthConfig,
    code: &DeviceCode,
    cfg: &ClientConfig,
    sleep: &dyn Fn(Duration),
) -> Result<String, RemoteError> {
    let deadline = Instant::now() + Duration::from_secs(code.expires_in);
    let mut interval = code.interval;
    let agent = agent(cfg);
    loop {
        sleep(Duration::from_secs(interval));
        let (status, body) = finish(agent.post(&auth.token_endpoint).send_form(&[
            ("grant_type", DEVICE_GRANT_URN),
            ("device_code", code.device_code.as_str()),
            ("client_id", auth.cli_client_id.as_str()),
        ]))?;
        if status == 200 {
            return body["access_token"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| RemoteError::Protocol("token response has no access_token".into()));
        }
        match body["error"].as_str() {
            Some("authorization_pending") => {}
            Some("slow_down") => interval += 5,
            Some("access_denied") => return Err(RemoteError::Usage("login was denied".into())),
            Some("expired_token") => {
                return Err(RemoteError::Usage(
                    "the login code expired; run the command again".into(),
                ))
            }
            other => {
                return Err(RemoteError::Usage(format!(
                    "device login failed ({status}): {}",
                    other.unwrap_or("unknown error")
                )))
            }
        }
        if Instant::now() >= deadline {
            return Err(RemoteError::Usage(
                "the login code expired; run the command again".into(),
            ));
        }
    }
}

/// `POST /api/auth/tokens` with the Keycloak access token; returns the raw PAT.
pub fn mint_pat(
    server: &str,
    access_token: &str,
    name: &str,
    cfg: &ClientConfig,
) -> Result<String, RemoteError> {
    let (status, body) = finish(
        agent(cfg)
            .post(&format!("{server}/api/auth/tokens"))
            .set("Authorization", &format!("Bearer {access_token}"))
            .set("Content-Type", "application/json")
            .send_string(&json!({"tokenName": name}).to_string()),
    )?;
    if status != 200 {
        return Err(api_error(status, &body));
    }
    body["rawToken"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| RemoteError::Protocol("token response has no rawToken".into()))
}

fn bearer_email(
    server: &str,
    access_token: &str,
    cfg: &ClientConfig,
) -> Result<String, RemoteError> {
    let (status, body) = finish(
        agent(cfg)
            .get(&format!("{server}/api/auth/self"))
            .set("Authorization", &format!("Bearer {access_token}"))
            .call(),
    )?;
    if status != 200 {
        return Err(api_error(status, &body));
    }
    body["email"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| RemoteError::Protocol("self response has no email".into()))
}

/// Full interactive login. `prompt` shows the verification URL and user code (and may open a
/// browser); `sleep` waits between polls.
pub fn device_login(
    store: &CredentialStore,
    server: &str,
    token_name: &str,
    cfg: &ClientConfig,
    prompt: &mut dyn FnMut(&DeviceCode),
    sleep: &dyn Fn(Duration),
) -> Result<LoginOutcome, RemoteError> {
    let server = normalize_server_url(server).map_err(|e| RemoteError::Usage(e.to_string()))?;
    let auth = fetch_config(&server, cfg)?;
    let code = start_device_flow(&auth, cfg)?;
    prompt(&code);
    let access = poll_for_token(&auth, &code, cfg, sleep)?;
    let email = bearer_email(&server, &access, cfg)?;
    let pat = mint_pat(&server, &access, token_name, cfg)?;
    login(store, &server, &email, &Secret::new(pat), cfg)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogoutOutcome {
    /// A stored credential existed and was removed locally.
    pub removed: bool,
    /// The PAT was revoked on the server.
    pub revoked: bool,
}

/// `fr logout`: revoke the stored PAT on the server (best effort) and forget it locally.
pub fn logout(
    store: &CredentialStore,
    server: &str,
    cfg: &ClientConfig,
) -> Result<LogoutOutcome, RemoteError> {
    let server = normalize_server_url(server).map_err(|e| RemoteError::Usage(e.to_string()))?;
    let Some(credential) = store
        .lookup(&server)
        .map_err(|e| RemoteError::local(e.to_string()))?
    else {
        return Ok(LogoutOutcome {
            removed: false,
            revoked: false,
        });
    };
    let mut revoked = false;
    if let Ok(auth) = BasicAuth::from_credential(&credential) {
        if let Ok(me) = auth_self(&server, &auth, cfg) {
            if let Some(id) = me.token_id {
                let result = agent(cfg)
                    .delete(&format!("{server}/api/auth/tokens/{id}"))
                    .set("Authorization", &auth.header)
                    .call();
                revoked = matches!(finish(result), Ok((204 | 200, _)));
            }
        }
    }
    let removed = store
        .remove(&server)
        .map_err(|e| RemoteError::local(e.to_string()))?;
    Ok(LogoutOutcome { removed, revoked })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{CredentialPaths, EnvOverride, MemoryBackend};
    use std::sync::{Arc, Mutex};

    fn store(dir: &std::path::Path) -> CredentialStore {
        CredentialStore::new(
            CredentialPaths::for_home(dir),
            Box::<MemoryBackend>::default(),
            EnvOverride::default(),
        )
    }

    fn config_body(base: &str) -> Value {
        json!({"issuer":format!("{base}/realms/iso"),"cliClientId":"fullrepo-cli",
            "scopes":"openid profile email",
            "tokenEndpoint":format!("{base}/token"),
            "deviceAuthorizationEndpoint":format!("{base}/device")})
    }

    #[test]
    fn device_flow_mints_and_stores_a_pat_then_logout_revokes_it() {
        // One server plays both Keycloak and FullRepo (different paths).
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr().to_ip().unwrap());
        type Log = Arc<Mutex<Vec<(String, String, String, String)>>>;
        let log: Log = Arc::default();
        let polls = Arc::new(Mutex::new(0));
        let (l, p, b) = (log.clone(), polls.clone(), base.clone());
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let auth = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Authorization"))
                    .map(|h| h.value.to_string())
                    .unwrap_or_default();
                let method = request.method().as_str().to_owned();
                let path = request.url().to_owned();
                l.lock()
                    .unwrap()
                    .push((method.clone(), path.clone(), auth.clone(), body));
                let (status, reply) = match (method.as_str(), path.as_str()) {
                    ("GET", "/api/auth/config") => (200, config_body(&b)),
                    ("POST", "/device") => (
                        200,
                        json!({"device_code":"dc","user_code":"ABCD-EFGH",
                            "verification_uri":format!("{b}/activate"),
                            "verification_uri_complete":format!("{b}/activate?user_code=ABCD-EFGH"),
                            "expires_in":600,"interval":0}),
                    ),
                    ("POST", "/token") => {
                        let mut n = p.lock().unwrap();
                        *n += 1;
                        match *n {
                            1 => (400, json!({"error":"authorization_pending"})),
                            2 => (400, json!({"error":"slow_down"})),
                            _ => (200, json!({"access_token":"kc-access"})),
                        }
                    }
                    ("GET", "/api/auth/self") if auth == "Bearer kc-access" => {
                        (200, json!({"email":"dev@example.org","userUid":"sub-1"}))
                    }
                    ("GET", "/api/auth/self") if auth.starts_with("Basic ") => (
                        200,
                        json!({"email":"dev@example.org","userUid":"sub-1","tokenId":42}),
                    ),
                    ("POST", "/api/auth/tokens") if auth == "Bearer kc-access" => {
                        (200, json!({"id":42,"rawToken":"fr_minted_secret"}))
                    }
                    ("DELETE", "/api/auth/tokens/42") if auth.starts_with("Basic ") => {
                        (204, json!(null))
                    }
                    _ => (404, json!({"error":"nope"})),
                };
                let text = if status == 204 {
                    String::new()
                } else {
                    reply.to_string()
                };
                let _ = request
                    .respond(tiny_http::Response::from_string(text).with_status_code(status));
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let cfg = ClientConfig::default();
        let mut shown = None;
        let slept = Arc::new(Mutex::new(Vec::new()));
        let s = slept.clone();
        let outcome = device_login(
            &store,
            &base,
            "fr-cli@test",
            &cfg,
            &mut |code| shown = Some(code.clone()),
            &move |d| s.lock().unwrap().push(d),
        )
        .unwrap();
        let shown = shown.unwrap();
        assert_eq!(shown.user_code, "ABCD-EFGH");
        assert!(shown
            .verification_uri_complete
            .unwrap()
            .contains("user_code="));
        assert_eq!(outcome.credential.email, "dev@example.org");
        assert_eq!(outcome.credential.token.expose(), "fr_minted_secret");
        // pending, slow_down (+5s), then approved
        let waits = slept.lock().unwrap().clone();
        assert_eq!(waits.len(), 3);
        assert_eq!(waits[2], Duration::from_secs(5));
        let stored = store.lookup(&base).unwrap().unwrap();
        assert_eq!(stored.token.expose(), "fr_minted_secret");
        let requests = log.lock().unwrap().clone();
        let device = requests.iter().find(|r| r.1 == "/device").unwrap();
        assert!(device.3.contains("client_id=fullrepo-cli"));
        let token = requests.iter().find(|r| r.1 == "/token").unwrap();
        assert!(token
            .3
            .contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"));
        assert!(token.3.contains("device_code=dc"));

        let out = logout(&store, &base, &cfg).unwrap();
        assert_eq!(
            out,
            LogoutOutcome {
                removed: true,
                revoked: true
            }
        );
        assert!(store.lookup(&base).unwrap().is_none());
        assert!(log
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.0 == "DELETE" && r.1 == "/api/auth/tokens/42"));
        // logging out again is a no-op
        assert_eq!(
            logout(&store, &base, &cfg).unwrap(),
            LogoutOutcome {
                removed: false,
                revoked: false
            }
        );
    }

    #[test]
    fn denied_and_expired_codes_are_reported() {
        for (error, expected) in [("access_denied", "denied"), ("expired_token", "expired")] {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let base = format!("http://{}", server.server_addr().to_ip().unwrap());
            std::thread::spawn(move || {
                for request in server.incoming_requests() {
                    let _ = request.respond(
                        tiny_http::Response::from_string(json!({"error":error}).to_string())
                            .with_status_code(400),
                    );
                }
            });
            let auth = AuthConfig {
                issuer: base.clone(),
                cli_client_id: "fullrepo-cli".into(),
                scopes: None,
                token_endpoint: format!("{base}/token"),
                device_authorization_endpoint: format!("{base}/device"),
            };
            let code = DeviceCode {
                device_code: "dc".into(),
                user_code: "X".into(),
                verification_uri: base.clone(),
                verification_uri_complete: None,
                expires_in: 600,
                interval: 0,
            };
            let err = poll_for_token(&auth, &code, &ClientConfig::default(), &|_| {}).unwrap_err();
            assert!(err.to_string().contains(expected), "{err}");
        }
    }
}
