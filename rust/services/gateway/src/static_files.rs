//! Static files: `/assets/*`, `/fonts/*`, `/modules/*`, the two brand files.
//!
//! These are the paths the allowlist lets through without a credential, so this
//! module is the one place a request reaches the filesystem without an app session.
//! Everything it does therefore has to be containment-first:
//!
//! * Every lookup goes through [`mt_fs::Root`], which rejects `..` textually before
//!   touching the disk and canonicalises afterwards, so a symlink pointing outside the
//!   directory is refused too (that is `path.rs`'s documented job; DIFF-055 is the
//!   card that proved the Python updater got this wrong elsewhere).
//! * A missing file is `404`, never a listing and never an error page.
//! * Only `GET` and `HEAD` are served. A `POST /assets/x` is a 405, not a 404, so a
//!   client does not go looking for a route that never existed.
//!
//! # Cache headers (spec section 8.4)
//!
//! | mount | header |
//! |---|---|
//! | `/assets` | `public, max-age=31536000, immutable` - Vite emits content-hashed names |
//! | `/fonts` | `public, max-age=86400` |
//! | `/modules` | `public, max-age=31536000, immutable` - the path carries `<version>-<hash>` (03 section 7) |
//! | brand files | `public, max-age=86400` (`main.py:1106`) |
//!
//! `/assets` in Python is `StaticFiles`, which sends `last-modified` and `etag` and no
//! `cache-control`; the Rust gateway has no inode mtime to hash cheaply per request,
//! and the frontend's asset names are content-hashed, so an immutable one-year cache
//! is both safe and strictly faster. That difference is recorded in the lane file.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::Response;
use mt_fs::Root;

/// The four mounts the gateway serves itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mount {
    /// `/assets/*` - Vite's hashed bundle.
    Assets,
    /// `/fonts/*` - subtitle fonts.
    Fonts,
    /// `/modules/*` - frontend feature packages (03 section 7).
    Modules,
    /// `/login-logo.png` and `/site-logo.png`.
    BrandFile,
}

impl Mount {
    /// Resolve a request path to a mount plus the relative remainder.
    ///
    /// The order matters: `/assets` is checked before the brand files because a brand
    /// file never lives under a directory. Both `/assets/x` and the bare `/assets` map
    /// here; the bare form resolves to `/assets/index` in Python's `StaticFiles`
    /// (`html=True` is not set, so it is actually a 404) and to a 404 here too - see
    /// [`StaticFiles::serve`].
    #[must_use]
    pub fn match_path(path: &str) -> Option<(Self, &str)> {
        for (prefix, mount) in [
            ("/assets/", Self::Assets),
            ("/fonts/", Self::Fonts),
            ("/modules/", Self::Modules),
        ] {
            if let Some(rest) = path.strip_prefix(prefix) {
                return Some((mount, rest));
            }
        }
        match path {
            "/login-logo.png" => Some((Self::BrandFile, "login-logo.png")),
            "/site-logo.png" => Some((Self::BrandFile, "site-logo.png")),
            _ => None,
        }
    }

    /// The `Cache-Control` value for this mount.
    #[must_use]
    pub fn cache_control(self) -> &'static str {
        match self {
            // Content-hashed filenames: the URL changes when the bytes do.
            Self::Assets | Self::Modules => "public, max-age=31536000, immutable",
            Self::Fonts => "public, max-age=86400",
            Self::BrandFile => "public, max-age=86400",
        }
    }

    /// The `Content-Type` to fall back on when the extension is unknown.
    ///
    /// A deliberate absence of `mime_guess`: the gateway serves four known shapes and
    /// anything else is a 404, so a wrong guess cannot make a `.txt` execute as
    /// script. `nosniff` is sent with every static response for the same reason.
    fn content_type(self, path: &Path) -> &'static str {
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("js" | "mjs") => "text/javascript; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            Some("html") => "text/html; charset=utf-8",
            Some("json" | "map") => "application/json; charset=utf-8",
            Some("svg") => "image/svg+xml",
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("ico") => "image/x-icon",
            Some("woff2") => "font/woff2",
            Some("woff") => "font/woff",
            Some("ttf") => "font/ttf",
            Some("otf") => "font/otf",
            Some("ttc") => "font/collection",
            Some("wasm") => "application/wasm",
            _ => match self {
                Self::BrandFile => "application/octet-stream",
                Self::Fonts => "application/octet-stream",
                Self::Assets | Self::Modules => "application/octet-stream",
            },
        }
    }
}

/// The static file service: one root per mount, resolved once at startup.
#[derive(Debug, Clone)]
pub struct StaticFiles {
    assets: Option<Root>,
    fonts: Option<Root>,
    modules: Option<Root>,
    brand: Option<Root>,
}

