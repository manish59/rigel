//! API error type with a uniform JSON body.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// Errors returned by handlers. Internal details are logged, never returned.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Malformed or invalid input.
    #[error("{0}")]
    BadRequest(String),
    /// Missing or invalid credentials.
    #[error("authentication required")]
    Unauthorized,
    /// Authenticated but not permitted.
    #[error("{0}")]
    Forbidden(String),
    /// Resource missing (or deliberately hidden).
    #[error("not found")]
    NotFound,
    /// Uniqueness or state conflict.
    #[error("{0}")]
    Conflict(String),
    /// Rate limit exceeded.
    #[error("too many requests")]
    TooManyRequests,
    /// Unexpected failure.
    #[error("internal error")]
    Internal(String),
}

impl AppError {
    /// Shorthand for a 400.
    pub fn bad(msg: impl Into<String>) -> Self {
        AppError::BadRequest(msg.into())
    }
    /// Shorthand for a 403.
    pub fn forbidden(msg: impl Into<String>) -> Self {
        AppError::Forbidden(msg.into())
    }
    fn parts(&self) -> (StatusCode, &'static str) {
        match self {
            AppError::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            AppError::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            AppError::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
            AppError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            AppError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
            AppError::TooManyRequests => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            AppError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        }
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &e {
            if db.is_unique_violation() {
                return AppError::Conflict("already exists".into());
            }
            if db.is_foreign_key_violation() {
                return AppError::BadRequest("referenced resource does not exist".into());
            }
            if db.is_check_violation() {
                return AppError::BadRequest("value rejected by validation".into());
            }
        }
        AppError::Internal(e.to_string())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code) = self.parts();
        if let AppError::Internal(detail) = &self {
            tracing::error!(error = %detail, "internal error");
        }
        let message = self.to_string();
        let mut resp = (
            status,
            Json(json!({ "error": { "code": code, "message": message } })),
        )
            .into_response();
        if matches!(self, AppError::TooManyRequests) {
            resp.headers_mut()
                .insert("retry-after", axum::http::HeaderValue::from_static("60"));
        }
        resp
    }
}

/// Handler result alias.
pub type ApiResult<T> = Result<T, AppError>;
