//! Shared helpers for the two acceptance suites.
//!
//! `in_process.rs` and `uds.rs` must exercise **the same module through the same
//! layer stack**, so everything a test needs to build it lives here. If the helpers
//! drift apart, the C3 acceptance claim ("the example module passes in both modes")
//! stops meaning anything, so both suites call these functions and nothing else.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use sdk::demo::{example_manifest, DemoModule};
use sdk::{headers, ModuleContext, ModuleManifest, Sdk, ServeOptions};
use tower::ServiceExt as _;

/// The token every test presents unless it is deliberately testing a rejection.
pub const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A second, valid-looking token that must never be accepted.
pub const WRONG_TOKEN: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

/// The manifest the example module ships (03 §2).
pub fn manifest() -> ModuleManifest {
    example_manifest()
}

/// A context with `MT_SOCKET` pointed at `socket`.
pub fn context(socket: Option<&Path>) -> ModuleContext {
    let token = sdk::InternalToken::parse(TOKEN).expect("the test token is 64 hex characters");
    let mut context = ModuleContext::new("demo", 7, token);
    if let Some(socket) = socket {
        context = context.with_socket(socket.to_path_buf());
    }
    context
}

/// Builds an SDK around a fresh `DemoModule`.
pub fn sdk(socket: Option<&Path>) -> Arc<Sdk<DemoModule>> {
    let module = DemoModule::shared(manifest());
    Arc::new(Sdk::new(module, context(socket)).expect("the example module mounts"))
}

/// Builds a request with the headers the gateway injects (03 §3.2).
pub fn request(method: Method, uri: &str, auth: Option<sdk::Auth>) -> axum::http::Request<Body> {
    request_with(method, uri, auth, Some(TOKEN))
}

/// Builds a request, letting a test choose the token (`None` = header absent).
pub fn request_with(
    method: Method,
    uri: &str,
    auth: Option<sdk::Auth>,
    token: Option<&str>,
) -> axum::http::Request<Body> {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(
            headers::INTERNAL_TOKEN_HEADER,
            HeaderValue::from_str(token).expect("a hex token is a valid header value"),
        );
    }
    if let Some(auth) = auth {
        builder = builder.header(
            headers::AUTH_HEADER,
            HeaderValue::from_str(auth.as_str()).expect("an auth level is a valid header value"),
        );
    }
    builder.body(Body::empty()).expect("valid request")
}

/// Collects a response's status, content type and body text.
pub async fn read(response: Response) -> (StatusCode, Option<String>, String) {
    let status = response.status();
    let content_type = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("the test bodies are small");
    (
        status,
        content_type,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// Collects a response's status and body text.
pub async fn status_and_body(response: Response) -> (StatusCode, String) {
    let (status, _, body) = read(response).await;
    (status, body)
}

/// The body text of a JSON response.
pub async fn json_body(response: Response) -> serde_json::Value {
    let (status, body) = status_and_body(response).await;
    assert!(status.is_success(), "expected a 2xx, got {status}: {body}");
    serde_json::from_str(&body).unwrap_or_else(|error| panic!("not JSON ({error}): {body}"))
}

/// Parses a header value into a `HeaderValue`, for a caller building its own request.
pub fn header_value(text: &str) -> HeaderValue {
    HeaderValue::from_str(text).expect("valid header value")
}

/// Adds the internal token to a header map.
pub fn with_token(mut headers: HeaderMap) -> HeaderMap {
    headers.insert(headers::INTERNAL_TOKEN_HEADER, header_value(TOKEN));
    headers
}

/// The five `03 §3.3` endpoints, as `(method, path)`.
pub const INTERNAL_ENDPOINTS: &[(&str, &str)] = &[
    ("GET", "/internal/health"),
    ("GET", "/internal/ready"),
    ("POST", "/internal/drain"),
    ("GET", "/internal/state"),
    ("GET", "/internal/metrics"),
];

/// A socket path inside a unique temporary directory.
///
/// `std::env::temp_dir` plus a counter avoids a `tempfile` dependency; the directory
/// is removed by [`TempDir`] on drop. UDS paths are limited to ~104 bytes on macOS,
/// so the name is kept short.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique directory under the system temp dir.
    ///
    /// # Panics
    ///
    /// Panics if the directory cannot be created, which is an environment problem
    /// the test cannot proceed past.
    pub fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("mt-sdk-{tag}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create the test directory");
        Self { path }
    }

    /// A path inside the directory.
    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// The directory itself.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Best effort: a failed cleanup must not fail a passing test.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Serve options pointing at `socket`, with the socket file removed on drop.
pub fn serve_options(socket: &Path) -> ServeOptions {
    ServeOptions::new(socket)
}

/// Sends one request through the in-process mount.
pub async fn oneshot(mounted: &sdk::Mounted, request: axum::http::Request<Body>) -> Response {
    mounted
        .clone()
        .oneshot(request)
        .await
        .expect("a mounted module is infallible")
}

/// The router behind a mount, for a test that needs to build its own service.
pub fn router_of(mounted: &sdk::Mounted) -> axum::Router {
    mounted.router().clone()
}

/// Uses an `axum::extract::Request` alias in signatures without importing it twice.
pub type HttpRequest = Request<Body>;
