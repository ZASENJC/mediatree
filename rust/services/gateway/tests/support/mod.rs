//! Test support: a real module over a real Unix socket, and a router to drive it.
//!
//! Every integration test in this crate needs the same three things, and faking any of them
//! would weaken the test that matters:
//!
//! * **a real UDS**, because the card's graded behaviour (streaming, `Range`, disconnect
//!   propagation, per-generation sockets) is socket behaviour - an in-process `oneshot`
//!   call would prove nothing about any of it;
//! * **a real router**, driven through `oneshot`, so the layer order under test is the
//!   order the process uses;
//! * **a temp `frontend/dist`**, because `/assets` and the SPA fallback read from disk and
//!   the difference between "no index.html" and "an empty one" is a test case.
//!
//! The upstream module here is deliberately scripted rather than business-shaped: each test
//! registers the answer it wants to observe and the bytes it wants streamed, so a failure
//! points at the gateway rather than at a fixture's idea of `/api/folders`.
//!
//! `dead_code` is allowed because each integration test binary compiles this module
//! separately: a binary that never inspects `Received::header_all` would otherwise warn
//! about it, and the harness has to stay one shared file so every test drives the same
//! gateway rather than its own copy of one.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use gateway::gateway::{AuthConfig, Gateway, GatewayConfig};
use gateway::routing::{ModuleEndpoint, RoutingTable};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tower::ServiceExt;

/// The fixed PBKDF2 salt every test uses (`0xb8` repeated 16 times, the same constant as
/// `PBKDF2_SALT` in specs/auth-gateway.md section 15.1).
///
/// It matters: `hash_password` uses a random salt, so two hashes of the same password
/// produce two different token secrets. Tests that need to mint a token the gateway will
/// accept must derive it from the *same* hash, so both sides build it from this salt.
pub const TEST_SALT: [u8; 16] = [0xb8; 16];

/// The golden credentials' hash, reproducible.
#[must_use]
pub fn password_hash(password: &str) -> String {
    mt_auth::hash_password_with(password, &TEST_SALT)
}

/// The internal token every test module is started with.
pub const INTERNAL_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A temporary directory that removes itself.
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Create one under the system temp directory.
    pub fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "mt-gateway-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        Self { path }
    }

    /// The path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write a file, creating parents.
    pub fn write(&self, relative: &str, bytes: &[u8]) {
        let target = self.path.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(target, bytes).expect("write");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// One request a mock module received.
#[derive(Debug, Clone)]
pub struct Received {
    /// Method.
    pub method: String,
    /// Request target including the query.
    pub target: String,
    /// Headers, names lower-cased, in arrival order.
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
}

impl Received {
    /// One header, case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Every value of a header, in order. Used to prove there is exactly one `X-MT-Auth`.
    pub fn header_all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect()
    }
}

/// What the mock module answers.
#[derive(Debug, Clone)]
pub struct Reply {
    /// Status.
    pub status: u16,
    /// Headers, in order.
    pub headers: Vec<(String, String)>,
    /// Body bytes, written in one go.
    pub body: Vec<u8>,
    /// Body bytes written in chunks with a flush and a delay between them, to prove the
    /// gateway streams rather than buffers. When non-empty this takes precedence.
    pub chunks: Vec<Vec<u8>>,
    /// Delay before the first byte, used to exercise the header timeout.
    pub delay_ms: u64,
    /// Keep the socket open after the body without closing, so a test can observe whether
    /// the gateway closes the upstream connection when the client disconnects.
    pub hold_open_ms: u64,
}

impl Reply {
    /// A 200 JSON reply.
    pub fn json(body: &str) -> Self {
        Self::bytes(StatusCode::OK.as_u16(), "application/json", body.as_bytes())
    }

    /// A reply with an explicit status.
    pub fn status(status: u16, body: &str) -> Self {
        Self::bytes(status, "application/json", body.as_bytes())
    }

    /// A reply with an explicit content type.
    pub fn bytes(status: u16, content_type: &str, body: &[u8]) -> Self {
        Self {
            status,
            headers: vec![
                ("content-type".to_string(), content_type.to_string()),
                ("content-length".to_string(), body.len().to_string()),
            ],
            body: body.to_vec(),
            chunks: Vec::new(),
            delay_ms: 0,
            hold_open_ms: 0,
        }
    }

    /// A chunked reply: no `content-length`, `transfer-encoding: chunked`.
    pub fn chunked(mut chunks: Vec<Vec<u8>>) -> Self {
        // This constructor promises a complete HTTP message, including the last-chunk.
        chunks.push(b"0\r\n\r\n".to_vec());
        Self {
            status: 200,
            headers: vec![
                (
                    "content-type".to_string(),
                    "application/octet-stream".to_string(),
                ),
                ("transfer-encoding".to_string(), "chunked".to_string()),
            ],
            body: Vec::new(),
            chunks,
            delay_ms: 0,
            hold_open_ms: 0,
        }
    }
}

