use crate::local;
use axum::{
    body::Bytes,
    extract::{FromRequest, Request},
    http::StatusCode,
    response::Response,
};

/// Read the request body as JSON.
///
/// An **empty** body is an error, not an empty object: each auth route declares
/// `data: dict` with no default (`routers/auth.py:18`, `:29`; `main.py:407`), so FastAPI
/// answers `422` with `{"type": "missing", "loc": ["body"], "msg": "Field required"}` when the
/// body is absent. Returning an empty object instead would turn that 422 into a `401` from the
/// credential comparison - a different status for the same request, which the B8 matrix
/// catches on all fourteen `/api/auth/login` rows.
pub(super) async fn read_json(request: Request) -> Result<serde_json::Value, JsonBodyError> {
    // The Bytes extractor applies Axum's 2 MiB default (or the router's explicit limit)
    // while frames arrive. A proxy request never goes through this extractor.
    let bytes = Bytes::from_request(request, &()).await.map_err(|err| {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            JsonBodyError::TooLarge
        } else {
            JsonBodyError::Missing
        }
    })?;
    if bytes.is_empty() {
        return Err(JsonBodyError::Missing);
    }
    serde_json::from_slice(&bytes).map_err(|_| JsonBodyError::Invalid)
}

/// Why a JSON body could not be used. Missing and invalid JSON retain the frozen 422 envelopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JsonBodyError {
    TooLarge,
    /// No body at all: `type: "missing"`, `loc: ["body"]`.
    Missing,
    /// A body that is not JSON: `type: "json_invalid"`, `loc: ["body", <n>]`.
    Invalid,
}

/// `422 {"detail": [{"type": ..., "loc": ..., "msg": ..., "input": ...}]}`.
///
/// The two shapes FastAPI produces for a missing versus an unparseable body, verbatim: a client
/// that omits the body gets `missing` / `Field required`, and one that sends garbage gets
/// `json_invalid` / `JSON decode error`. The frontend distinguishes them in its error toast, so
/// the `type` is not cosmetic.
pub(super) fn validation_error(error: JsonBodyError) -> Response {
    let body = match error {
        JsonBodyError::TooLarge => {
            return local::json_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                &serde_json::json!({"detail":"Payload Too Large"}),
            )
        }
        JsonBodyError::Missing => serde_json::json!({
            "detail": [{
                "type": "missing",
                "loc": ["body"],
                "msg": "Field required",
                "input": null,
            }],
        }),
        JsonBodyError::Invalid => serde_json::json!({
            "detail": [{
                "type": "json_invalid",
                "loc": ["body", 0],
                "msg": "JSON decode error",
                "input": {},
            }],
        }),
    };
    local::json_response(StatusCode::UNPROCESSABLE_ENTITY, &body)
}
