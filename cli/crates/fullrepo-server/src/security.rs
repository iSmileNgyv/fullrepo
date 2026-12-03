use crate::{
    auth,
    config::Cors,
    error::ApiError,
    mcp::{self, Challenge, InternalUser},
    AppState,
};
use axum::{
    extract::{ConnectInfo, MatchedPath, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::Mutex,
    time::{Duration, Instant},
};
use tower_http::cors::{AllowHeaders, AllowOrigin, CorsLayer};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub struct Security {
    limits: Mutex<HashMap<(String, &'static str), Bucket>>,
    abuse: Mutex<HashMap<String, Traffic>>,
}

#[derive(Default)]
struct Traffic {
    window: Option<Instant>,
    requests: usize,
    failures: usize,
    endpoints: HashMap<String, usize>,
}

struct Bucket {
    start: Instant,
    remaining: u32,
}

impl Security {
    fn allowed(&self, ip: String, action: &'static str, limit: u32, interval: Duration) -> bool {
        let mut limits = self
            .limits
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let instant = Instant::now();
        if limits.len() > 4096 {
            limits.retain(|_, bucket| instant.duration_since(bucket.start) < HOUR);
        }
        let bucket = limits.entry((ip, action)).or_insert(Bucket {
            start: instant,
            remaining: limit,
        });
        if instant.duration_since(bucket.start) >= interval {
            *bucket = Bucket {
                start: instant,
                remaining: limit,
            };
        }
        if bucket.remaining == 0 {
            return false;
        }
        bucket.remaining -= 1;
        true
    }

    fn requests(&self, ip: &str, endpoint: &str) -> Option<usize> {
        let mut entries = self.abuse.lock().unwrap_or_else(|error| error.into_inner());
        let now = Instant::now();
        if entries.len() > 4096 {
            entries.retain(|_, traffic| {
                traffic
                    .window
                    .is_some_and(|time| now.duration_since(time) < HOUR)
            });
        }
        let traffic = entries.entry(ip.to_owned()).or_default();
        if traffic
            .window
            .is_none_or(|time| now.duration_since(time) >= MINUTE)
        {
            *traffic = Traffic {
                window: Some(now),
                ..Traffic::default()
            };
        }
        traffic.requests += 1;
        let count = traffic.endpoints.entry(endpoint.to_owned()).or_default();
        *count += 1;
        (*count == 101 || traffic.requests == 501).then_some(traffic.requests)
    }

    fn failure(&self, ip: &str) -> bool {
        let mut entries = self.abuse.lock().unwrap_or_else(|error| error.into_inner());
        let Some(traffic) = entries.get_mut(ip) else {
            return false;
        };
        traffic.failures += 1;
        traffic.failures == 20
    }
}

pub fn cors(config: &Cors) -> anyhow::Result<CorsLayer> {
    let origins: Vec<HeaderValue> = config
        .allowed_origins
        .split(',')
        .map(|value| value.trim().parse())
        .collect::<Result<_, _>>()?;
    let methods: Vec<Method> = config
        .allowed_methods
        .split(',')
        .map(|value| value.trim().parse())
        .collect::<Result<_, _>>()?;
    let exposed: Vec<HeaderName> = config
        .exposed_headers
        .split(',')
        .map(|value| value.trim().parse())
        .collect::<Result<_, _>>()?;
    let allowed = if config.allowed_headers == "*" {
        AllowHeaders::mirror_request()
    } else {
        AllowHeaders::list(
            config
                .allowed_headers
                .split(',')
                .map(|value| value.trim().parse())
                .collect::<Result<Vec<HeaderName>, _>>()?,
        )
    };
    Ok(CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods(methods)
        .allow_headers(allowed)
        .expose_headers(exposed)
        .allow_credentials(config.allow_credentials)
        .max_age(Duration::from_secs(config.max_age)))
}

fn client_ip(request: &Request) -> String {
    for name in ["x-forwarded-for", "x-real-ip"] {
        if let Some(ip) = request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .filter(|value| value.parse::<std::net::IpAddr>().is_ok())
        {
            return ip.to_owned();
        }
    }
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|address| address.ip().to_string())
        .unwrap_or_else(|| "unknown".into())
}

pub async fn authenticate(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    if request.uri().path() == "/mcp" && matches!(*request.method(), Method::GET | Method::DELETE) {
        return next.run(request).await;
    }
    if let Some(user) = request.extensions().get::<InternalUser>() {
        let user = user.user().clone();
        request.extensions_mut().insert(user);
    } else if request.method() != Method::OPTIONS {
        let config = &state.config.fullrepo;
        let is_mcp = request.uri().path() == "/mcp";
        let (audience, scope) = if is_mcp {
            (
                config.mcp.audience.as_str(),
                Some(config.mcp.required_scope.as_str()),
            )
        } else {
            (config.auth.audience.as_str(), None)
        };
        match auth::authenticate(&state, request.headers(), request.method(), audience, scope).await
        {
            Ok(user) => {
                request.extensions_mut().insert(user);
            }
            Err(error) => {
                let insufficient_scope = error.code() == "insufficient_scope";
                let mut response = error.into_response();
                if is_mcp && (insufficient_scope || response.status() == StatusCode::UNAUTHORIZED) {
                    let challenge = if insufficient_scope {
                        Challenge::InsufficientScope
                    } else if request.headers().contains_key(header::AUTHORIZATION) {
                        Challenge::InvalidToken
                    } else {
                        Challenge::MissingToken
                    };
                    response
                        .headers_mut()
                        .insert(header::WWW_AUTHENTICATE, mcp::challenge(&state, challenge));
                }
                return response;
            }
        }
    }
    next.run(request).await
}

pub async fn task_scope(request: Request, next: Next) -> Response {
    if request
        .extensions()
        .get::<auth::User>()
        .is_some_and(|user| user.task_repository_id.is_some())
    {
        let route = request
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str);
        let scoped = route.is_some_and(|path| {
            path == "/api/repositories/{key}" || path.starts_with("/api/repositories/{key}/")
        });
        let identity = matches!(
            route,
            Some("/api/auth/self" | "/api/me/access" | "/mcp" | "/api/automation-runs")
        ) || (route == Some("/api/auth/tokens") && request.method() == Method::POST);
        if !scoped && !identity {
            return ApiError::forbidden("Task token is scoped to a repository").into_response();
        }
    }
    next.run(request).await
}

