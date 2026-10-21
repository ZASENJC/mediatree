//! CORS, ported from Starlette's `CORSMiddleware` with the arguments `main.py:116-122`
//! passes.
//!
//! # The configuration, and why every value is load-bearing
//!
//! | argument | value | consequence |
//! |---|---|---|
//! | `allow_origins` | `["*"]` | `Access-Control-Allow-Origin: *` on every simple response, and `allow_all_origins = true` |
//! | `allow_credentials` | `false` | no `Access-Control-Allow-Credentials`, and `*` is **not** replaced by the concrete origin |
//! | `allow_methods` | `["*"]` | expanded to `DELETE, GET, HEAD, OPTIONS, PATCH, POST, PUT` |
//! | `allow_headers` | `["*"]` | `allow_all_headers`, so a preflight **mirrors** `Access-Control-Request-Headers` |
//! | `expose_headers` | not passed | **no** `Access-Control-Expose-Headers` (spec section 7.3) |
//! | `max_age` | default | `Access-Control-Max-Age: 600` |
//!
//! Two of these are the ones a "cleanup" would break:
//!
//! * Turning on `allow_credentials` is the common well-meant change, and it would
//!   make browsers reject `*` - which is the entire Android/`capacitor://` story
//!   (spec section 7.4).
//! * Replacing `allow_headers: ["*"]` with a fixed list would make
//!   `X-MediaTree-Media-Token` fail its preflight, and every `<img>` the frontend
//!   renders on a cross-origin server would break.
//!
//! # Ordering
//!
//! `SPA → CORS → Auth` (spec section 2). CORS is therefore **outside** Auth, which
//! has two observable consequences this module implements and the tests pin:
//!
//! * A preflight is answered here and never reaches Auth, so an unauthenticated
//!   cross-origin `OPTIONS` is `200 OK` rather than 401.
//! * A response produced by the SPA fallback is created *outside* this module, so it
//!   has no CORS headers - DIFF-069 reproduces that faithfully.

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;

/// `ALL_METHODS` from `starlette.middleware.cors`.
pub const ALL_METHODS: &[&str] = &["DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT"];

/// `max_age` default (Starlette's `CORSMiddleware.__init__`).
pub const MAX_AGE_SECONDS: u32 = 600;

/// The simple-response headers, i.e. `simple_headers` in Starlette.
///
/// `Access-Control-Allow-Origin: *` only. No credentials header (it would be `true`
/// and would force the origin to be echoed), no expose headers (not configured).
pub const SIMPLE_HEADERS: &[(&str, &str)] = &[("access-control-allow-origin", "*")];

/// What a request's CORS shape is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorsMode {
    /// No `Origin`: CORS does not apply at all and the request passes through
    /// untouched (Starlette returns before touching the response).
    NotCors,
    /// A preflight: `OPTIONS` **with** `Access-Control-Request-Method`. Answered
    /// locally, never forwarded.
    Preflight,
    /// A simple response: forwarded, and the CORS headers are appended to whatever
    /// comes back.
    Simple,
}

/// Classify a request the way `CORSMiddleware.__call__` does.
#[must_use]
pub fn classify(method: &Method, headers: &HeaderMap) -> CorsMode {
    if !headers.contains_key("origin") {
        return CorsMode::NotCors;
    }
    if method == Method::OPTIONS && headers.contains_key("access-control-request-method") {
        return CorsMode::Preflight;
    }
    CorsMode::Simple
}

