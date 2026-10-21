//! The error type storaged puts on the wire, and its HTTP mapping.
//!
//! `storage-api` owns the *codes* ([`storage_api::ErrorCode`], with the status
//! mapping that 03-contracts.md §4.1 fixes: a stale fence is `409`). This module
//! owns the *transport*: turning a [`StoragedError`] into an axum response with
//! the internal envelope `{"code", "message", "hint"}`.
//!
//! The envelope is deliberately not FastAPI's `{"detail": …}`. Storaged has no
//! external route (`02-architecture.md` §2.1), so the only reader is another
//! MediaTree process, and the internal shape can afford to be more specific than
//! the compatibility envelope the modules owe the frontend. The one place the two
//! must agree is the degradation text, which lives in
//! [`storage_api::ErrorCode::as_unavailable_detail`].

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use storage_api::StoragedError as ApiError;

pub use storage_api::StoragedError;

/// The body storaged returns for a failure.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ErrorBody {
    /// The machine-readable code (`stale_fence`, `archive_too_large`, …).
    pub code: &'static str,
    /// English diagnostic detail.
    pub message: String,
    /// Optional remediation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl From<ApiError> for ErrorBody {
    fn from(error: ApiError) -> Self {
        ErrorBody {
            code: error.code.as_str(),
            message: error.message,
            hint: error.hint,
        }
    }
}

/// A failure that carries an HTTP status.
///
/// A newtype rather than a bare `ApiError` so `IntoResponse` is not implemented
/// on a foreign type (it lives in `storage-api`, which must stay free of axum).
#[derive(Debug, Clone)]
pub struct ApiFailure(pub ApiError);

impl ApiFailure {
    /// The status this failure maps to.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        StatusCode::from_u16(self.0.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// The inner error.
    #[must_use]
    pub fn inner(&self) -> &ApiError {
        &self.0
    }
}

impl From<ApiError> for ApiFailure {
    fn from(error: ApiError) -> Self {
        ApiFailure(error)
    }
}

impl IntoResponse for ApiFailure {
    fn into_response(self) -> Response {
        let status = self.status();
        let body = ErrorBody::from(self.0);
        let mut response = (status, Json(body)).into_response();
        // A `409` must not be cached by anything in between; the internal
        // transport has no cache today, and this keeps a future one honest.
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        response
    }
}

/// The result type every handler uses.
pub type ApiResult<T> = Result<T, ApiFailure>;

/// Wraps a fallible body so `?` works inside handlers.
pub fn api_result<T>(result: Result<T, ApiError>) -> ApiResult<T> {
    result.map_err(ApiFailure)
}

/// Converts a rusqlite failure, preserving its message.
pub fn sqlite_error(error: rusqlite::Error) -> ApiError {
    ApiError::sqlite(error)
}

/// Converts an IO failure, preserving its message.
pub fn io_error(error: std::io::Error) -> ApiError {
    ApiError::io(error)
}
