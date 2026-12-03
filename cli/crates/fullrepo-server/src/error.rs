use axum::{
    body::HttpBody,
    extract::{rejection::JsonRejection, FromRequest, FromRequestParts, Query, Request},
    http::{header, request::Parts, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

pub type Result<T> = std::result::Result<T, ApiError>;

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    extra: Option<Value>,
    query_cancelled: bool,
}

impl ApiError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code,
            message: message.into(),
            extra: None,
            query_cancelled: false,
        }
    }

    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(400, "invalid_request", message)
    }

    pub fn missing_query(name: &str) -> Self {
        Self::bad(format!(
            "Required request parameter '{name}' is not present"
        ))
    }

    pub fn validation(field: &str, message: &str) -> Self {
        Self::new(400, "invalid_request", format!("{field}: {message}"))
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(403, "permission_denied", message)
    }

    pub fn repository(key: &str) -> Self {
        Self::new(
            404,
            "repository_not_found",
            format!("Repository not found: {key}"),
        )
    }

    pub fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(%error, "request failed");
        Self::new(500, "internal_error", "Internal server error")
    }

    pub fn into_pr_error(self) -> Self {
        if self.code == "branch_operation_failed" {
            return Self::bad(self.message);
        }
        self
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn query_cancelled(&self) -> bool {
        self.query_cancelled
    }

    pub fn extra(&self) -> Option<&Value> {
        self.extra.as_ref()
    }

    pub fn with_extra(mut self, extra: Value) -> Self {
        self.extra = Some(extra);
        self
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        if error
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref()
            == Some("57014")
        {
            let mut error = Self::new(500, "internal_error", "Internal server error");
            error.query_cancelled = true;
            return error;
        }
        Self::internal(error)
    }
}

impl From<std::io::Error> for ApiError {
    fn from(error: std::io::Error) -> Self {
        Self::internal(error)
    }
}

#[derive(Clone)]
pub struct ErrorMetadata {
    pub code: &'static str,
    pub denied_paths: Vec<String>,
    pub rules: Vec<String>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut payload = json!({"error": self.code, "message": self.message});
        if let (Some(dest), Some(Value::Object(extra))) = (payload.as_object_mut(), self.extra) {
            dest.extend(extra);
        }
        let denied_paths = if self.code == "path_forbidden" {
            payload
                .get("paths")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(20)
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        let rules = if self.code == "rule_violation" {
            let mut rules: Vec<String> = payload
                .get("violations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|violation| violation.get("rule")?.as_str())
                .map(str::to_owned)
                .collect();
            rules.dedup();
            rules
        } else {
            Vec::new()
        };
        let mut response = (self.status, Json(payload)).into_response();
        response.extensions_mut().insert(ErrorMetadata {
            code: self.code,
            denied_paths,
            rules,
        });
        response
    }
}

pub struct Input<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Input<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self> {
        let missing_body = !request.headers().contains_key(header::CONTENT_TYPE)
            && request.body().size_hint().exact() == Some(0);
        Json::from_request(request, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|error: JsonRejection| {
                if matches!(error, JsonRejection::MissingJsonContentType(_)) && !missing_body {
                    ApiError::new(415, "unsupported_media_type", error.body_text())
                } else if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    ApiError::new(413, "payload_too_large", error.body_text())
                } else {
                    ApiError::bad(error.body_text())
                }
            })
    }
}

pub struct Params<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for Params<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        Query::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|error| ApiError::bad(error.body_text()))
    }
}
