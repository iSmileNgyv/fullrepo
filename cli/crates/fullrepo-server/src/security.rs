use crate::{
    auth,
    config::Cors,
    error::{ApiError, REQUEST_PATH},
    AppState,
};
use axum::{
    extract::{ConnectInfo, MatchedPath, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use regex::Regex;
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::Mutex,
    time::{Duration, Instant},
};
use tower_http::cors::{AllowHeaders, AllowOrigin, CorsLayer};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

pub struct Security {
    path: Regex,
    sql: Regex,
    xss: Regex,
    shell: Regex,
    static_resource: Regex,
    limits: Mutex<HashMap<(String, &'static str), Bucket>>,
    abuse: Mutex<HashMap<String, Traffic>>,
    forbidden_path: Regex,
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
    pub fn new() -> Result<Self, regex::Error> {
        Ok(Self {
            path: Regex::new(
                r"\.\.[/\\]|[/\\]etc[/\\]passwd|[/\\]windows[/\\]system32|(?i:\.\.%2f|%2e%2e%2f)",
            )?,
            sql: Regex::new(
                r#"(?i)union.*select|or\s+['"]?1['"]?\s*=\s*['"]?1|drop\s+(table|database)|insert\s+into|delete\s+from|update\s+\w+\s+set|exec\s*\(|;\s*(drop|delete|update|insert)|--|#|/\*"#,
            )?,
            xss: Regex::new(
                r"(?i)<script|javascript:|on(load|error|click|mouse|focus)\s*=|<iframe|<object|<embed|eval\s*\(|expression\s*\(",
            )?,
            shell: Regex::new(r"(?i)[;&|`$]|(cat|ls|wget|curl|nc|bash|sh|cmd|powershell)\s")?,
            static_resource: Regex::new(r"(css|js|png|jpg|jpeg|gif|ico|woff|woff2|ttf)$")?,
            limits: Mutex::default(),
            abuse: Mutex::default(),
            forbidden_path: Regex::new(r"(?i)%5c|%00|%25|%3b|[;\\]")?,
        })
    }

    fn rejects_path(&self, path: &str, route: &str, method: &Method) -> bool {
        fn encoded_slash(segment: &str) -> bool {
            segment
                .as_bytes()
                .windows(3)
                .any(|bytes| bytes.eq_ignore_ascii_case(b"%2f"))
        }

        if self.forbidden_path.is_match(path) {
            return true;
        }
        if !encoded_slash(path) {
            return false;
        }

        // Clients may percent-encode branch names. Only allow encoded separators within
        // ref parameters on routes that validate them as names and query the database.
        let name_route = matches!(
            (method, route),
            (
                &Method::DELETE,
                "/api/repositories/{key}/branches/{*branch}"
            ) | (
                &Method::POST | &Method::DELETE,
                "/api/repositories/{key}/tags/{*name}"
            ) | (
                &Method::GET,
                "/api/repositories/{key}/commits/{id}"
                    | "/api/repositories/{key}/commits/{id}/diff"
            )
        );
        let repo = path
            .strip_prefix("/api/repositories/")
            .and_then(|remainder| remainder.split_once('/'))
            .map(|(repo, _)| repo);
        !name_route || repo.is_none_or(encoded_slash)
    }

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

    fn suspicious(&self, request: &Request) -> Option<&'static str> {
        if self.static_resource.is_match(request.uri().path()) {
            return None;
        }
        if let Some(query) = request.uri().query() {
            if request
                .uri()
                .path_and_query()
                .is_some_and(|value| self.path.is_match(value.as_str()))
            {
                return Some("PATH_TRAVERSAL");
            }
            for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
                if self.sql.is_match(&key) || self.xss.is_match(&key) || self.shell.is_match(&key) {
                    return Some("MALICIOUS_PARAM");
                }
                if self.sql.is_match(&value) {
                    return Some("SQL_INJECTION");
                }
                if self.xss.is_match(&value) {
                    return Some("XSS_ATTACK");
                }
                if self.shell.is_match(&value) {
                    return Some("COMMAND_INJECTION");
                }
            }
        }
        request
            .headers()
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .filter(|value| self.xss.is_match(value) || self.sql.is_match(value))
            .map(|_| "MALICIOUS_HEADER")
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
    let limits = &state.config.fullrepo.rate_limits;
    let limited = match request.uri().path() {
        "/api/auth/login" => Some(("login", limits.login, MINUTE)),
        "/api/auth/register" => Some(("register", limits.register, HOUR)),
        "/api/auth/refresh" => Some(("refresh", limits.refresh, MINUTE)),
        _ => None,
    };
    if let Some((action, limit, interval)) = limited.filter(|_| request.method() == Method::POST) {
        if !state
            .security
            .allowed(client_ip(&request), action, limit, interval)
        {
            return ApiError::new(
                429,
                "RATE_LIMIT_EXCEEDED",
                "Too many requests. Please try again later.",
            )
            .into_response();
        }
    } else if request.method() != Method::OPTIONS {
        match auth::authenticate(&state, request.headers()).await {
            Ok(user) => {
                request.extensions_mut().insert(user);
            }
            Err(error) => return error.into_response(),
        }
    }
    next.run(request).await
}

pub async fn request(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    REQUEST_PATH.scope(path.clone(), async move {
        let ip = client_ip(&request);
        let endpoint = request.extensions().get::<MatchedPath>().map(MatchedPath::as_str).unwrap_or("unmatched");
        if let Some(count) = state.security.requests(&ip,endpoint) {
            audit(&state,&ip,"SUSPICIOUS_ACTIVITY","WARN","Suspicious API usage pattern detected",
                serde_json::json!({"ip":ip,"requestCount":count})).await;
        }
        let cors = &state.config.fullrepo.cors;
        let mut response = if state.security.rejects_path(&path, endpoint, request.method()) {
            (StatusCode::BAD_REQUEST,[(header::CONTENT_TYPE,"text/html;charset=utf-8")],
                "<!doctype html><html><title>HTTP Status 400 – Bad Request</title><body><h1>HTTP Status 400 – Bad Request</h1></body></html>").into_response()
        } else if let Some(attack) = state.security.suspicious(&request) {
            audit(&state,&ip,"SUSPICIOUS_ACTIVITY","CRITICAL",&format!("{attack} - URI: {path}"),
                serde_json::json!({"attackType":attack,"uri":path})).await;
            ApiError::new(403, "SECURITY_VIOLATION", "Request blocked by security policy").into_response()
        } else if invalid_cors(&request,cors) {
            (StatusCode::FORBIDDEN,"Invalid CORS request").into_response()
        } else {
            next.run(request).await
        };
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS && path.starts_with("/api/auth/") {
            audit(&state,&ip,"RATE_LIMIT_EXCEEDED","WARN","Rate limit exceeded",
                serde_json::json!({"endpoint":path})).await;
        }
        if status == StatusCode::UNAUTHORIZED && state.security.failure(&ip) {
            audit(&state,&ip,"SUSPICIOUS_ACTIVITY","CRITICAL","Excessive authentication failures detected",
                serde_json::json!({"identifier":ip,"operationType":"authentication"})).await;
        }
        if response.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN) && response.headers().contains_key(header::ACCESS_CONTROL_EXPOSE_HEADERS) {
            let names = cors.exposed_headers.split(',').map(str::trim).collect::<Vec<_>>().join(", ");
            if let Ok(names) = HeaderValue::from_str(&names) {
                response.headers_mut().insert(header::ACCESS_CONTROL_EXPOSE_HEADERS,names);
            }
        }
        headers(response.headers_mut());
        response
    }).await
}

fn invalid_cors(request: &Request, config: &Cors) -> bool {
    let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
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
    let result = sqlx::query("INSERT INTO audit_logs (action,description,event_type,metadata,severity,success,timestamp,ip_address)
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
        ("x-xss-protection", "1; mode=block"),
        ("content-security-policy", "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'"),
        ("referrer-policy", "strict-origin-when-cross-origin"),
        ("permissions-policy", "geolocation=(), microphone=(), camera=(), payment=(), usb=(), magnetometer=(), gyroscope=(), accelerometer=()"),
        ("cache-control", "no-store, no-cache, must-revalidate, private"),
        ("pragma", "no-cache"),
    ] {
        headers.entry(HeaderName::from_static(name)).or_insert(HeaderValue::from_static(value));
    }
}
