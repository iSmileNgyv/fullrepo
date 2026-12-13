//! OpenID Connect client for the shared Keycloak realm: JWT validation against the realm's JWKS
//! and the token-endpoint calls used by the web login (authorization code, refresh).
//!
//! Keycloak identifies the caller and supplies the MCP access scope. FullRepo handles roles and
//! repository permissions locally.

use crate::{
    auth::unauthorized,
    config,
    error::{ApiError, Result},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Claims FullRepo reads from Keycloak tokens (access, ID and logout tokens).
#[derive(Debug, Deserialize)]
pub struct Claims {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub email_verified: Option<Value>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub preferred_username: Option<String>,
    #[serde(default)]
    pub sid: Option<String>,
    #[serde(default)]
    pub nonce: Option<String>,
    #[serde(default)]
    pub typ: Option<String>,
    #[serde(default)]
    pub events: Option<Value>,
    #[serde(default)]
    pub scope: Option<Value>,
    #[serde(default)]
    pub azp: Option<String>,
    /// Expiry (seconds since the epoch); validated by `validate_access`.
    #[serde(default)]
    pub exp: Option<i64>,
}

/// Who the token says the caller is.
#[derive(Debug, Clone)]
pub struct Identity {
    pub sub: String,
    pub email: String,
    pub email_verified: bool,
    pub name: Option<String>,
    pub sid: Option<String>,
}

impl Claims {
    pub fn identity(&self) -> Result<Identity> {
        let email = self
            .email
            .as_deref()
            .map(|email| email.trim().to_lowercase())
            .filter(|email| !email.is_empty())
            .ok_or_else(|| {
                ApiError::new(
                    401,
                    "email_required",
                    "Token has no email claim; the client must request the email scope",
                )
            })?;
        if email.encode_utf16().count() > 255
            || email.split_once('@').is_none_or(|(local, domain)| {
                local.is_empty()
                    || domain.is_empty()
                    || domain.contains('@')
                    || email
                        .chars()
                        .any(|ch| ch.is_whitespace() || ch.is_control())
            })
        {
            return Err(ApiError::new(
                401,
                "email_invalid",
                "Token email is invalid",
            ));
        }
        let verified = match &self.email_verified {
            Some(Value::Bool(value)) => *value,
            Some(Value::String(value)) => value.eq_ignore_ascii_case("true"),
            _ => false,
        };
        let name = self
            .name
            .as_deref()
            .or(self.preferred_username.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| name.chars().take(255).collect());
        Ok(Identity {
            sub: self.sub.clone(),
            email,
            email_verified: verified,
            name,
            sid: self.sid.clone(),
        })
    }
}

/// Tokens returned by the token endpoint.
#[derive(Debug, Deserialize)]
pub struct TokenSet {
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: i64,
    #[serde(default)]
    pub refresh_expires_in: i64,
}

#[derive(Debug)]
pub enum TokenError {
    /// The IdP refused the grant (expired/revoked code or refresh token, bad client).
    Rejected(String),
    /// The IdP could not be reached or failed.
    Unavailable(String),
}

pub struct Oidc {
    config: config::Auth,
    keys: RwLock<HashMap<String, Arc<DecodingKey>>>,
    fetched: tokio::sync::Mutex<Option<Instant>>,
    agent: ureq::Agent,
}

impl Oidc {
    pub fn new(config: config::Auth) -> Self {
        Self {
            config,
            keys: RwLock::default(),
            fetched: tokio::sync::Mutex::new(None),
            agent: ureq::AgentBuilder::new()
                .timeout(HTTP_TIMEOUT)
                .redirects(0)
                .build(),
        }
    }

    /// Browser-facing endpoint (`auth`, `token`, `logout`, `certs`, `auth/device`).
    pub fn public_endpoint(&self, name: &str) -> String {
        format!(
            "{}/protocol/openid-connect/{name}",
            self.config.issuer.trim_end_matches('/')
        )
    }

    fn internal_endpoint(&self, name: &str) -> String {
        let base = if self.config.internal_issuer.trim().is_empty() {
            &self.config.issuer
        } else {
            &self.config.internal_issuer
        };
        format!(
            "{}/protocol/openid-connect/{name}",
            base.trim_end_matches('/')
        )
    }

    /// Validates signature (RS256 only), `iss`, `aud`, `exp` and `nbf` and returns the claims.
    pub async fn validate(&self, token: &str, audience: &str) -> Result<Claims> {
        self.validate_with(token, audience, true).await
    }

    pub async fn validate_with(
        &self,
        token: &str,
        audience: &str,
        require_exp: bool,
    ) -> Result<Claims> {
        self.validate_token(
            token,
            audience,
            require_exp,
            audience == self.config.audience,
        )
        .await
    }

    pub async fn validate_access(&self, token: &str, audience: &str) -> Result<Claims> {
        self.validate_token(token, audience, true, true).await
    }

    async fn validate_token(
        &self,
        token: &str,
        audience: &str,
        require_exp: bool,
        access_token: bool,
    ) -> Result<Claims> {
        let header = decode_header(token).map_err(|_| unauthorized())?;
        if header.alg != Algorithm::RS256 {
            return Err(unauthorized());
        }
        let kid = header.kid.ok_or_else(unauthorized)?;
        let key = self.key(&kid).await?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.leeway = self.config.leeway_seconds;
        validation.validate_nbf = true;
        validation.set_issuer(&[self.config.issuer.trim_end_matches('/')]);
        validation.set_audience(&[audience]);
        let required: &[&str] = if require_exp {
            &["exp", "iss", "aud", "sub"]
        } else {
            &["iss", "aud", "sub"]
        };
        validation.set_required_spec_claims(required);
        let claims = decode::<Claims>(token, &key, &validation)
            .map_err(|error| {
                tracing::debug!(%error, "token rejected");
                unauthorized()
            })?
            .claims;
        // ID and logout tokens are never API credentials, whatever their audience says.
        if access_token && claims.typ.as_deref().is_some_and(|typ| typ != "Bearer") {
            return Err(unauthorized());
        }
        Ok(claims)
    }

    async fn key(&self, kid: &str) -> Result<Arc<DecodingKey>> {
        if let Some(key) = self.cached(kid) {
            return Ok(key);
        }
        self.refetch(kid).await?;
        self.cached(kid).ok_or_else(unauthorized)
    }

    fn cached(&self, kid: &str) -> Option<Arc<DecodingKey>> {
        self.keys
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(kid)
            .cloned()
    }

    /// Loads the JWKS once for an unknown `kid`; unknown kids cannot trigger more than one
    /// refetch per cooldown, so garbage tokens cannot be used to hammer the IdP.
    async fn refetch(&self, kid: &str) -> Result<()> {
        let mut last = self.fetched.lock().await;
        if self.cached(kid).is_some() {
            return Ok(());
        }
        let cooldown = Duration::from_secs(self.config.jwks_refetch_cooldown_seconds);
        let empty = self
            .keys
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty();
        if !empty && last.is_some_and(|at| at.elapsed() < cooldown) {
            return Ok(());
        }
        *last = Some(Instant::now());
        let url = self.internal_endpoint("certs");
        let agent = self.agent.clone();
        let document: Value = tokio::task::spawn_blocking(move || {
            agent
                .get(&url)
                .set("Accept", "application/json")
                .call()
                .map_err(|error| error.to_string())?
                .into_json::<Value>()
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(ApiError::internal)?
        .map_err(|error| {
            tracing::warn!(%error, "could not fetch the JWKS");
            idp_unavailable()
        })?;
        let mut keys = HashMap::new();
        for jwk in document["keys"].as_array().into_iter().flatten() {
            let usable = jwk["kty"] == "RSA"
                && jwk["use"].as_str().is_none_or(|usage| usage == "sig")
                && jwk["alg"].as_str().is_none_or(|alg| alg == "RS256");
            let (Some(id), Some(n), Some(e)) =
                (jwk["kid"].as_str(), jwk["n"].as_str(), jwk["e"].as_str())
            else {
                continue;
            };
            if !usable {
                continue;
            }
            if let Ok(key) = DecodingKey::from_rsa_components(n, e) {
                keys.insert(id.to_owned(), Arc::new(key));
            }
        }
        *self.keys.write().unwrap_or_else(|error| error.into_inner()) = keys;
        Ok(())
    }

    /// Authorization-code exchange for the web client (PKCE).
    pub async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> std::result::Result<TokenSet, TokenError> {
        self.token_request(vec![
            ("grant_type", "authorization_code".into()),
            ("code", code.into()),
            ("code_verifier", verifier.into()),
            ("redirect_uri", redirect_uri.into()),
        ])
        .await
    }

    pub async fn refresh(&self, refresh_token: &str) -> std::result::Result<TokenSet, TokenError> {
        self.token_request(vec![
            ("grant_type", "refresh_token".into()),
            ("refresh_token", refresh_token.into()),
        ])
        .await
    }

    async fn token_request(
        &self,
        mut form: Vec<(&'static str, String)>,
    ) -> std::result::Result<TokenSet, TokenError> {
        form.push(("client_id", self.config.web_client_id.clone()));
        if !self.config.web_client_secret.is_empty() {
            form.push(("client_secret", self.config.web_client_secret.clone()));
        }
        let url = self.internal_endpoint("token");
        let agent = self.agent.clone();
        tokio::task::spawn_blocking(move || {
            let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
            match agent.post(&url).send_form(&pairs) {
                Ok(response) => response
                    .into_json::<TokenSet>()
                    .map_err(|error| TokenError::Unavailable(error.to_string())),
                Err(ureq::Error::Status(status, response)) => {
                    let body: Value = response.into_json().unwrap_or(Value::Null);
                    let message = idp_error_message(&body);
                    if (400..500).contains(&status) {
                        Err(TokenError::Rejected(message))
                    } else {
                        Err(TokenError::Unavailable(format!("HTTP {status}: {message}")))
                    }
                }
                Err(error) => Err(TokenError::Unavailable(error.to_string())),
            }
        })
        .await
        .map_err(|error| TokenError::Unavailable(error.to_string()))?
    }
}

/// The identity provider's error, safe to log and return: the OAuth `error` code only when it is
/// a plain code, and `error_description` with secret-shaped text redacted and cut to 200 chars.
fn idp_error_message(body: &Value) -> String {
    let code = body["error"]
        .as_str()
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 64
                && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
        .unwrap_or("rejected");
    match body["error_description"].as_str() {
        Some(description) => {
            // Long opaque words (JWTs, refresh tokens, codes) are dropped as well as the
            // built-in secret patterns.
            let description: String = crate::rules::redact_secrets(description)
                .split_whitespace()
                .map(|word| if word.len() >= 32 { "[REDACTED]" } else { word })
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect();
            format!("{code}: {description}")
        }
        None => code.to_owned(),
    }
}

pub fn idp_unavailable() -> ApiError {
    ApiError::new(
        503,
        "identity_provider_unavailable",
        "The identity provider is not reachable",
    )
}

/// PKCE `S256` code challenge for a verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[cfg(test)]
mod idp_error_tests {
    use super::idp_error_message;
    use serde_json::json;

    #[test]
    fn idp_errors_are_reduced_to_a_code_and_a_redacted_description() {
        assert_eq!(
            idp_error_message(&json!({"error":"invalid_grant"})),
            "invalid_grant"
        );
        assert_eq!(
            idp_error_message(&json!({"error":"bad\ncode secret"})),
            "rejected"
        );
        let token = format!("eyJhbGciOiJSUzI1NiJ9.{}.sig", "a".repeat(40));
        let message = idp_error_message(&json!({
            "error":"invalid_grant","error_description":format!("refresh {token}\n{}", "x".repeat(500))}));
        assert!(!message.contains(&token), "{message}");
        assert!(!message.contains('\n'));
        assert!(message.len() < 300);
    }
}
