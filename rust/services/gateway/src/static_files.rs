//! Static files: `/assets/*`, `/fonts/*`, `/modules/*` and the two brand images.
//!
//! These are the only requests that reach the filesystem without a credential. Files are
//! opened one path segment at a time below the directory that was opened at startup and no
//! symbolic link is followed, so nothing outside `dist` can be served.
//!
//! `cargo xtask bundle` puts `<file>.gz` next to what is worth compressing. That copy is sent
//! as it is, which costs no encoder. It has no address of its own.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::Response;
use rustix::fs::{Mode, OFlags};

/// The addresses the gateway serves from `dist`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mount {
    /// `/assets/*`: the frontend bundle.
    Assets,
    /// `/fonts/*`: subtitle fonts.
    Fonts,
    /// `/modules/*`: frontend feature packages.
    Modules,
    /// `/login-logo.png` and `/site-logo.png`.
    BrandFile,
}

impl Mount {
    /// The mount that owns a normalised path. `/assetsfoo` and a bare `/fonts` belong to none.
    #[must_use]
    pub fn match_path(path: &str) -> Option<Self> {
        for (prefix, mount) in [
            ("/assets/", Self::Assets),
            ("/fonts/", Self::Fonts),
            ("/modules/", Self::Modules),
        ] {
            if path.starts_with(prefix) {
                return Some(mount);
            }
        }
        crate::allowlist::PUBLIC_FRONTEND_PATHS
            .contains(&path)
            .then_some(Self::BrandFile)
    }

