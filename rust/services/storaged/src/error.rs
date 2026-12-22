//! Failures on the wire, and conversions from the libraries' error types.

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use mt_store::queries::QueryError;
use serde::Serialize;

pub use storage_api::StoragedError;

/// A failed request.
#[derive(Debug, Clone)]
pub struct ApiFailure(pub StoragedError);

impl From<StoragedError> for ApiFailure {
    fn from(error: StoragedError) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiFailure {
    fn into_response(self) -> Response {
        /// `detail` repeats the message under the key every internal interface uses.
        #[derive(Serialize)]
        struct Body<'a> {
            detail: &'a str,
            #[serde(flatten)]
            error: &'a StoragedError,
        }
        let status =
            StatusCode::from_u16(self.0.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = Body {
            detail: &self.0.message,
            error: &self.0,
        };
        let no_store = [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))];
        (status, no_store, Json(body)).into_response()
    }
}

/// A SQLite failure.
pub fn sqlite_error(error: rusqlite::Error) -> StoragedError {
    StoragedError::sqlite(error)
}

/// A failed shared query.
pub fn query_error(error: QueryError) -> StoragedError {
    StoragedError::sqlite(error)
}

/// A filesystem failure.
pub fn io_error(error: std::io::Error) -> StoragedError {
    StoragedError::io(error)
}
