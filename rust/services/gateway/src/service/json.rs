//! Read a JSON object body and refuse anything else the way FastAPI does for `data: dict`.

use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, Request};
use axum::http::{header, request::Parts, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use super::json_error;
use crate::local;

/// How long one of the gateway's own small bodies may take. Most of these routes answer
/// strangers, so this limit covers the whole body.
const BODY_LIMIT: Duration = Duration::from_secs(10);

/// The body as an object, or the error response.
pub(super) async fn read_object(parts: &Parts, body: Body) -> Result<Value, Box<Response>> {
    // The extractor stops at axum's 2 MiB default while frames arrive.
    let mut request = Request::new(body);
    *request.extensions_mut() = parts.extensions.clone();
    let read = tokio::time::timeout(BODY_LIMIT, Bytes::from_request(request, &())).await;
    let read = read.map_err(|_| Box::new(local::request_timeout()))?;
    let bytes = read.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            let detail = json!({ "detail": "Payload Too Large" });
            Box::new(local::json_response(StatusCode::PAYLOAD_TOO_LARGE, &detail))
        } else {
            unreadable()
        }
    })?;
    if bytes.is_empty() {
        return Err(missing());
    }
    let content_type = parts.headers.get(header::CONTENT_TYPE);
    if content_type.is_some_and(|value| !is_json(value.as_bytes())) {
        return Err(not_an_object(&String::from_utf8_lossy(&bytes).into()));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| unreadable())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    match serde_json::from_str(text) {
        Ok(Value::Null) => Err(missing()),
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(value) => Err(not_an_object(&value)),
        Err(_) => Err(
            json_error::locate(text).map_or_else(unreadable, |(position, message)| {
                invalid(json!({
                    "type": "json_invalid",
                    "loc": ["body", position],
                    "msg": "JSON decode error",
                    "input": {},
                    "ctx": { "error": message },
                }))
            }),
        ),
    }
}

/// `application/json` or `application/*+json`. An empty value counts as absent.
fn is_json(content_type: &[u8]) -> bool {
    let essence = content_type.split(|byte| *byte == b';').next();
    let essence = String::from_utf8_lossy(essence.unwrap_or_default())
        .trim()
        .to_ascii_lowercase();
    essence.is_empty()
        || essence
            .strip_prefix("application/")
            .is_some_and(|subtype| subtype == "json" || subtype.ends_with("+json"))
}

fn missing() -> Box<Response> {
    invalid(json!({
        "type": "missing",
        "loc": ["body"],
        "msg": "Field required",
        "input": null,
    }))
}

fn not_an_object(input: &Value) -> Box<Response> {
    invalid(json!({
        "type": "dict_type",
        "loc": ["body"],
        "msg": "Input should be a valid dictionary",
        "input": input,
    }))
}

fn invalid(error: Value) -> Box<Response> {
    let body = json!({ "detail": [error] });
    Box::new(local::json_response(
        StatusCode::UNPROCESSABLE_ENTITY,
        &body,
    ))
}

fn unreadable() -> Box<Response> {
    let body = json!({ "detail": "There was an error parsing the body" });
    Box::new(local::json_response(StatusCode::BAD_REQUEST, &body))
}
