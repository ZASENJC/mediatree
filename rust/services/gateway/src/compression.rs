//! DIFF-013: gzip for JSON and text, never for byte streams.
//!
//! The approved decision (OPEN-6) is "compressing JSON responses is on, byte streams
//! are excluded". The interesting part is the *exclusion*, because the naive
//! implementation - look at `Content-Type`, compress when it starts with `text/` or
//! equals `application/json` - gets two cases wrong:
//!
//! * a `206 partial content` whose type is `video/mp4` is excluded by type, but the
//!   same handler's `Content-Type` on a `text/plain` subtitle range is `text/plain`,
//!   and compressing a range response breaks seeking (the `Content-Range` no longer
//!   matches the bytes);
//! * `/api/subtitle-file/{id}/{i}/{name}` can serve `.vtt`, which is `text/vtt` - a
//!   text type, but it is a byte stream on a `Range`-capable route.
//!
//! So the decision is made on **the route** (from `contracts::ROUTES`) plus the status
//! code, and the content type is only consulted to reject already-compressed bodies.
//! That is why the gateway does not use `tower_http::CompressionLayer`: its predicate
//! is content-type only, and getting the route-level exceptions right through its
//! configuration would be less legible than the table below.

mod metadata;
mod negotiation;
mod streaming;

pub(crate) use metadata::{
    metadata_only, not_acceptable, prepare_conditions, vary_accept_encoding,
};
use negotiation::Offers;
pub(crate) use streaming::{stream_response, GzipFooter};

use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use flate2::write::GzEncoder;
use flate2::Compression;

/// Responses smaller than this are not worth compressing: gzip adds ~20 bytes of
/// framing, and the smallest JSON error in the contract (`{"detail":"Unauthorized"}`)
/// is 25 bytes.
pub const MIN_COMPRESS_BYTES: usize = 256;

/// Route prefixes that are always byte streams, whatever their `Content-Type` says
/// (spec section 9).
pub const NEVER_COMPRESS_PREFIXES: &[&str] = &[
    "/api/stream/",
    "/api/media/",
    "/api/subtitle-file/",
    "/api/backup",
];

/// Additional exact paths excluded for the same reason.
pub const NEVER_COMPRESS_EXACT: &[&str] = &["/api/restore/upload", "/api/fonts"];

/// Compression policy for one response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// gzip it.
    Compress,
    /// Send it as-is.
    PassThrough(Reason),
    /// Neither the source representation nor an allowed transformation is acceptable.
    NotAcceptable,
}

/// Why a response is not compressed. Recorded so a harness diff can explain itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The client did not offer gzip.
    ClientDidNotAsk,
    /// A request or response Cache-Control directive forbids transformation.
    NoTransform,
    /// The route is a byte stream (see [`NEVER_COMPRESS_PREFIXES`]).
    ByteStreamRoute,
    /// A precondition or range request selects the original representation.
    OriginCondition,
    /// Sparse 304 metadata cannot identify the coding of a potentially transformed GET.
    UnknownVariant,
    /// A `206`: compressing would invalidate `Content-Range`.
    PartialContent,
    /// `204`/`304` and other bodiless statuses.
    NoBody,
    /// Already compressed (`image/*`, `video/*`, `font/*`, `application/gzip`, ...).
    AlreadyCompressed,
    /// An early response must reach the client before it sends more of the upload.
    Duplex,
    /// Under [`MIN_COMPRESS_BYTES`].
    TooSmall,
    /// The route already chose an encoding (`Content-Encoding` is set).
    AlreadyEncoded,
    /// Not a type this policy compresses (`application/octet-stream`, ...).
    NotCompressible,
}

/// Whether the client offered a nonzero quality for gzip, directly or via `*`.
#[must_use]
pub fn accepts_gzip(headers: &HeaderMap) -> bool {
    Offers::from_headers(headers).offers_gzip()
}

/// Decide for one ordinary (non-duplex) response.
#[must_use]
pub fn policy(
    request_headers: &HeaderMap,
    response_status: StatusCode,
    response_headers: &HeaderMap,
    route_path: &str,
    body_length: Option<usize>,
) -> Policy {
    select(
        request_headers,
        response_status,
        response_headers,
        route_path,
        body_length,
        false,
        true,
    )
    .policy
}

pub(crate) struct Selection {
    pub(crate) policy: Policy,
    pub(crate) probe_threshold: bool,
    pub(crate) identity_allowed: bool,
}

