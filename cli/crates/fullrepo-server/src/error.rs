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

tokio::task_local! {
    pub static REQUEST_PATH: String;
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    extra: Option<Value>,
}

impl ApiError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code,
            message: message.into(),
            extra: None,
        }
    }

    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(400, "INVALID_ARGUMENT", message)
    }

    pub fn missing_query(name: &str) -> Self {
        Self::bad(format!(
            "Required request parameter '{name}' is not present"
        ))
    }

    pub fn validation(field: &str, message: &str) -> Self {
        Self::new(
            400,
            "VALIDATION_ERROR",
            format!("Validation failed: {field}: {message}"),
        )
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(403, "PERMISSION_DENIED", message)
    }

    pub fn repository(key: &str) -> Self {
        Self::new(
            404,
            "REPOSITORY_NOT_FOUND",
            format!("Repository not found: {key}"),
        )
    }

    pub fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(%error, "request failed");
        Self::new(500, "INTERNAL_ERROR", "Internal server error")
    }

    pub fn into_pr_error(self) -> Self {
        if self.code == "BRANCH_OPERATION_FAILED" {
            return Self::bad(self.message);
        }
        self
    }

    pub fn code(&self) -> &'static str {
        self.code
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
        Self::internal(error)
    }
}

impl From<std::io::Error> for ApiError {
    fn from(error: std::io::Error) -> Self {
        Self::internal(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let path = REQUEST_PATH.try_with(Clone::clone).unwrap_or_default();
        let v2 = path.starts_with("/api/v2/");
        let (status, code) = if v2 && self.code == "TOKEN_PERMISSION_REQUIRED" {
            (StatusCode::FORBIDDEN, "permission_denied")
        } else {
            (self.status, self.code)
        };
        let payload = if path.starts_with("/api/v2/")
            && !matches!(self.code, "UNAUTHORIZED" | "SECURITY_VIOLATION")
        {
            let mut payload = json!({"error": code.to_ascii_lowercase(), "message": self.message});
            if let (Some(dest), Some(Value::Object(extra))) = (payload.as_object_mut(), self.extra)
            {
                dest.extend(extra);
            }
            payload
        } else {
            let mut payload = json!({"success":false,"errorCode":self.code,"message":self.message,
                "path":path,"timestamp":chrono::Utc::now()});
            if let (Some(dest), Some(Value::Object(extra))) = (payload.as_object_mut(), self.extra)
            {
                dest.extend(extra);
            }
            payload
        };
        (status, Json(payload)).into_response()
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
                if REQUEST_PATH
                    .try_with(|path| path.starts_with("/api/v2/"))
                    .unwrap_or(false)
                {
                    ApiError::new(400, "invalid_request", "Invalid request body")
                } else if matches!(error, JsonRejection::MissingJsonContentType(_)) && !missing_body
                {
                    ApiError::new(415, "UNSUPPORTED_MEDIA_TYPE", error.body_text())
                } else if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    ApiError::new(413, "PAYLOAD_TOO_LARGE", error.body_text())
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
