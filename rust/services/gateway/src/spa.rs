//! The SPA fallback: a `401` or `404` on a page address becomes `index.html` with `200`, so
//! a browser that opens a deep link sees the login screen instead of JSON.
//!
//! The decision uses the decoded path as it was sent, like Python (`main.py:1125-1150`).
//! `/api`, `/assets` and `/fonts` are plain string prefixes there, so `/apixxx` is excluded
//! too. Module packages are excluded for the same reason as assets: HTML in place of a
//! missing script hides the real error. The rewritten response carries no CORS headers
//! (DIFF-069).

use axum::body::Body;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::Response;

use crate::allowlist::PUBLIC_FRONTEND_PATHS;

/// Statuses the fallback rewrites. `403`, `405` and `500` are deliberately absent.
pub const REWRITTEN_STATUSES: &[u16] = &[401, 404];

/// The verdict with its reason, so a test can name the rule that fired.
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
    /// `/api…`
    ApiPath,
    /// `/assets…`
    AssetsPath,
    /// `/fonts…`
    FontsPath,
    /// A fixed brand file.
    BrandFile,
    /// A frontend feature package.
    ModulePackage,
}

impl Reason {
    /// Should the response be replaced?
    #[must_use]
    pub fn rewrites(self) -> bool {
        matches!(self, Self::Rewrite { .. })
    }
}

/// Decide for one response. `raw_path` is the decoded, un-normalised path.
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
    if raw_path.starts_with("/modules/") {
        return Reason::ModulePackage;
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
    fn a_missing_module_package_stays_404() {
        assert_eq!(
            decide(&Method::GET, "/modules/home/1-a/index.js", 404, Some(INDEX)),
            Reason::ModulePackage
        );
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