/// Per-IP limit for the browser login endpoints.
pub async fn throttle(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if matches!(request.uri().path(), "/auth/login" | "/auth/callback")
        && !state.security.allowed(
            client_ip(&request),
            "login",
            state.config.fullrepo.rate_limits.login,
            MINUTE,
        )
    {
        return ApiError::new(
            429,
            "rate_limit_exceeded",
            "Too many requests. Please try again later.",
        )
        .into_response();
    }
    next.run(request).await
}

pub async fn request(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if request.extensions().get::<InternalUser>().is_some() {
        return next.run(request).await;
    }
    let path = request.uri().path().to_owned();
    {
        let ip = client_ip(&request);
        let endpoint = request
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str)
            .unwrap_or("unmatched");
        if let Some(count) = state.security.requests(&ip, endpoint) {
            audit(
                &state,
                &ip,
                "SUSPICIOUS_ACTIVITY",
                "WARN",
                "Suspicious API usage pattern detected",
                serde_json::json!({"ip":ip,"requestCount":count}),
            )
            .await;
        }
        let cors = &state.config.fullrepo.cors;
        let mut response = if invalid_cors(&request, cors, &crate::web_auth::public_origin(&state))
        {
            ApiError::new(403, "cors_rejected", "Origin not allowed").into_response()
        } else if path == "/mcp" && mcp::protocol(request.headers()).is_none() {
            mcp::unsupported_version()
        } else {
            next.run(request).await
        };
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS
            && (path.starts_with("/api/auth/") || path.starts_with("/auth/"))
        {
            audit(
                &state,
                &ip,
                "RATE_LIMIT_EXCEEDED",
                "WARN",
                "Rate limit exceeded",
                serde_json::json!({"endpoint":path}),
            )
            .await;
        }
        if status == StatusCode::UNAUTHORIZED && state.security.failure(&ip) {
            audit(
                &state,
                &ip,
                "SUSPICIOUS_ACTIVITY",
                "CRITICAL",
                "Excessive authentication failures detected",
                serde_json::json!({"identifier":ip,"operationType":"authentication"}),
            )
            .await;
        }
        if response
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            && response
                .headers()
                .contains_key(header::ACCESS_CONTROL_EXPOSE_HEADERS)
        {
            let names = cors
                .exposed_headers
                .split(',')
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(", ");
            if let Ok(names) = HeaderValue::from_str(&names) {
                response
                    .headers_mut()
                    .insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, names);
            }
        }
        headers(response.headers_mut());
        response
    }
}

fn invalid_cors(request: &Request, config: &Cors, public_origin: &str) -> bool {
    let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    if public_origin == origin {
        return false;
    }
    if !config
        .allowed_origins
        .split(',')
        .map(str::trim)
        .any(|allowed| allowed == origin)
    {
        return true;
    }
    let method = request
        .headers()
        .get(header::ACCESS_CONTROL_REQUEST_METHOD)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_else(|| request.method().as_str());
    !config
        .allowed_methods
        .split(',')
        .map(str::trim)
        .any(|allowed| allowed == method)
}

async fn audit(
    state: &AppState,
    ip: &str,
    event: &str,
    severity: &str,
    description: &str,
    details: serde_json::Value,
) {
    let result = sqlx::query("INSERT INTO fullrepo_audit_logs (action,description,event_type,metadata,severity,success,timestamp,ip_address)
        VALUES ($1,$2,$1,$3,$4,true,now(),$5)")
        .bind(event).bind(description).bind(details.to_string()).bind(severity).bind(ip).execute(&state.pool).await;
    if let Err(error) = result {
        tracing::warn!(%error, "failed to store security audit event");
    }
}

fn headers(headers: &mut HeaderMap) {
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("content-security-policy", "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'"),
        ("referrer-policy", "strict-origin-when-cross-origin"),
        ("permissions-policy", "geolocation=(), microphone=(), camera=(), payment=(), usb=(), magnetometer=(), gyroscope=(), accelerometer=()"),
        ("cache-control", "no-store, no-cache, must-revalidate, private"),
        ("pragma", "no-cache"),
    ] {
        headers.entry(HeaderName::from_static(name)).or_insert(HeaderValue::from_static(value));
    }
}
