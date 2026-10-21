//! The SPA fallback: `401` and `404` become `index.html` (spec section 8).
//!
//! A browser that deep-links into `/settings/deep` carries no credentials, so Auth
//! answers 401 JSON - and the user sees a JSON blob instead of the login screen. The
//! fallback replaces that whole response with `index.html`, status **200**.
//!
//! # The six conditions
//!
//! All six must hold (`main.py:1125-1150`):
//!
//! | # | condition |
//! |---|---|
//! | 1 | the inner status is **401 or 404** - nothing else is rewritten |
//! | 2 | `INDEX_HTML` is non-empty |
//! | 3 | the path does **not** start with `/api` |
//! | 4 | the path does **not** start with `/assets` |
//! | 5 | the path does **not** start with `/fonts` |
//! | 6 | the path is not `/login-logo.png` or `/site-logo.png` |
//!
//! Conditions 3-5 are `startswith` on the **string**, not on a path segment, which is
//! why `/apixxx` and `/assetsfoo` are also excluded. That is not a bug to fix here:
//! it is what keeps a missing asset from being answered with HTML, and the browser
//! error for "JS expected, HTML received" is famously unhelpful (spec section 8.4).
//!
//! Which path is tested: Python tests `request.url.path`, i.e. the **raw decoded**
//! path, *not* the normalised one. So `/api/../settings/deep` is not rewritten (it
//! starts with `/api`) even though it resolves to a page. Reproducing that is
//! deliberate: normalising here would widen the set of 401s that turn into a 200, and
//! the 401-vs-200 difference is observable to anyone probing.
//!
//! # What the rewrite discards
//!
//! Everything. The replacement is a brand-new response with `content-type` and
//! `content-length` only:
//!
//! * no CORS headers (DIFF-069 - this is the documented, approved consequence of SPA
//!   being the outermost layer; see `cors.rs`),
//! * no `Cache-Control`,
//! * no `WWW-Authenticate` from the 401.
//!
//! # `HEAD`
//!
//! A `HEAD` request is rewritten too. Python's `Response` keeps `Content-Length` and
//! sends no body, and axum does the same through `Body::empty()` plus the explicit
//! length.

use axum::body::Body;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::Response;

use crate::allowlist::PUBLIC_FRONTEND_PATHS;

/// Statuses the fallback rewrites. `403`, `405` and `500` are deliberately absent.
pub const REWRITTEN_STATUSES: &[u16] = &[401, 404];

/// The conditions, as data, so a test can name the one that fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Rewrite this response.
    Rewrite {
        /// The status that triggered it.
        status: u16,
    },
    /// The status is not one of [`REWRITTEN_STATUSES`].
    NotRewrittenStatus(u16),
    /// No `index.html` is loaded: the gateway behaves like a pure backend.
    NoIndexHtml,
    /// Condition 3.
    ApiPath,
    /// Condition 4.
    AssetsPath,
    /// Condition 5.
    FontsPath,
    /// Condition 6.
    BrandFile,
}

impl Reason {
    /// Should the response be replaced?
    #[must_use]
    pub fn rewrites(self) -> bool {
        matches!(self, Self::Rewrite { .. })
    }
}

/// Evaluate the six conditions.
///
/// `raw_path` is the decoded, **un-normalised** path (`request.url.path` in Python).
#[must_use]
pub fn decide(method: &Method, raw_path: &str, status: u16, index_html: Option<&str>) -> Reason {
    let _ = method;
    if !REWRITTEN_STATUSES.contains(&status) {
        return Reason::NotRewrittenStatus(status);
    }
    if index_html.is_none_or(str::is_empty) {
        return Reason::NoIndexHtml;
    }
    if raw_path.starts_with("/api") {
        return Reason::ApiPath;
    }
    if raw_path.starts_with("/assets") {
        return Reason::AssetsPath;
    }
    if raw_path.starts_with("/fonts") {
        return Reason::FontsPath;
    }
    if PUBLIC_FRONTEND_PATHS.contains(&raw_path) {
        return Reason::BrandFile;
    }
    Reason::Rewrite { status }
}