/// A scripted module listening on a real Unix socket.
#[derive(Debug)]
pub struct MockModule {
    /// The socket path, for `ModuleEndpoint`.
    pub socket: PathBuf,
    /// Every request received, in order.
    pub received: Arc<tokio::sync::Mutex<Vec<Received>>>,
    /// Set when the module sees EOF on a connection it was still holding.
    pub closed: Arc<tokio::sync::Notify>,
    /// How many connections are open right now.
    pub open: Arc<AtomicUsize>,
}

impl MockModule {
    /// Start a module that answers `reply` for every request.
    pub async fn start(directory: &Path, name: &str, reply: Reply) -> Self {
        Self::start_with(directory, name, Arc::new(move |_: &Received| reply.clone())).await
    }

    /// Start a module whose reply depends on the request.
    pub async fn start_with(
        directory: &Path,
        name: &str,
        handler: Arc<dyn Fn(&Received) -> Reply + Send + Sync>,
    ) -> Self {
        let socket = directory.join(format!("{name}.sock"));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).expect("bind");
        let received: Arc<tokio::sync::Mutex<Vec<Received>>> =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let closed = Arc::new(tokio::sync::Notify::new());
        let open = Arc::new(AtomicUsize::new(0));

        let state = (
            received.clone(),
            closed.clone(),
            open.clone(),
            handler.clone(),
        );
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (received, closed, open, handler) = state.clone();
                open.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    serve_connection(stream, received, closed, handler).await;
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });

        Self {
            socket,
            received,
            closed,
            open,
        }
    }

    /// The requests seen so far.
    pub async fn requests(&self) -> Vec<Received> {
        self.received.lock().await.clone()
    }

    /// The last request seen.
    pub async fn last(&self) -> Received {
        self.requests()
            .await
            .last()
            .cloned()
            .expect("the module received a request")
    }
}