pub(crate) fn select(
    request: &HeaderMap,
    status: StatusCode,
    response: &HeaderMap,
    path: &str,
    length: Option<usize>,
    duplex: bool,
    retrieval: bool,
) -> Selection {
    let offers = Offers::from_headers(request);
    let identity = offers.allows_identity();
    let probe_threshold = length.is_none() && identity && !duplex;
    let policy = if status.is_informational()
        || matches!(status, StatusCode::NO_CONTENT | StatusCode::RESET_CONTENT)
    {
        Policy::PassThrough(Reason::NoBody)
    } else if response.contains_key(header::CONTENT_ENCODING) {
        if offers.allows_encoded(response) {
            Policy::PassThrough(Reason::AlreadyEncoded)
        } else {
            Policy::NotAcceptable
        }
    } else if retrieval
        && status == StatusCode::NOT_MODIFIED
        && request.contains_key(header::RANGE)
        && (request.contains_key(header::IF_NONE_MATCH)
            || request.contains_key(header::IF_MODIFIED_SINCE))
    {
        // The origin saw the client's coding preferences and validated the range's
        // source representation. An omitted Content-Encoding on its sparse 304 does
        // not select identity. Keep the metadata that the origin actually supplied.
        Policy::PassThrough(Reason::OriginCondition)
    } else {
        let preserved = if !offers.prefers_gzip() {
            Some(Reason::ClientDidNotAsk)
        } else if let Some(reason) = transform_exclusion(request, status, response, path, retrieval)
        {
            Some(reason)
        } else if identity && duplex {
            Some(Reason::Duplex)
        } else if identity && length.is_some_and(|n| n < MIN_COMPRESS_BYTES) {
            Some(Reason::TooSmall)
        } else if status == StatusCode::NOT_MODIFIED {
            // Even with a media type and length, a module's 304 may omit its own
            // content coding. Its cached representation could already be encoded.
            Some(Reason::UnknownVariant)
        } else {
            None
        };
        match preserved {
            Some(reason) if identity => Policy::PassThrough(reason),
            Some(_) => Policy::NotAcceptable,
            None => Policy::Compress,
        }
    };
    Selection {
        policy,
        probe_threshold,
        identity_allowed: identity,
    }
}

fn transform_exclusion(
    request: &HeaderMap,
    status: StatusCode,
    response: &HeaderMap,
    path: &str,
    retrieval: bool,
) -> Option<Reason> {
    if no_transform(request) || no_transform(response) {
        return Some(Reason::NoTransform);
    }
    if status == StatusCode::PARTIAL_CONTENT || response.contains_key(header::CONTENT_RANGE) {
        return Some(Reason::PartialContent);
    }
    let resource = status.is_success() || status == StatusCode::NOT_MODIFIED;
    if resource && retrieval && metadata::origin_condition(request) {
        return Some(Reason::OriginCondition);
    }
    // The media bytes are excluded. An error document on the same URL has its own type.
    if resource
        && (NEVER_COMPRESS_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
            || NEVER_COMPRESS_EXACT.contains(&path))
    {
        return Some(Reason::ByteStreamRoute);
    }
    let content_type = response
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if status == StatusCode::NOT_MODIFIED && content_type.is_empty() {
        // A sparse 304 cannot prove which coding GET would use. Omit byte-specific
        // metadata, since a cache may hold either representation.
        Some(Reason::UnknownVariant)
    } else if is_compressed_type(content_type) {
        Some(Reason::AlreadyCompressed)
    } else if !is_compressible_type(content_type) {
        Some(Reason::NotCompressible)
    } else {
        None
    }
}

/// Cache-Control lists may span fields. A comma in a quoted directive parameter
/// (e.g. `private="A, B"`) does not start a separate directive.
fn no_transform(headers: &HeaderMap) -> bool {
    headers.get_all(header::CACHE_CONTROL).iter().any(|value| {
        let mut quoted = false;
        let mut escaped = false;
        value
            .as_bytes()
            .split(|&byte| {
                if escaped {
                    escaped = false;
                } else if quoted && byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    quoted = !quoted;
                }
                byte == b',' && !quoted
            })
            .any(|directive| directive.trim_ascii().eq_ignore_ascii_case(b"no-transform"))
    })
}