/// Build the replacement response: `200`, `text/html; charset=utf-8`, the index
/// bytes, nothing else.
///
/// `HEAD` gets the same headers with an empty body, which is what a correct `HEAD`
/// response looks like: the length of the entity that *would* have been sent.
#[must_use]
pub fn index_response(index_html: &str, method: &Method) -> Response {
    let length = index_html.len();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(index_html.to_string())
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = "<!doctype html><html><body>login</body></html>";

    #[test]
    fn a_deep_link_401_is_rewritten() {
        // The case the whole middleware exists for.
        assert!(decide(&Method::GET, "/settings/deep", 401, Some(INDEX)).rewrites());
        assert!(decide(&Method::GET, "/", 401, Some(INDEX)).rewrites());
        // A 404 from a missing page is a routing miss in the SPA.
        assert_eq!(
            decide(&Method::GET, "/page", 404, Some(INDEX)),
            Reason::Rewrite { status: 404 }
        );
        // A percent-encoded dot-dot is not a reason to skip the rewrite: Python
        // compares the decoded path and `/..` is neither `/api`, `/assets` nor
        // `/fonts`.
        assert!(decide(&Method::GET, "/%2e%2e/etc", 404, Some(INDEX)).rewrites());
    }

    #[test]
    fn api_paths_are_never_rewritten() {
        // The one that matters: an unauthenticated API call must stay a 401 JSON
        // response, or the frontend would try to parse HTML as JSON.
        assert_eq!(
            decide(&Method::GET, "/api/folders", 401, Some(INDEX)),
            Reason::ApiPath
        );
        // `startswith("/api")` with no separator: `/apixxx` is excluded too.
        assert_eq!(
            decide(&Method::GET, "/apixxx", 401, Some(INDEX)),
            Reason::ApiPath
        );
    }

    #[test]
    fn static_prefixes_are_never_rewritten() {
        // A missing JS chunk must stay a 404, not become HTML.
        assert_eq!(
            decide(&Method::GET, "/assets/index-abc.js", 404, Some(INDEX)),
            Reason::AssetsPath
        );
        assert_eq!(
            decide(&Method::GET, "/assetsfoo", 404, Some(INDEX)),
            Reason::AssetsPath
        );
        assert_eq!(
            decide(&Method::GET, "/assetsfoo/api/folders", 401, Some(INDEX)),
            Reason::AssetsPath
        );
        assert_eq!(
            decide(&Method::GET, "/fonts/x.woff2", 404, Some(INDEX)),
            Reason::FontsPath
        );
        // `/fonts` alone is *not* public (the allowlist prefix has a slash), so Auth
        // answers 401 - and it is still not rewritten, because condition 5 is
        // `startswith("/fonts")`.
        assert_eq!(
            decide(&Method::GET, "/fonts", 401, Some(INDEX)),
            Reason::FontsPath
        );
    }

    #[test]
    fn the_two_brand_files_keep_their_own_status() {
        assert_eq!(
            decide(&Method::GET, "/login-logo.png", 404, Some(INDEX)),
            Reason::BrandFile
        );
        assert_eq!(
            decide(&Method::GET, "/site-logo.png", 404, Some(INDEX)),
            Reason::BrandFile
        );
        // Case sensitive: `/Login-logo.png` is *not* in the set, so the 401 it gets
        // from Auth becomes the login page (spec section 8.2, last row).
        assert!(decide(&Method::GET, "/Login-logo.png", 401, Some(INDEX)).rewrites());
    }

    #[test]
    fn only_401_and_404_are_rewritten() {
        for status in [200, 201, 204, 206, 301, 400, 403, 405, 422, 500, 503] {
            assert_eq!(
                decide(&Method::GET, "/settings/deep", status, Some(INDEX)),
                Reason::NotRewrittenStatus(status),
                "{status} must not be rewritten"
            );
        }
    }

    #[test]
    fn without_an_index_the_gateway_does_not_rewrite() {
        // `INDEX_HTML == ""` is the pure-backend development shape: the raw 401 reaches
        // the client (spec section 2.5).
        assert_eq!(
            decide(&Method::GET, "/settings/deep", 401, None),
            Reason::NoIndexHtml
        );
        assert_eq!(
            decide(&Method::GET, "/settings/deep", 401, Some("")),
            Reason::NoIndexHtml
        );
    }

    #[test]
    fn the_replacement_is_200_html_with_only_two_headers() {
        let response = index_response(INDEX, &Method::GET);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            response.headers().get(header::CONTENT_LENGTH).unwrap(),
            INDEX.len().to_string().as_str()
        );
        // DIFF-069: no CORS header on a rewritten response, and no cache header.
        assert!(response
            .headers()
            .get("access-control-allow-origin")
            .is_none());
        assert!(response.headers().get(header::CACHE_CONTROL).is_none());
    }

    #[test]
    fn head_keeps_the_length_but_sends_no_body() {
        let response = index_response(INDEX, &Method::HEAD);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_LENGTH).unwrap(),
            INDEX.len().to_string().as_str()
        );
    }
}
