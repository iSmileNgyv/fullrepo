//! A fake Keycloak for tests: serves a JWKS for the shared test RSA key, signs tokens with it and
//! implements just enough of the token endpoint (authorization code with PKCE, refresh) for the
//! web-login tests. No network beyond loopback.
#![allow(dead_code)]

use axum::{
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Form, Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{encode, EncodingKey, Header};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

pub const KEY_PEM: &str = include_str!("../../../../../contract-tests/fixtures/test-rsa.pem");
const JWKS: &str = include_str!(
    "../../../../../contract-tests/fixtures/idp/realms/iso/protocol/openid-connect/certs"
);
pub const KID: &str = "test-key-1";
pub const AUDIENCE: &str = "fullrepo-api";
pub const WEB_CLIENT: &str = "fullrepo-web";

/// Token contents; start from [`Spec::new`] and override.
#[derive(Clone)]
pub struct Spec {
    pub sub: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub name: Option<String>,
    pub aud: Vec<String>,
    pub scope: Option<String>,
    pub azp: Option<String>,
    pub issuer: Option<String>,
    pub exp_in: i64,
    pub nbf_in: Option<i64>,
    pub kid: String,
    pub sid: Option<String>,
    pub nonce: Option<String>,
    pub typ: &'static str,
    pub events: bool,
}

impl Spec {
    pub fn new(sub: &str, email: &str) -> Self {
        Self {
            sub: sub.into(),
            email: Some(email.into()),
            email_verified: true,
            name: Some("Test User".into()),
            aud: vec![AUDIENCE.into()],
            scope: None,
            azp: None,
            issuer: None,
            exp_in: 3600,
            nbf_in: None,
            kid: KID.into(),
            sid: None,
            nonce: None,
            typ: "Bearer",
            events: false,
        }
    }
}

pub fn mint(issuer: &str, spec: &Spec) -> String {
    let now = chrono::Utc::now().timestamp();
    let mut claims = json!({
        "iss": spec.issuer.clone().unwrap_or_else(|| issuer.to_owned()),
        "sub": spec.sub,
        "aud": spec.aud,
        "iat": now,
        "exp": now + spec.exp_in,
        "typ": spec.typ,
        "email_verified": spec.email_verified,
        "jti": uuid::Uuid::new_v4().to_string(),
    });
    if let Some(email) = &spec.email {
        claims["email"] = json!(email);
    }
    if let Some(scope) = &spec.scope {
        claims["scope"] = json!(scope);
    }
    if let Some(azp) = &spec.azp {
        claims["azp"] = json!(azp);
    }
    if let Some(name) = &spec.name {
        claims["name"] = json!(name);
    }
    if let Some(nbf) = spec.nbf_in {
        claims["nbf"] = json!(now + nbf);
    }
    if let Some(sid) = &spec.sid {
        claims["sid"] = json!(sid);
    }
    if let Some(nonce) = &spec.nonce {
        claims["nonce"] = json!(nonce);
    }
    if spec.events {
        claims["events"] = json!({"http://schemas.openid.net/event/backchannel-logout": {}});
    }
    let mut header = Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some(spec.kid.clone());
    encode(
        &header,
        &claims,
        &EncodingKey::from_rsa_pem(KEY_PEM.as_bytes()).unwrap(),
    )
    .unwrap()
}

/// A verified-email access token for `email`, with a stable `sub` derived from it.
pub fn bearer(issuer: &str, email: &str) -> String {
    mint(issuer, &Spec::new(&format!("sub-{email}"), email))
}

#[derive(Default)]
struct Inner {
    jwks: Mutex<String>,
    /// code -> (PKCE challenge, id-token spec)
    codes: Mutex<HashMap<String, (String, Spec)>>,
    /// refresh token -> id-token spec
    refresh: Mutex<HashMap<String, Spec>>,
    jwks_hits: AtomicUsize,
    token_hits: AtomicUsize,
    access_ttl: Mutex<i64>,
    issuer: Mutex<String>,
}

/// Cheap clonable view of the fake IdP, usable from blocking test threads.
#[derive(Clone)]
pub struct IdpHandle {
    pub issuer: String,
    inner: Arc<Inner>,
}

pub struct Idp {
    handle: IdpHandle,
    task: tokio::task::JoinHandle<()>,
}

impl std::ops::Deref for Idp {
    type Target = IdpHandle;
    fn deref(&self) -> &IdpHandle {
        &self.handle
    }
}

impl Idp {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}/realms/iso", listener.local_addr().unwrap());
        let inner = Arc::new(Inner {
            jwks: Mutex::new(JWKS.to_owned()),
            access_ttl: Mutex::new(300),
            issuer: Mutex::new(issuer.clone()),
            ..Inner::default()
        });
        let app = Router::new()
            .route("/realms/iso/protocol/openid-connect/certs", get(certs))
            .route("/realms/iso/protocol/openid-connect/token", post(token))
            .with_state(inner.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            handle: IdpHandle { issuer, inner },
            task,
        }
    }

    pub fn handle(&self) -> IdpHandle {
        self.handle.clone()
    }

    pub fn stop(self) {
        self.task.abort();
    }
}

