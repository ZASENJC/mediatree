//! What a handler returns when the request cannot be served.
//!
//! Five shapes exist in the frozen backend; four of them appear in the A6 corpus,
//! and this type is the module's whole error vocabulary:
//!
//! | shape | status | body | where |
//! |---|---|---|---|
//! | validation | 422 | `{"detail":[{"type","loc","msg","input"}]}` | a `Query`/path parameter pydantic cannot coerce |
//! | invalid JSON | 422 | `{"detail":[{"type":"json_invalid",…,"input":{},"ctx":{"error":…}}]}` | a body that is not JSON at all |
//! | plain text | 400/404 | `{"detail":"<python text>"}` | `HTTPException(status_code=…, detail=…)` |
//! | bare | 400 | `{"detail":"Bad Request"}` | `HTTPException(status_code=400)` with no detail |
//! | server | 500 | `{"detail":"Internal Server Error"}` | an unhandled exception (03 §1.1 forbids the stack) |
//! | unavailable | 503 | `{"detail":"存储服务暂不可用","code":"storage_unavailable"}` | storaged is down (02 §4) |
//!
//! The 503 row is the only one Python never emitted: `02 §4`'s degradation table
//! adds it for the split-process architecture, and it is what a write route answers
//! when storaged cannot be reached (`crate::write::write_failure`).
//!
//! Keeping them in one enum is what makes "a handler cannot answer a status the
//! contract does not list" checkable by reading this file: there is no constructor
//! for an arbitrary status plus an arbitrary body, and the 503 has a named
//! constructor ([`Failure::storage_unavailable`]) rather than a free status.
//!
//! [`Failure::InvalidJson`] is separate from [`Failure::Validation`] only because
//! `contracts`' `ValidationError` (C2) models the members the A6 corpus pinned —
//! `type`, `loc`, `msg`, `input` — and a `json_invalid` entry additionally carries
//! `ctx.error`. Rather than invent an extra member on the shared type, the extra
//! field lives here and is rendered only for this variant.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use contracts::error::{messages, ErrorEnvelope, ValidationError};
use serde_json::Value as JsonValue;

use crate::http;

/// A handler failure, already reduced to what the client may see.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// `500 {"detail":"Internal Server Error"}`.
    Internal,
    /// `503 {"detail":"存储服务暂不可用","code":"storage_unavailable"}` (02 §4).
    Unavailable,
    /// A status with a `{"detail":"<text>"}` body.
    Text {
        /// HTTP status.
        status: StatusCode,
        /// The exact Python detail string.
        detail: String,
    },
    /// `422 {"detail":[…]}` with pydantic's four members per entry.
    Validation(Vec<ValidationError>),
    /// `422` for a body that is not valid JSON: pydantic's `json_invalid` entry,
    /// which also carries `ctx.error`.
    InvalidJson {
        /// Byte offset into the body, as CPython's decoder reports it.
        position: usize,
        /// CPython's decoder message (`Expecting value`, `Extra data`, …).
        error: String,
    },
}

impl Failure {
    /// The frozen 500.
    #[must_use]
    pub fn internal() -> Self {
        Failure::Internal
    }

    /// `503 {"detail":"存储服务暂不可用","code":"storage_unavailable"}` (02 §4).
    ///
    /// The degradation row for "storaged is down". It is the only non-500 a write
    /// route may answer when the *server* is at fault, and the difference matters to
    /// the frontend: a 503 means retry, a 500 means the request was wrong.
    #[must_use]
    pub fn storage_unavailable() -> Self {
        Failure::Unavailable
    }

    /// `HTTPException(status_code, detail)` for a text detail.
    #[must_use]
    pub fn text(status: u16, detail: impl Into<String>) -> Self {
        Failure::Text {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            detail: detail.into(),
        }
    }

    /// `HTTPException(status_code=400)` with no detail: FastAPI's default text.
    #[must_use]
    pub fn bad_request() -> Self {
        Failure::text(400, messages::BAD_REQUEST)
    }

    /// `404 {"detail":"Movie not found"}` (`main.py:318`).
    #[must_use]
    pub fn movie_not_found() -> Self {
        Failure::text(404, "Movie not found")
    }

    /// A 422 carrying pydantic's entries, in the order they were found.
    #[must_use]
    pub fn validation(errors: Vec<ValidationError>) -> Self {
        Failure::Validation(errors)
    }

    /// `422` `missing` / `Field required` for an absent body (`{"loc":["body"]}`).
    #[must_use]
    pub fn missing_body() -> Self {
        Failure::validation(vec![ValidationError {
            kind: "missing".to_owned(),
            loc: vec!["body".to_owned()],
            msg: "Field required".to_owned(),
            input: JsonValue::Null,
        }])
    }

    /// `422` `json_invalid` / `JSON decode error` with `ctx.error`.
    #[must_use]
    pub fn invalid_json(position: usize, error: impl Into<String>) -> Self {
        Failure::InvalidJson {
            position,
            error: error.into(),
        }
    }

    /// The status this failure answers with.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        match self {
            Failure::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            Failure::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            Failure::Text { status, .. } => *status,
            Failure::Validation(_) | Failure::InvalidJson { .. } => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
        }
    }

    /// The envelope, so a test can assert on the parsed body instead of bytes.
    #[must_use]
    pub fn envelope(&self) -> ErrorEnvelope {
        match self {
            Failure::Internal => ErrorEnvelope::internal_server_error(),
            Failure::Unavailable => ErrorEnvelope::storage_unavailable(),
            Failure::Text { detail, .. } => ErrorEnvelope::text(detail.clone()),
            Failure::Validation(errors) => ErrorEnvelope::validation(errors.clone()),
            // `ctx.error` is not a member of `contracts::error::ValidationError`
            // (C2 pinned the A6 four), so the entry here carries the four members
            // and `http::failure_response` appends `ctx` while rendering.
            Failure::InvalidJson { position, .. } => {
                ErrorEnvelope::validation(vec![ValidationError {
                    kind: "json_invalid".to_owned(),
                    loc: vec!["body".to_owned(), position.to_string()],
                    msg: "JSON decode error".to_owned(),
                    input: JsonValue::Object(serde_json::Map::new()),
                }])
            }
        }
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        http::failure_response(&self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_match_the_contract() {
        assert_eq!(
            Failure::internal().status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(Failure::bad_request().status(), StatusCode::BAD_REQUEST);
        assert_eq!(Failure::movie_not_found().status(), StatusCode::NOT_FOUND);
        assert_eq!(
            Failure::validation(Vec::new()).status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            Failure::invalid_json(1, "Expecting value").status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[test]
    fn movie_not_found_text_is_pythons() {
        let envelope = Failure::movie_not_found().envelope();
        assert_eq!(
            http::compact_error(&envelope),
            "{\"detail\":\"Movie not found\"}"
        );
    }

    #[test]
    fn bare_400_is_bad_request() {
        assert_eq!(
            http::compact_error(&Failure::bad_request().envelope()),
            "{\"detail\":\"Bad Request\"}"
        );
    }

    #[test]
    fn internal_carries_no_diagnostic() {
        let text = http::compact_error(&Failure::internal().envelope());
        assert_eq!(text, "{\"detail\":\"Internal Server Error\"}");
    }

    #[test]
    fn missing_body_entry() {
        let envelope = Failure::missing_body().envelope();
        assert_eq!(
            http::compact_error(&envelope),
            "{\"detail\":[{\"type\":\"missing\",\"loc\":[\"body\"],\"msg\":\"Field required\",\
             \"input\":null}]}"
        );
    }
}