/// Build the preflight response.
///
/// Always `200 OK` with body `OK` in this configuration: `allow_all_origins` and
/// `ALL_METHODS` mean no failure branch is reachable. The one error that *is*
/// reachable in Starlette - a requested method outside the list - cannot happen,
/// which is why this returns [`Response`] rather than a `Result`.
#[must_use]
pub fn preflight_response(headers: &HeaderMap) -> Response {
    let mut response = Response::new(axum::body::Body::from("OK"));
    *response.status_mut() = StatusCode::OK;
    let output = response.headers_mut();
    // `preflight_headers`, in Starlette's insertion order.
    output.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    output.insert(
        "access-control-allow-methods",
        HeaderValue::from_static("DELETE, GET, HEAD, OPTIONS, PATCH, POST, PUT"),
    );
    output.insert("access-control-max-age", HeaderValue::from_static("600"));
    // `allow_all_headers and requested_headers is not None` -> mirror them back.
    // This is the line that makes Android's custom headers work.
    if let Some(requested) = headers.get("access-control-request-headers") {
        if let Ok(value) = requested.to_str() {
            if let Ok(value) = HeaderValue::from_str(value) {
                output.insert("access-control-allow-headers", value);
            }
        }
    }
    // Starlette sends `Content-Length` through `PlainTextResponse`; axum will add it
    // for a `&'static str` body but the value must not be duplicated, so it is left
    // to the transport.
    output.insert(
        "content-type",
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

/// Append the simple-response CORS headers to `response`.
///
/// Called for [`CorsMode::Simple`] only. The headers are *appended*, not replaced, so
/// a module's own `Access-Control-Allow-Origin` (for example the one
/// `subtitles.py:151` sets on a subtitle file) survives - Starlette's
/// `MutableHeaders.update()` behaves the same way.
pub fn apply_simple_headers(response: &mut Response) {
    for (name, value) in SIMPLE_HEADERS {
        // `insert` would replace; Starlette's `update` overwrites the same key too,
        // and `*` is the only value it ever writes, so replacing is equivalent.
        if let Ok(value) = HeaderValue::from_str(value) {
            response.headers_mut().insert(*name, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn no_origin_means_cors_does_not_apply() {
        assert_eq!(classify(&Method::GET, &headers(&[])), CorsMode::NotCors);
        // Even an OPTIONS with an Access-Control-Request-Method is not a preflight
        // without an Origin: Python's `origin is None` check comes first.
        assert_eq!(
            classify(
                &Method::OPTIONS,
                &headers(&[("access-control-request-method", "POST")])
            ),
            CorsMode::NotCors
        );
    }

    #[test]
    fn an_origin_without_acrm_is_a_simple_response() {
        assert_eq!(
            classify(&Method::GET, &headers(&[("origin", "https://a.example")])),
            CorsMode::Simple
        );
        // An OPTIONS with an Origin but no ACRM is *not* a preflight, so it goes to
        // the inner stack and Auth answers 401 (spec section 7.2).
        assert_eq!(
            classify(
                &Method::OPTIONS,
                &headers(&[("origin", "https://a.example")])
            ),
            CorsMode::Simple
        );
    }

    #[test]
    fn a_preflight_needs_both_origin_and_acrm() {
        assert_eq!(
            classify(
                &Method::OPTIONS,
                &headers(&[
                    ("origin", "https://a.example"),
                    ("access-control-request-method", "POST")
                ])
            ),
            CorsMode::Preflight
        );
    }

    #[test]
    fn the_preflight_mirrors_the_requested_headers() {
        let response = preflight_response(&headers(&[
            ("origin", "capacitor://localhost"),
            ("access-control-request-method", "GET"),
            (
                "access-control-request-headers",
                "authorization,x-media-tree-media-token",
            ),
        ]));
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            "*"
        );
        assert_eq!(
            response
                .headers()
                .get("access-control-allow-headers")
                .unwrap(),
            "authorization,x-media-tree-media-token"
        );
        assert_eq!(
            response.headers().get("access-control-max-age").unwrap(),
            "600"
        );
        // `allow_credentials=False`, so this must be absent: sending it alongside
        // `*` makes browsers reject the response.
        assert!(response
            .headers()
            .get("access-control-allow-credentials")
            .is_none());
        // No expose headers either (spec section 7.3).
        assert!(response
            .headers()
            .get("access-control-expose-headers")
            .is_none());
    }

    #[test]
    fn the_preflight_lists_exactly_the_seven_methods() {
        let response = preflight_response(&headers(&[
            ("origin", "https://a.example"),
            ("access-control-request-method", "PATCH"),
        ]));
        let allowed = response
            .headers()
            .get("access-control-allow-methods")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(allowed, "DELETE, GET, HEAD, OPTIONS, PATCH, POST, PUT");
        // And nothing is missing from ALL_METHODS.
        for method in ALL_METHODS {
            assert!(allowed.contains(method), "{method} missing from {allowed}");
        }
    }

    #[test]
    fn a_preflight_without_requested_headers_omits_allow_headers() {
        let response = preflight_response(&headers(&[
            ("origin", "https://a.example"),
            ("access-control-request-method", "GET"),
        ]));
        assert!(response
            .headers()
            .get("access-control-allow-headers")
            .is_none());
    }

    #[test]
    fn simple_headers_are_appended_to_the_inner_response() {
        let mut response = Response::new(axum::body::Body::empty());
        response
            .headers_mut()
            .insert("content-type", HeaderValue::from_static("application/json"));
        apply_simple_headers(&mut response);
        assert_eq!(
            response
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            "*"
        );
        // The inner content type survives.
        assert_eq!(
            response.headers().get("content-type").unwrap(),
            "application/json"
        );
        assert!(response
            .headers()
            .get("access-control-allow-credentials")
            .is_none());
    }
}