    /// Names with a content hash never change. The package manifest and anything else directly
    /// under `/modules` must be read again after an update.
    fn cache_control(self, path: &str) -> &'static str {
        match self {
            Self::Assets => "public, max-age=31536000, immutable",
            // `/modules/<id>/<version>-<hash>/…`
            Self::Modules if path.split('/').count() > 4 => "public, max-age=31536000, immutable",
            Self::Modules => "no-store",
            Self::Fonts | Self::BrandFile => "public, max-age=86400",
        }
    }
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map_or("", |(_, extension)| extension) {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "ttc" => "font/collection",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// The opened `dist` directory.
#[derive(Debug, Clone, Default)]
pub struct StaticFiles {
    root: Option<Arc<File>>,
}

impl StaticFiles {
    /// Open `dist`. An absent directory leaves a gateway that serves only the API.
    #[must_use]
    pub fn from_dist(dist: &Path) -> Self {
        let root = File::open(dist)
            .and_then(|root| {
                if root.metadata()?.is_dir() {
                    Ok(root)
                } else {
                    Err(std::io::ErrorKind::NotADirectory.into())
                }
            })
            .inspect_err(|error| {
                tracing::warn!(%error, dist = %dist.display(), "cannot open the frontend files");
            });
        Self {
            root: root.ok().map(Arc::new),
        }
    }

    /// No frontend.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// The text of `index.html`.
    #[must_use]
    pub fn index(&self) -> Option<String> {
        let mut html = String::new();
        self.open("/index.html")?.0.read_to_string(&mut html).ok()?;
        Some(html)
    }

    /// Open a regular file by its normalised path.
    fn open(&self, path: &str) -> Option<(File, u64)> {
        let mut directory = self.root.clone()?;
        let mut segments = path.strip_prefix('/')?.split('/').peekable();
        while let Some(segment) = segments.next() {
            if matches!(segment, "" | "." | "..") {
                return None;
            }
            let last = segments.peek().is_none();
            let kind = if last {
                // Opening a named pipe would otherwise wait for a writer.
                OFlags::NONBLOCK
            } else {
                OFlags::DIRECTORY
            };
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | kind;
            let opened = rustix::fs::openat(&*directory, segment, flags, Mode::empty()).ok()?;
            let opened = File::from(opened);
            if last {
                let metadata = opened.metadata().ok()?;
                return metadata.is_file().then_some((opened, metadata.len()));
            }
            directory = Arc::new(opened);
        }
        None
    }

    /// Serve one request, or `None` when the path belongs to no mount. `gzip` says whether the
    /// client takes the compressed copy. Reads from disk.
    #[must_use]
    pub fn serve(&self, method: &Method, path: &str, gzip: bool) -> Option<Response> {
        let mount = Mount::match_path(path)?;
        if method != Method::GET && method != Method::HEAD {
            return Some(method_not_allowed("GET, HEAD"));
        }
        if path.ends_with(".gz") {
            return Some(empty(StatusCode::NOT_FOUND));
        }
        let copy = gzip.then(|| self.open(&format!("{path}.gz"))).flatten();
        let encoded = copy.is_some();
        let Some((mut file, mut length)) = copy.or_else(|| self.open(path)) else {
            return Some(empty(StatusCode::NOT_FOUND));
        };
        let mut body = Body::empty();
        if method == Method::GET {
            let mut bytes = Vec::with_capacity(usize::try_from(length).unwrap_or_default());
            if let Err(error) = file.read_to_end(&mut bytes) {
                tracing::warn!(path, %error, "cannot read a static file");
                return Some(empty(StatusCode::NOT_FOUND));
            }
            length = bytes.len() as u64;
            body = Body::from(bytes);
        }
        let mut response = Response::new(body);
        let headers = response.headers_mut();
        for (name, value) in [
            (header::CONTENT_TYPE, content_type(path)),
            (header::CACHE_CONTROL, mount.cache_control(path)),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        if encoded {
            headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        Some(response)
    }
}

/// `{"detail": "Not Found"}` or `{"detail": "Method Not Allowed"}`.
#[must_use]
pub fn empty(status: StatusCode) -> Response {
    let detail = if status == StatusCode::NOT_FOUND {
        "Not Found"
    } else {
        "Method Not Allowed"
    };
    crate::local::json_response(status, &serde_json::json!({ "detail": detail }))
}

/// `405` with an `Allow` header.
#[must_use]
pub fn method_not_allowed(allow: &'static str) -> Response {
    let mut response = empty(StatusCode::METHOD_NOT_ALLOWED);
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(allow));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Dist(PathBuf);

    impl Dist {
        fn new(tag: &str, files: &[(&str, &str)]) -> Self {
            let root = std::env::temp_dir()
                .join(format!("mt-gateway-static-{tag}-{}", std::process::id()));
            for (path, text) in files {
                let path = root.join("dist").join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            Self(root)
        }

        fn files(&self) -> StaticFiles {
            StaticFiles::from_dist(&self.0.join("dist"))
        }
    }

    impl Drop for Dist {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn status(files: &StaticFiles, path: &str) -> StatusCode {
        files.serve(&Method::GET, path, false).unwrap().status()
    }

    #[test]
    fn only_the_four_mounts_are_claimed() {
        for (path, mount) in [
            ("/assets/a.js", Some(Mount::Assets)),
            ("/fonts/x.woff2", Some(Mount::Fonts)),
            ("/modules/home/1-a/index.js", Some(Mount::Modules)),
            ("/login-logo.png", Some(Mount::BrandFile)),
            ("/assetsfoo", None),
            ("/fonts", None),
            ("/index.html", None),
            ("/api/folders", None),
        ] {
            assert_eq!(Mount::match_path(path), mount, "{path}");
        }
    }

    /// DIFF-099: what carries a content hash in its name is kept, everything else is not.
    #[test]
    fn a_file_is_served_with_its_type_and_cache_lifetime() {
        let dist = Dist::new(
            "headers",
            &[
                ("assets/index-abc.js", "js"),
                ("fonts/a.woff2", "font"),
                ("login-logo.png", "png"),
                ("modules/manifest.json", "{}"),
                ("modules/_shared/react-18.js", "js"),
                ("modules/home/1.2.00-3f9a1c/index.js", "js"),
            ],
        );
        let files = dist.files();
        let script = "text/javascript; charset=utf-8";
        let forever = "public, max-age=31536000, immutable";
        for (path, content_type, cache) in [
            ("/assets/index-abc.js", script, forever),
            ("/fonts/a.woff2", "font/woff2", "public, max-age=86400"),
            ("/login-logo.png", "image/png", "public, max-age=86400"),
            (
                "/modules/manifest.json",
                "application/json; charset=utf-8",
                "no-store",
            ),
            ("/modules/_shared/react-18.js", script, "no-store"),
            ("/modules/home/1.2.00-3f9a1c/index.js", script, forever),
        ] {
            let response = files.serve(&Method::GET, path, false).unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let headers = response.headers();
            assert_eq!(headers[header::CONTENT_TYPE], content_type, "{path}");
            assert_eq!(headers[header::CACHE_CONTROL], cache, "{path}");
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        }
    }

    #[test]
    fn a_missing_file_or_a_directory_is_404() {
        let dist = Dist::new("missing", &[("assets/deep/real.js", "js")]);
        let files = dist.files();
        for path in [
            "/assets/nope.js",
            "/assets/",
            "/assets/deep",
            "/assets/deep/real.js/x",
            "/assets/nul\0",
            "/fonts/x.woff2",
        ] {
            assert_eq!(status(&files, path), StatusCode::NOT_FOUND, "{path:?}");
        }
        assert_eq!(
            status(&StaticFiles::none(), "/assets/a.js"),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn nothing_outside_dist_is_reachable() {
        let dist = Dist::new("escape", &[("assets/real.js", "js"), ("index.html", "hi")]);
        std::fs::write(dist.0.join("secret"), "secret").unwrap();
        std::fs::create_dir(dist.0.join("outside")).unwrap();
        std::fs::write(dist.0.join("outside/secret"), "secret").unwrap();
        let assets = dist.0.join("dist/assets");
        for (target, link) in [
            (dist.0.join("secret"), "file"),
            (dist.0.join("outside"), "dir"),
            (assets.join("real.js"), "inside"),
        ] {
            std::os::unix::fs::symlink(target, assets.join(link)).unwrap();
        }
        let files = dist.files();
        for path in [
            "/assets/../../secret",
            "/assets/../index.html",
            "/assets/file",
            "/assets/dir/secret",
            "/assets/inside",
        ] {
            assert_eq!(status(&files, path), StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(status(&files, "/assets/real.js"), StatusCode::OK);
        assert_eq!(files.index().as_deref(), Some("hi"));
    }

    #[test]
    fn a_write_method_is_405() {
        let dist = Dist::new("method", &[("assets/x.js", "x")]);
        let response = dist
            .files()
            .serve(&Method::POST, "/assets/x.js", false)
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
    }

    #[test]
    fn head_has_the_length_of_the_file() {
        let dist = Dist::new("head", &[("assets/x.js", "12345")]);
        let response = dist
            .files()
            .serve(&Method::HEAD, "/assets/x.js", false)
            .unwrap();
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "5");
    }
}