async fn serve_connection(
    mut stream: tokio::net::UnixStream,
    received: Arc<tokio::sync::Mutex<Vec<Received>>>,
    closed: Arc<tokio::sync::Notify>,
    handler: Arc<dyn Fn(&Received) -> Reply + Send + Sync>,
) {
    let mut buffer = Vec::new();
    let head_end = loop {
        if let Some(position) = find(&buffer, b"\r\n\r\n") {
            break position;
        }
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "content-length" {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }
    // An unframed request has no body. Unknown-length upload tests use a standard Axum decoder.
    let mut body = buffer[head_end + 4..]
        .iter()
        .copied()
        .take(content_length)
        .collect::<Vec<_>>();
    while body.len() < content_length {
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => body.extend_from_slice(&chunk[..read]),
        }
    }
    let received_request = Received {
        method,
        target,
        headers,
        body,
    };
    received.lock().await.push(received_request.clone());

    let reply = handler(&received_request);
    if reply.delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(reply.delay_ms)).await;
    }
    let mut head = format!("HTTP/1.1 {} X\r\n", reply.status);
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    // A write failure means the gateway closed the upstream socket, which is the same fact
    // `closed` reports for the "hold the connection and watch for EOF" case. Both are
    // recorded, otherwise a client that hangs up mid-body would look like "no disconnect".
    if stream.write_all(head.as_bytes()).await.is_err() {
        closed.notify_one();
        return;
    }
    if reply.chunks.is_empty() {
        if !reply.body.is_empty() {
            let _ = stream.write_all(&reply.body).await;
        }
    } else {
        for chunk in &reply.chunks {
            if stream.write_all(chunk).await.is_err() {
                closed.notify_one();
                return;
            }
            if stream.flush().await.is_err() {
                closed.notify_one();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
    if stream.flush().await.is_err() {
        closed.notify_one();
        return;
    }

    if reply.hold_open_ms > 0 {
        // Hold the connection and watch for EOF: this is how a test observes that the
        // gateway closed the upstream socket when the client went away.
        let mut probe = [0u8; 64];
        match tokio::time::timeout(
            std::time::Duration::from_millis(reply.hold_open_ms),
            stream.read(&mut probe),
        )
        .await
        {
            // `notify_one` stores a permit when nobody is waiting yet, which
            // `notify_waiters` does not; the observer may subscribe after the EOF.
            Ok(Ok(0)) | Ok(Err(_)) => closed.notify_one(),
            Ok(Ok(_)) => {}
            Err(_) => {}
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// A gateway wired to one or more mock modules, plus the temp dir it lives in.
#[derive(Debug)]
pub struct Harness {
    /// The router, ready for `oneshot`.
    pub router: axum::Router,
    /// The gateway state, for assertions about its snapshots.
    pub gateway: Arc<Gateway>,
    /// The temp root (sockets, `dist`, `data`).
    pub dir: TempDir,
    /// Modules by id.
    pub modules: BTreeMap<String, MockModule>,
}

/// How to build a [`Harness`].
#[derive(Debug, Clone)]
pub struct HarnessConfig {
    /// The credentials. Default: uninitialised, i.e. DIFF-004's state.
    pub auth: AuthConfig,
    /// Write an `index.html` into a temp `frontend/dist`?
    pub index_html: Option<String>,
    /// Modules to start: `(id, reply)`.
    pub modules: Vec<(String, Reply)>,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            auth: AuthConfig::uninitialized(),
            index_html: None,
            modules: Vec::new(),
        }
    }
}

impl HarnessConfig {
    /// A configured install with the golden credentials.
    pub fn configured() -> Self {
        Self {
            auth: AuthConfig::with_hash("b8admin", password_hash("B8MatrixPass1")),
            ..Self::default()
        }
    }

    /// Add a module.
    pub fn with_module(mut self, id: &str, reply: Reply) -> Self {
        self.modules.push((id.to_string(), reply));
        self
    }

    /// Add a `frontend/dist` with an `index.html`.
    pub fn with_index(mut self, html: &str) -> Self {
        self.index_html = Some(html.to_string());
        self
    }
}

impl Harness {
    /// Build and start everything.
    pub async fn start(config: HarnessConfig) -> Self {
        let dir = TempDir::new("harness");
        std::fs::create_dir_all(dir.path().join("sockets")).unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();

        let mut modules = BTreeMap::new();
        let mut endpoints = Vec::new();
        for (index, (id, reply)) in config.modules.iter().enumerate() {
            let module = MockModule::start(&dir.path().join("sockets"), id, reply.clone()).await;
            endpoints.push(ModuleEndpoint::new(
                id,
                1 + index as u64,
                module.socket.to_string_lossy(),
            ));
            modules.insert(id.clone(), module);
        }

        let dist = match &config.index_html {
            Some(html) => {
                let dist = dir.path().join("dist");
                // Every mount is resolved once, in `StaticFiles::from_dist`, so all four
                // directories must exist before the gateway is built. A test that writes an
                // asset afterwards still works, because only the root is cached.
                for mount in ["assets", "fonts", "modules"] {
                    std::fs::create_dir_all(dist.join(mount)).unwrap();
                }
                std::fs::write(dist.join("index.html"), html).unwrap();
                Some(dist)
            }
            None => None,
        };

        let gateway = Arc::new(Gateway::new(
            GatewayConfig {
                dist_dir: dist,
                data_dir: dir.path().join("data"),
                internal_token: INTERNAL_TOKEN.to_string(),
                scheme: "http".to_string(),
                default_port: "80".to_string(),
                storaged_socket: None,
                trust_forwarded: false,
            },
            config.auth.clone(),
            RoutingTable::with_modules(endpoints),
        ));
        let router = gateway::build_router(gateway.clone());
        Self {
            router,
            gateway,
            dir,
            modules,
        }
    }

    /// Send one request and collect the whole response.
    pub async fn send(&self, request: Request<Body>) -> axum::response::Response {
        self.router
            .clone()
            .oneshot(request)
            .await
            .expect("the router is infallible")
    }

    /// A `GET` with an optional `Authorization` value.
    pub async fn get(&self, path: &str) -> (StatusCode, BTreeMap<String, String>, Vec<u8>) {
        let request = Request::builder()
            .method("GET")
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let response = self.send(request).await;
        collect(response).await
    }

    /// A request with headers.
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> (StatusCode, BTreeMap<String, String>, Vec<u8>) {
        let mut builder = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let body = body.map_or_else(Body::empty, |text| Body::from(text.to_string()));
        let response = self.send(builder.body(body).unwrap()).await;
        collect(response).await
    }

    /// The Basic header for the golden credentials.
    pub fn basic(header: &str) -> (&'static str, String) {
        ("authorization", header.to_string())
    }
}

/// Read a response into `(status, headers, body)`.
pub async fn collect(
    response: axum::response::Response,
) -> (StatusCode, BTreeMap<String, String>, Vec<u8>) {
    use http_body_util::BodyExt;
    let status = response.status();
    let headers: BTreeMap<String, String> = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body collects")
        .to_bytes()
        .to_vec();
    (status, headers, body)
}

/// `base64("user:password")`, built by hand so the test does not depend on a crate that
/// the gateway itself does not use for encoding.
#[must_use]
pub fn basic_header(user: &str, password: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let input = format!("{user}:{password}");
    let bytes = input.as_bytes();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).map_or(0, |b| u32::from(*b));
        let b2 = chunk.get(2).map_or(0, |b| u32::from(*b));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18) as usize & 0x3f] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 0x3f] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 0x3f] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 0x3f] as char
        } else {
            '='
        });
    }
    format!("Basic {out}")
}
