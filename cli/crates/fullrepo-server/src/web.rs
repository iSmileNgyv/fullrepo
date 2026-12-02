//! Static web UI: serves `fullrepo.web.dir` and falls back to `index.html` (SPA routing).
use crate::{error::ApiError, AppState};
use axum::{
    extract::{Request, State},
    http::Method,
    response::{IntoResponse, Response},
};
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

/// Paths owned by the backend; they never fall back to the SPA.
fn is_backend(path: &str) -> bool {
    ["/api", "/auth", "/healthz"].iter().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

pub async fn fallback(State(state): State<AppState>, request: Request) -> Response {
    let dir = match &state.config.fullrepo.web.dir {
        Some(dir)
            if matches!(*request.method(), Method::GET | Method::HEAD)
                && !is_backend(request.uri().path()) =>
        {
            dir
        }
        _ => return ApiError::new(404, "NOT_FOUND", "Route not found").into_response(),
    };
    let files = ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")));
    match files.oneshot(request).await {
        Ok(response) => response.into_response(),
        Err(never) => match never {},
    }
}
