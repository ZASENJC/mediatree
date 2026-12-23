//! Apply content negotiation and GET/HEAD preconditions against the same upstream result.
#[cfg(test)]
#[path = "error_admission_tests.rs"]
mod error_admission_tests;

use super::{DuplexUpload, GatewayState};
use crate::{compression, timeouts};
use axum::{
    body::Body,
    http::{header, HeaderMap, Method, StatusCode},
    response::Response,
};

/// Negotiate the client-facing representation without buffering the complete response.
pub(super) async fn negotiate(
    mut response: Response,
    gateway: &GatewayState,
    request_headers: &HeaderMap,
    method: &Method,
    path: &str,
    matched: bool,
) -> Response {
    let head = method == Method::HEAD;
    let declared = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok());
    let duplex =
        !head && declared.is_none() && response.extensions().get::<DuplexUpload>().is_some();
    let choice = compression::select(
        request_headers,
        response.status(),
        response.headers(),
        path,
        declared,
        duplex,
        matches!(*method, Method::HEAD | Method::GET),
    );
    if choice.policy == compression::Policy::NotAcceptable {
        if response.status().is_server_error() || response.status().is_client_error() {
            compression::vary_accept_encoding(response.headers_mut());
            return without_error_body(&response);
        }
        return compression::not_acceptable(response);
    }
    if !response.status().is_informational()
        && !matches!(
            response.status(),
            StatusCode::NO_CONTENT | StatusCode::RESET_CONTENT
        )
    {
        compression::vary_accept_encoding(response.headers_mut());
    }
    let metadata_only = head || matched || response.status() == StatusCode::NOT_MODIFIED;
    if !metadata_only && choice.policy != compression::Policy::Compress {
        return response;
    }
    encode_or_revalidate(response, gateway, path, declared, choice, head, matched).await
}

/// Encoding preserves response extensions. A new deadline or codec error does not.
#[derive(Clone, Copy)]
struct OriginalError;

async fn encode_or_revalidate(
    mut response: Response,
    gateway: &GatewayState,
    path: &str,
    declared: Option<usize>,
    choice: compression::Selection,
    head: bool,
    matched: bool,
) -> Response {
    let metadata_only = head || matched || response.status() == StatusCode::NOT_MODIFIED;
    let deadline = response
        .extensions()
        .get::<timeouts::RouteDeadline>()
        .copied();
    let error_fallback =
        (response.status().is_client_error() || response.status().is_server_error()).then(|| {
            response.extensions_mut().insert(OriginalError);
            without_error_body(&response)
        });
    let work = async {
        if metadata_only {
            return compression::validator_response(response, &choice, head, matched).await;
        }
        compression::stream_response(
            response,
            declared,
            gateway.gzip_slots.for_path(path),
            choice.probe_threshold,
        )
        .await
    };
    let mut negotiated = match deadline {
        Some(deadline) => deadline.transform(work).await,
        None => work.await,
    };
    if let Some(original) = error_fallback {
        if negotiated
            .extensions_mut()
            .remove::<OriginalError>()
            .is_none()
        {
            return original;
        }
    }
    // The error may have found no free encoder, or a deadline replaced the response. Keep
    // the status and only send a plain error payload when the client accepts it.
    if negotiated.status().is_server_error() || negotiated.status().is_client_error() {
        compression::vary_accept_encoding(negotiated.headers_mut());
        if !choice.identity_allowed && !negotiated.headers().contains_key(header::CONTENT_ENCODING)
        {
            return without_error_body(&negotiated);
        }
    }
    negotiated
}

/// The request failed independently of Accept-Encoding. Keep control fields such as
/// Retry-After, WWW-Authenticate and Allow when no error representation can be sent.
fn without_error_body(source: &Response) -> Response {
    let mut empty = Response::new(Body::empty());
    *empty.status_mut() = source.status();
    for (name, value) in source.headers() {
        let payload_field = match name.as_str() {
            "content-type"
            | "content-encoding"
            | "content-length"
            | "content-language"
            | "content-location"
            | "content-disposition"
            | "etag"
            | "last-modified"
            | "digest"
            | "content-digest"
            | "repr-digest"
            | "content-md5"
            | "trailer" => true,
            // On 416, `bytes */length` describes the requested resource, not the error body.
            "content-range" => source.status() != StatusCode::RANGE_NOT_SATISFIABLE,
            _ => false,
        };
        if !payload_field {
            empty.headers_mut().append(name, value.clone());
        }
    }
    empty
}