impl IdpHandle {
    pub fn token(&self, spec: &Spec) -> String {
        mint(&self.issuer, spec)
    }

    /// Replaces the published JWKS (key rotation).
    pub fn set_jwks(&self, jwks: &Value) {
        *self.inner.jwks.lock().unwrap() = jwks.to_string();
    }

    pub fn jwks_hits(&self) -> usize {
        self.inner.jwks_hits.load(Ordering::Relaxed)
    }

    pub fn token_hits(&self) -> usize {
        self.inner.token_hits.load(Ordering::Relaxed)
    }

    /// Lifetime of access tokens handed out by the fake token endpoint.
    pub fn set_access_ttl(&self, seconds: i64) {
        *self.inner.access_ttl.lock().unwrap() = seconds;
    }

    /// Registers an authorization code the token endpoint will accept once, with the PKCE
    /// challenge the login redirect carried.
    pub fn register_code(&self, code: &str, challenge: &str, spec: Spec) {
        self.inner
            .codes
            .lock()
            .unwrap()
            .insert(code.into(), (challenge.into(), spec));
    }

    /// Makes every refresh token invalid (the user logged out at the IdP).
    pub fn revoke_refresh_tokens(&self) {
        self.inner.refresh.lock().unwrap().clear();
    }
}

async fn certs(State(inner): State<Arc<Inner>>) -> ([(&'static str, &'static str); 1], String) {
    inner.jwks_hits.fetch_add(1, Ordering::Relaxed);
    (
        [("content-type", "application/json")],
        inner.jwks.lock().unwrap().clone(),
    )
}

fn response(inner: &Inner, spec: &Spec) -> Json<Value> {
    let issuer = inner.issuer.lock().unwrap().clone();
    let refresh = format!("refresh-{}", uuid::Uuid::new_v4().simple());
    inner
        .refresh
        .lock()
        .unwrap()
        .insert(refresh.clone(), spec.clone());
    let mut id_spec = spec.clone();
    id_spec.aud = vec![WEB_CLIENT.into()];
    id_spec.typ = "ID";
    let mut access_spec = spec.clone();
    access_spec.nonce = None;
    Json(json!({
        "access_token": mint(&issuer, &access_spec),
        "id_token": mint(&issuer, &id_spec),
        "refresh_token": refresh,
        "expires_in": *inner.access_ttl.lock().unwrap(),
        "refresh_expires_in": 1800,
        "token_type": "Bearer",
    }))
}

async fn token(
    State(inner): State<Arc<Inner>>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    inner.token_hits.fetch_add(1, Ordering::Relaxed);
    let bad = |message: &str| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid_grant","error_description":message})),
        )
    };
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let code = form.get("code").ok_or_else(|| bad("no code"))?;
            let (challenge, spec) = inner
                .codes
                .lock()
                .unwrap()
                .remove(code)
                .ok_or_else(|| bad("unknown code"))?;
            let verifier = form
                .get("code_verifier")
                .ok_or_else(|| bad("no verifier"))?;
            if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge {
                return Err(bad("PKCE verification failed"));
            }
            Ok(response(&inner, &spec))
        }
        Some("refresh_token") => {
            let refresh = form.get("refresh_token").ok_or_else(|| bad("no token"))?;
            let spec = inner
                .refresh
                .lock()
                .unwrap()
                .remove(refresh)
                .ok_or_else(|| bad("Token is not active"))?;
            Ok(response(&inner, &spec))
        }
        _ => Err(bad("unsupported grant")),
    }
}
