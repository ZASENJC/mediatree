//! Failures on the wire, and conversions from the libraries' error types.

use std::io::ErrorKind;

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use mt_store::queries::QueryError;
use rusqlite::ErrorCode as SqliteCode;
use serde::Serialize;
use storage_api::ErrorCode;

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
    let code = condition(&error).unwrap_or(ErrorCode::Sqlite);
    StoragedError::new(code, error.to_string())
}

/// The state of the file or the disk that made any statement fail, if that was the reason.
pub(crate) fn condition(error: &rusqlite::Error) -> Option<ErrorCode> {
    match error.sqlite_error_code()? {
        SqliteCode::DatabaseCorrupt | SqliteCode::NotADatabase => Some(ErrorCode::DatabaseDamaged),
        SqliteCode::DiskFull => Some(ErrorCode::DiskFull),
        _ => None,
    }
}

/// A failed shared query.
pub fn query_error(error: QueryError) -> StoragedError {
    StoragedError::sqlite(error)
}

/// A filesystem failure.
pub fn io_error(error: std::io::Error) -> StoragedError {
    let code = match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => ErrorCode::DiskFull,
        _ => ErrorCode::Io,
    };
    StoragedError::new(code, error.to_string())
}