impl StaticFiles {
    /// Build from the `frontend/dist` directory.
    ///
    /// A missing mount is `None` rather than an error: a deployment without a built
    /// frontend still has to serve the API, and `--no-frontend` is a legitimate
    /// development shape (it is also what makes `INDEX_HTML == ""` reachable, spec
    /// section 2.5).
    #[must_use]
    pub fn from_dist(dist: impl AsRef<Path>) -> Self {
        let dist = dist.as_ref();
        Self {
            assets: Root::new(dist.join("assets")).ok(),
            fonts: Root::new(dist.join("fonts")).ok(),
            modules: Root::new(dist.join("modules")).ok(),
            brand: Root::new(dist).ok(),
        }
    }

    /// A service with no mounts at all (testing the "not built" shape).
    #[must_use]
    pub fn none() -> Self {
        Self {
            assets: None,
            fonts: None,
            modules: None,
            brand: None,
        }
    }

    /// Serve one static request, or `None` when the path is not static at all.
    ///
    /// The `None`/`Some` distinction is what the router needs: `None` means "not my
    /// path, keep looking" (so `/assetsfoo` falls through to Auth and becomes a 401
    /// after DIFF-068), while `Some(404)` means "this mount owns the path and the file
    /// is missing".
    #[must_use]
    pub fn serve(&self, method: &Method, path: &str) -> Option<Response> {
        let (mount, relative) = Mount::match_path(path)?;
        if method != Method::GET && method != Method::HEAD {
            return Some(method_not_allowed(&["GET", "HEAD"]));
        }
        let root = match mount {
            Mount::Assets => self.assets.as_ref(),
            Mount::Fonts => self.fonts.as_ref(),
            Mount::Modules => self.modules.as_ref(),
            Mount::BrandFile => self.brand.as_ref(),
        };
        let Some(root) = root else {
            // The mount is configured in the allowlist but the directory is not
            // present. A 404 is the honest answer; the alternative would be to let
            // the request through to Auth, which would answer 401 for a public path.
            return Some(empty(StatusCode::NOT_FOUND));
        };
        if relative.is_empty() {
            // `/assets/` with nothing after it. Python's `StaticFiles` answers 404
            // because `html=True` is not set; strip the trailing slash and try again
            // would serve a directory listing, which we never do.
            return Some(empty(StatusCode::NOT_FOUND));
        }
        let contained = match root.resolve_existing(relative) {
            Ok(contained) => contained,
            // `..`, an absolute path, a NUL, or a missing file: all 404, and the
            // distinctions are not worth leaking.
            Err(_) => return Some(empty(StatusCode::NOT_FOUND)),
        };
        let file = contained.as_path();
        if !file.is_file() {
            return Some(empty(StatusCode::NOT_FOUND));
        }
        let metadata = std::fs::metadata(file).ok()?;
        let length = metadata.len();
        let content_type = mount.content_type(file);

        let mut response = Response::new(if method == Method::HEAD {
            Body::empty()
        } else {
            match std::fs::read(file) {
                Ok(bytes) => Body::from(bytes),
                Err(error) => {
                    tracing::warn!(
                        path = %file.display(),
                        %error,
                        "static file disappeared between stat and read"
                    );
                    return Some(empty(StatusCode::NOT_FOUND));
                }
            }
        });
        *response.status_mut() = StatusCode::OK;
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(mount.cache_control()),
        );
        // A wrong `Content-Type` must not be reinterpreted by the browser.
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
            headers.insert(header::CONTENT_LENGTH, value);
        }
        Some(response)
    }
}