/// For HEAD, RFC 9110 §9.3.2 permits omitting fields determined only by reading
/// content. Both possible codings share the same weak validator. For a matching
/// GET we can resolve even an unknown length with the ordinary bounded probe.
pub(crate) async fn validator_response(
    mut response: Response,
    selection: &Selection,
    head: bool,
    matched: bool,
) -> Response {
    if selection.policy == Policy::PassThrough(Reason::UnknownVariant) {
        metadata::changed_bytes(response.headers_mut());
    }
    if selection.policy == Policy::Compress {
        if !selection.probe_threshold {
            set_gzip_headers(response.headers_mut());
        } else if head {
            // GET may keep the strong identity tag or weaken it for gzip. Only
            // reading the content would tell which validator this HEAD describes.
            response.headers_mut().remove(header::ETAG);
            metadata::changed_bytes(response.headers_mut());
        } else {
            let (parts, body) = response.into_parts();
            response = Response::from_parts(parts, axum::body::Body::empty());
            match streaming::reaches_threshold(body).await {
                Ok(true) => set_gzip_headers(response.headers_mut()),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "could not read the gzip negotiation prefix");
                    return crate::local::json_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &serde_json::json!({"detail": "Internal Server Error"}),
                    );
                }
            }
        }
    }
    if matched {
        // RFC 9530 Content-Digest authenticates message content. This 304 has no
        // content, even when its selected representation is the unchanged identity.
        response.headers_mut().remove("content-digest");
        response.headers_mut().remove("content-md5");
        *response.status_mut() = StatusCode::NOT_MODIFIED;
    }
    metadata_only(response)
}

/// Text-ish types this policy is willing to compress.
fn is_compressible_type(content_type: &str) -> bool {
    let content_type = content_type.to_ascii_lowercase();
    content_type.starts_with("text/")
        || content_type.starts_with("application/json")
        || content_type.starts_with("application/xml")
        || content_type.starts_with("application/x-ndjson")
        || content_type.starts_with("audio/x-mpegurl")
        || content_type.starts_with("application/vnd.apple.mpegurl")
}

/// Types that are already compressed, so a second pass only costs CPU.
fn is_compressed_type(content_type: &str) -> bool {
    let content_type = content_type.to_ascii_lowercase();
    content_type.starts_with("image/")
        || content_type.starts_with("video/")
        || content_type.starts_with("audio/")
        || content_type.starts_with("font/")
        || content_type.starts_with("application/zip")
        || content_type.starts_with("application/gzip")
        || content_type.starts_with("application/x-tar")
}

/// gzip `body` and rewrite the response headers.
///
/// `Content-Length` is replaced with the compressed length rather than dropped: a
/// known length lets the client show progress, and axum will use it for a
/// non-chunked response. `Vary: Accept-Encoding` is added because the same URL now has
/// two possible representations, and a shared cache that ignores `Vary` would hand a
/// gzip body to a client that cannot read it.
#[must_use]
pub fn compress_response(response: Response, body: Vec<u8>) -> Response {
    let compressed = gzip(&body);
    let (mut parts, _) = response.into_parts();
    set_gzip_headers(&mut parts.headers);
    if let Ok(value) = HeaderValue::from_str(&compressed.len().to_string()) {
        parts.headers.insert(header::CONTENT_LENGTH, value);
    }
    Response::from_parts(parts, axum::body::Body::from(compressed))
}

/// gzip bytes with a fixed, deterministic header (mtime 0).
///
/// The mtime field is zeroed so two identical bodies produce identical bytes: A6's
/// corpus compares decompressed content (DIFF-013) and does not care, but a
/// deterministic encoder makes a future byte-comparison test possible and costs
/// nothing here.
#[must_use]
pub fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    // `write_all` on an in-memory encoder cannot fail; the `expect` documents that.
    encoder.write_all(bytes).expect("in-memory gzip write");
    encoder.finish().expect("in-memory gzip finish")
}

/// Negotiate gzip without losing other `Vary` fields. A streaming representation's
/// final length is unknown until the gzip trailer is written.
fn set_gzip_headers(headers: &mut HeaderMap) {
    metadata::changed_bytes(headers);
    headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    vary_accept_encoding(headers);
}

