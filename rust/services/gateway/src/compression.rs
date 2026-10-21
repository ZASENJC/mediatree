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
}

/// Why a response is not compressed. Recorded so a harness diff can explain itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The client did not offer gzip.
    ClientDidNotAsk,
    /// The route is a byte stream (see [`NEVER_COMPRESS_PREFIXES`]).
    ByteStreamRoute,
    /// A `206`: compressing would invalidate `Content-Range`.
    PartialContent,
    /// `204`/`304` and other bodiless statuses.
    NoBody,
    /// Already compressed (`image/*`, `video/*`, `font/*`, `application/gzip`, ...).
    AlreadyCompressed,
    /// Under [`MIN_COMPRESS_BYTES`].
    TooSmall,
    /// The route already chose an encoding (`Content-Encoding` is set).
    AlreadyEncoded,
    /// Not a type this policy compresses (`application/octet-stream`, ...).
    NotCompressible,
}

/// Does the client accept gzip?
///
/// Deliberately a simple token search: `Accept-Encoding` is a comma-separated list of
/// codings with optional `;q=` weights, and honouring `q=0` for gzip is the only
/// subtlety. A `q=0` means "explicitly not acceptable", and ignoring it would send a
/// gzip body to a client that asked not to receive one.
#[must_use]
pub fn accepts_gzip(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(header::ACCEPT_ENCODING) else {
        return false;
    };
    let Ok(text) = value.to_str() else {
        return false;
    };
    for token in text.split(',') {
        let mut parts = token.split(';');
        let coding = parts.next().unwrap_or("").trim();
        if !coding.eq_ignore_ascii_case("gzip") {
            continue;
        }
        // Any `q=<number>` weight; absent means 1.
        for parameter in parts {
            let parameter = parameter.trim();
            if let Some(weight) = parameter.strip_prefix("q=") {
                let weight = weight.trim().parse::<f32>().unwrap_or(1.0);
                if weight <= 0.0 {
                    return false;
                }
            }
        }
        return true;
    }
    false
}

/// Decide for one response.
#[must_use]
pub fn policy(
    request_headers: &HeaderMap,
    response_status: StatusCode,
    response_headers: &HeaderMap,
    route_path: &str,
    body_length: Option<usize>,
) -> Policy {
    if !accepts_gzip(request_headers) {
        return Policy::PassThrough(Reason::ClientDidNotAsk);
    }
    if response_headers.contains_key(header::CONTENT_ENCODING) {
        return Policy::PassThrough(Reason::AlreadyEncoded);
    }
    if response_status == StatusCode::PARTIAL_CONTENT {
        return Policy::PassThrough(Reason::PartialContent);
    }
    if response_status == StatusCode::NO_CONTENT || response_status == StatusCode::NOT_MODIFIED {
        return Policy::PassThrough(Reason::NoBody);
    }
    if NEVER_COMPRESS_PREFIXES
        .iter()
        .any(|prefix| route_path.starts_with(prefix))
        || NEVER_COMPRESS_EXACT.contains(&route_path)
    {
        return Policy::PassThrough(Reason::ByteStreamRoute);
    }
    let content_type = response_headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if is_compressed_type(content_type) {
        return Policy::PassThrough(Reason::AlreadyCompressed);
    }
    if !is_compressible_type(content_type) {
        return Policy::PassThrough(Reason::NotCompressible);
    }
    if let Some(length) = body_length {
        if length < MIN_COMPRESS_BYTES {
            return Policy::PassThrough(Reason::TooSmall);
        }
    }
    Policy::Compress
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
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    if let Ok(value) = HeaderValue::from_str(&compressed.len().to_string()) {
        parts.headers.insert(header::CONTENT_LENGTH, value);
    }
    add_vary(&mut parts.headers, "accept-encoding");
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

/// Append `token` to `Vary` without duplicating an entry.
fn add_vary(headers: &mut HeaderMap, token: &str) {
    let existing = headers
        .get(header::VARY)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    if existing
        .split(',')
        .any(|entry| entry.trim().eq_ignore_ascii_case(token))
    {
        return;
    }
    let combined = if existing.is_empty() {
        token.to_string()
    } else {
        format!("{existing}, {token}")
    };
    if let Ok(value) = HeaderValue::from_str(&combined) {
        headers.insert(header::VARY, value);
    }
}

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