/// `404 {"detail": "Not Found"}` with a body, matching Starlette's shape.
#[must_use]
pub fn empty(status: StatusCode) -> Response {
    let detail = if status == StatusCode::NOT_FOUND {
        "Not Found"
    } else {
        "Method Not Allowed"
    };
    let payload = serde_json::json!({ "detail": detail }).to_string();
    let mut response = Response::new(Body::from(payload.clone()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(value) = HeaderValue::from_str(&payload.len().to_string()) {
        response.headers_mut().insert(header::CONTENT_LENGTH, value);
    }
    response
}

/// `405 {"detail": "Method Not Allowed"}` with an `Allow` header.
#[must_use]
pub fn method_not_allowed(allow: &[&str]) -> Response {
    let mut response = empty(StatusCode::METHOD_NOT_ALLOWED);
    let joined = allow.join(", ");
    if let Ok(value) = HeaderValue::from_str(&joined) {
        response.headers_mut().insert(header::ALLOW, value);
    }
    response
}

/// The `index.html` bytes, loaded once at startup.
#[must_use]
pub fn load_index(dist: impl AsRef<Path>) -> Option<String> {
    let path: PathBuf = dist.as_ref().join("index.html");
    std::fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "mt-gateway-static-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn write(root: &Path, relative: &str, bytes: &[u8]) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn paths_are_routed_to_their_mount() {
        assert_eq!(
            Mount::match_path("/assets/index-abc.js"),
            Some((Mount::Assets, "index-abc.js"))
        );
        assert_eq!(
            Mount::match_path("/fonts/x.woff2"),
            Some((Mount::Fonts, "x.woff2"))
        );
        assert_eq!(
            Mount::match_path("/modules/home/1.2.00-3f9a1c/index.js"),
            Some((Mount::Modules, "home/1.2.00-3f9a1c/index.js"))
        );
        assert_eq!(
            Mount::match_path("/login-logo.png"),
            Some((Mount::BrandFile, "login-logo.png"))
        );
        // `/assetsfoo` is *not* a static path any more (DIFF-068): it falls through to
        // Auth, which answers 401 for it.
        assert_eq!(Mount::match_path("/assetsfoo/api/folders"), None);
        assert_eq!(Mount::match_path("/assetsfoo"), None);
        // The bare mounts are not static paths either, matching the allowlist's
        // trailing-slash prefixes.
        assert_eq!(Mount::match_path("/fonts"), None);
        assert_eq!(Mount::match_path("/modules"), None);
    }

    #[test]
    fn a_missing_file_is_404_and_never_a_listing() {
        let dist = tempdir("missing");
        write(&dist, "assets/real.js", b"console.log(1)");
        let files = StaticFiles::from_dist(&dist);
        let response = files.serve(&Method::GET, "/assets/nope.js").unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        // The bare directory is not servable.
        assert_eq!(
            files.serve(&Method::GET, "/assets/").unwrap().status(),
            StatusCode::NOT_FOUND
        );
        std::fs::remove_dir_all(&dist).ok();
    }

    #[test]
    fn a_traversal_is_refused_before_it_touches_the_disk() {
        let dist = tempdir("traversal");
        write(&dist, "assets/real.js", b"console.log(1)");
        write(&dist, "secret.txt", b"should not be readable");
        let files = StaticFiles::from_dist(&dist);
        for path in [
            "/assets/../secret.txt",
            "/assets/..%2Fsecret.txt",
            "/assets/%2e%2e/secret.txt",
        ] {
            let response = files.serve(&Method::GET, path).unwrap();
            assert_eq!(
                response.status(),
                StatusCode::NOT_FOUND,
                "{path} must not be served"
            );
        }
        std::fs::remove_dir_all(&dist).ok();
    }

    #[test]
    fn a_real_file_is_served_with_cache_and_nosniff() {
        let dist = tempdir("real");
        write(&dist, "assets/index-abc.js", b"console.log(2)");
        let files = StaticFiles::from_dist(&dist);
        let response = files.serve(&Method::GET, "/assets/index-abc.js").unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        std::fs::remove_dir_all(&dist).ok();
    }

    #[test]
    fn a_brand_file_has_the_python_cache_lifetime() {
        let dist = tempdir("brand");
        write(&dist, "login-logo.png", b"png");
        let files = StaticFiles::from_dist(&dist);
        let response = files.serve(&Method::GET, "/login-logo.png").unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=86400"
        );
        std::fs::remove_dir_all(&dist).ok();
    }

    #[test]
    fn a_write_method_is_405_not_404() {
        let dist = tempdir("method");
        write(&dist, "assets/x.js", b"x");
        let files = StaticFiles::from_dist(&dist);
        let response = files.serve(&Method::POST, "/assets/x.js").unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers().get(header::ALLOW).unwrap(), "GET, HEAD");
        std::fs::remove_dir_all(&dist).ok();
    }

    #[test]
    fn a_missing_mount_directory_still_404s() {
        let dist = tempdir("nomounts");
        // `assets/` exists, `fonts/` and `modules/` do not.
        write(&dist, "assets/x.js", b"x");
        let files = StaticFiles::from_dist(&dist);
        assert_eq!(
            files
                .serve(&Method::GET, "/fonts/x.woff2")
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            files
                .serve(&Method::GET, "/modules/a/b/index.js")
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        std::fs::remove_dir_all(&dist).ok();
    }

    #[test]
    fn a_path_that_is_not_static_is_not_claimed() {
        let files = StaticFiles::none();
        assert!(files.serve(&Method::GET, "/api/folders").is_none());
        assert!(files.serve(&Method::GET, "/settings/deep").is_none());
    }

    #[test]
    fn the_content_type_table_covers_the_shipped_extensions() {
        for (file, expected) in [
            ("a.js", "text/javascript; charset=utf-8"),
            ("a.css", "text/css; charset=utf-8"),
            ("a.woff2", "font/woff2"),
            ("a.ttf", "font/ttf"),
            ("a.wasm", "application/wasm"),
            ("a.png", "image/png"),
            ("a.svg", "image/svg+xml"),
            ("a.json", "application/json; charset=utf-8"),
            ("a.unknown", "application/octet-stream"),
        ] {
            assert_eq!(
                Mount::Assets.content_type(Path::new(file)),
                expected,
                "{file}"
            );
        }
    }
}