#[cfg(test)]
mod streaming_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderName;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    fn response(content_type: &str) -> HeaderMap {
        headers(&[("content-type", content_type)])
    }

    #[test]
    fn accepts_gzip_only_when_offered() {
        assert!(!accepts_gzip(&headers(&[])));
        assert!(accepts_gzip(&headers(&[("accept-encoding", "gzip")])));
        assert!(accepts_gzip(&headers(&[(
            "accept-encoding",
            "br, gzip, deflate"
        )])));
        assert!(accepts_gzip(&headers(&[("accept-encoding", "GZIP")])));
        assert!(accepts_gzip(&headers(&[("accept-encoding", "gzip;q=0.5")])));
        // `q=0` is an explicit refusal.
        assert!(!accepts_gzip(&headers(&[("accept-encoding", "gzip;q=0")])));
        assert!(!accepts_gzip(&headers(&[("accept-encoding", "br")])));
        // `x-gzip` is a different token and must not match.
        assert!(!accepts_gzip(&headers(&[("accept-encoding", "x-gzip")])));
    }

    #[test]
    fn json_is_compressed() {
        assert_eq!(
            policy(
                &headers(&[("accept-encoding", "gzip")]),
                StatusCode::OK,
                &response("application/json"),
                "/api/folders",
                Some(4096)
            ),
            Policy::Compress
        );
        assert_eq!(
            policy(
                &headers(&[("accept-encoding", "gzip")]),
                StatusCode::OK,
                &response("text/html; charset=utf-8"),
                "/settings/deep",
                Some(4096)
            ),
            Policy::Compress
        );
    }

    #[test]
    fn byte_stream_routes_are_never_compressed() {
        for route in [
            "/api/stream/5",
            "/api/media/JAV/x.mkv",
            "/api/subtitle-file/5/0/a.ass",
            "/api/backup",
            "/api/restore/upload",
        ] {
            assert_eq!(
                policy(
                    &headers(&[("accept-encoding", "gzip")]),
                    StatusCode::OK,
                    // Even with a text content type: the route decides.
                    &response("text/plain"),
                    route,
                    Some(1_000_000)
                ),
                Policy::PassThrough(Reason::ByteStreamRoute),
                "{route}"
            );
        }
    }

    #[test]
    fn a_partial_response_is_never_compressed() {
        assert_eq!(
            policy(
                &headers(&[("accept-encoding", "gzip")]),
                StatusCode::PARTIAL_CONTENT,
                &response("text/plain"),
                "/api/subtitle/5/0",
                Some(1024)
            ),
            Policy::PassThrough(Reason::PartialContent)
        );
    }

    #[test]
    fn already_compressed_and_bodiless_responses_pass_through() {
        for content_type in [
            "image/jpeg",
            "video/mp4",
            "font/woff2",
            "application/zip",
            "application/gzip",
        ] {
            assert_eq!(
                policy(
                    &headers(&[("accept-encoding", "gzip")]),
                    StatusCode::OK,
                    &response(content_type),
                    "/api/cover/5",
                    Some(100_000)
                ),
                Policy::PassThrough(Reason::AlreadyCompressed),
                "{content_type}"
            );
        }
        assert_eq!(
            policy(
                &headers(&[("accept-encoding", "gzip")]),
                StatusCode::NO_CONTENT,
                &response("application/json"),
                "/api/movies/5/tags",
                None
            ),
            Policy::PassThrough(Reason::NoBody)
        );
    }

    #[test]
    fn a_small_body_is_not_worth_compressing() {
        assert_eq!(
            policy(
                &headers(&[("accept-encoding", "gzip")]),
                StatusCode::UNAUTHORIZED,
                &response("application/json"),
                "/api/folders",
                Some(25)
            ),
            Policy::PassThrough(Reason::TooSmall)
        );
    }

    #[test]
    fn gzip_round_trips_and_is_deterministic() {
        let body = b"{\"detail\":\"Unauthorized\"}".repeat(100);
        let first = gzip(&body);
        let second = gzip(&body);
        assert_eq!(first, second, "the encoder must be deterministic");
        assert!(first.len() < body.len(), "gzip should shrink repetition");

        // And it decompresses back to the input.
        use std::io::Read;
        let mut decoder = flate2::read::GzDecoder::new(first.as_slice());
        let mut restored = Vec::new();
        decoder.read_to_end(&mut restored).unwrap();
        assert_eq!(restored, body);
    }

    #[test]
    fn compressing_rewrites_the_headers() {
        let mut response = Response::new(axum::body::Body::empty());
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let body = b"{}".repeat(500);
        let compressed = compress_response(response, body.clone());
        assert_eq!(
            compressed.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        assert_eq!(
            compressed.headers().get(header::VARY).unwrap(),
            "accept-encoding"
        );
        // The declared length is the compressed one, not the original.
        let declared: usize = compressed
            .headers()
            .get(header::CONTENT_LENGTH)
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(declared < body.len());
    }
}
