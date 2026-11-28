//! Representation metadata for transformed and conditional GET/HEAD responses.

use axum::{
    body::Body,
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::Response,
};
use bytes::Bytes;
use std::{convert::Infallible, time::SystemTime};

pub(crate) enum DeferredCondition {
    None,
    IfNoneMatch,
    IfModifiedSince(SystemTime),
}

impl DeferredCondition {
    pub(crate) fn matches(&self, request: &HeaderMap, response: &HeaderMap) -> bool {
        match self {
            Self::None => false,
            Self::IfNoneMatch => none_match_matches(request, response),
            Self::IfModifiedSince(since) => single_date(response, header::LAST_MODIFIED)
                .is_some_and(|modified| modified <= *since),
        }
    }
}

/// HTTP-date fields are singletons. Invalid or ambiguous dates cannot yield a 304.
fn single_date(headers: &HeaderMap, name: header::HeaderName) -> Option<SystemTime> {
    let mut fields = headers.get_all(name).iter();
    let first = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    httpdate::parse_http_date(first.to_str().ok()?).ok()
}

/// A sparse origin 304 might omit the media type or coding needed for negotiation.
/// When we need the selected representation, fetch it once, then test its validators.
pub(crate) fn prepare_conditions(method: &Method, headers: &mut HeaderMap) -> DeferredCondition {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return DeferredCondition::None;
    }
    if headers.contains_key(header::RANGE) {
        // Only the origin can check a validator before applying (or rejecting) a range.
        // Forward both fields, including their precedence. If a local handler ignores
        // Range and returns a full 200, the gateway can still test its representation.
        return if headers.contains_key(header::IF_NONE_MATCH) {
            DeferredCondition::IfNoneMatch
        } else {
            DeferredCondition::None
        };
    }
    if headers.contains_key(header::IF_NONE_MATCH) {
        if origin_condition(headers) {
            return DeferredCondition::None;
        }
        headers.remove(header::IF_NONE_MATCH);
        // If-Modified-Since is ignored whenever If-None-Match was present (§13.1.3).
        headers.remove(header::IF_MODIFIED_SINCE);
        return DeferredCondition::IfNoneMatch;
    }
    if headers.contains_key(header::IF_MODIFIED_SINCE)
        && !super::Offers::from_headers(headers).allows_identity()
    {
        let since = single_date(headers, header::IF_MODIFIED_SINCE);
        headers.remove(header::IF_MODIFIED_SINCE);
        return since.map_or(DeferredCondition::None, DeferredCondition::IfModifiedSince);
    }
    DeferredCondition::None
}

pub(super) fn origin_condition(headers: &HeaderMap) -> bool {
    let mut if_match = headers.get_all(header::IF_MATCH).iter();
    // A lone `*` tests existence, which the module checks before we negotiate.
    // Concrete tags need the source bytes for strong comparison. If-Match takes
    // precedence over If-Unmodified-Since (RFC 9110 §13.1.4).
    let byte_condition = match if_match.next() {
        Some(first) => first.as_bytes().trim_ascii() != b"*" || if_match.next().is_some(),
        None => headers.contains_key(header::IF_UNMODIFIED_SINCE),
    };
    headers.contains_key(header::RANGE) || headers.contains_key(header::IF_RANGE) || byte_condition
}

/// The same opaque tag, made weak for gzip, describes semantic equivalence across
/// codings. Strong comparison is left to the module. Commas *inside* opaque tags
/// and obs-text octets are legal and must survive comparison and weakening.
fn none_match_matches(request: &HeaderMap, response: &HeaderMap) -> bool {
    let current = response
        .get(header::ETAG)
        .and_then(|field| opaque(field.as_bytes()));
    request.get_all(header::IF_NONE_MATCH).iter().any(|field| {
        let mut quoted = false;
        field
            .as_bytes()
            .split(|&b| {
                if b == b'"' {
                    quoted = !quoted;
                }
                b == b',' && !quoted
            })
            .map(<[u8]>::trim_ascii)
            .any(|item| item == b"*" || current.is_some_and(|tag| opaque(item) == Some(tag)))
    })
}

fn opaque(value: &[u8]) -> Option<&[u8]> {
    let tag = value.strip_prefix(b"W/").unwrap_or(value);
    let contents = tag.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    contents
        .iter()
        .all(|&b| b == b'!' || (0x23..=0x7e).contains(&b) || b >= 0x80)
        .then_some(tag)
}

/// Discard byte-specific fields, including digest formats predating RFC 9530.
pub(super) fn changed_bytes(headers: &mut HeaderMap) {
    headers.remove(header::CONTENT_LENGTH);
    for field in ["digest", "content-digest", "repr-digest", "content-md5"] {
        headers.remove(field);
    }
    if let Some(value) = headers.get(header::ETAG) {
        if let Some(tag) = opaque(value.as_bytes()) {
            if !value.as_bytes().starts_with(b"W/") {
                let mut weak = Vec::with_capacity(tag.len() + 2);
                weak.extend_from_slice(b"W/");
                weak.extend_from_slice(tag);
                if let Ok(value) = HeaderValue::from_bytes(&weak) {
                    headers.insert(header::ETAG, value);
                }
            }
        } else {
            headers.remove(header::ETAG);
        }
    }
}

pub(crate) fn vary_accept_encoding(headers: &mut HeaderMap) {
    let varies = headers.get_all(header::VARY).iter().any(|field| {
        field
            .as_bytes()
            .split(|&b| b == b',')
            .map(<[u8]>::trim_ascii)
            .any(|item| item == b"*" || item.eq_ignore_ascii_case(b"accept-encoding"))
    });
    if !varies {
        headers.append(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
}

/// An exact zero size would make axum insert Content-Length: 0 even when the
/// corresponding representation has an unknown, generally nonzero length.
pub(crate) fn metadata_only(response: Response) -> Response {
    response.map(|_| Body::from_stream(futures_util::stream::empty::<Result<Bytes, Infallible>>()))
}

pub(crate) fn not_acceptable(mut response: Response) -> Response {
    // Preserve any Vary fields but no validators/representation metadata from the source.
    let mut rejected = Response::new(Body::empty());
    *rejected.status_mut() = StatusCode::NOT_ACCEPTABLE;
    vary_accept_encoding(response.headers_mut());
    for value in response.headers().get_all(header::VARY) {
        rejected.headers_mut().append(header::VARY, value.clone());
    }
    rejected
}
