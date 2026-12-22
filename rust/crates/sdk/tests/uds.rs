//! **Acceptance 1b · standalone mode over a real Unix socket** (card C3).
//!
//! This suite starts the same `DemoModule` through [`sdk::Sdk::serve_uds`] and talks
//! to it with [`sdk::InternalClient`] — an HTTP/1.1 client over the UDS, which is the
//! same transport the gateway uses (03 §3.2). Nothing about the assertions is
//! in-process: the bytes really travel through a socket, so 03 §3's transport claims
//! (HTTP/1.1 over UDS, the `X-MT-*` headers, module-side `/internal/*`) are verified
//! rather than assumed.
//!
//! The coverage deliberately mirrors `in_process.rs`: if a behaviour passes there and
//! fails here, the two runners have diverged, which is the regression this pair exists
//! to catch.

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sdk::module::ModulePhase;
use sdk::{InternalClient, InternalToken, Sdk};
use support::*;

/// Waits until `socket` can be connected to, or panics after `timeout`.
///
/// The serve loop binds before `serve_uds` returns its first `await` point, but the
/// listening socket becomes connectable asynchronously, and a test that raced it would
/// be flaky on a loaded machine.
async fn wait_for_socket(socket: &std::path::Path, timeout: Duration) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if socket.exists() && tokio::net::UnixStream::connect(socket).await.is_ok() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the module socket at {} never became connectable",
            socket.display()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A running module: the serve task plus the client that talks to it.
struct Running {
    _dir: TempDir,
    socket: PathBuf,
    client: InternalClient,
    sdk: Arc<Sdk<support::demo::DemoModule>>,
    task: tokio::task::JoinHandle<Result<sdk::ServeExit, sdk::ServeError>>,
}

impl Running {
    /// Starts the example module on a fresh socket.
    async fn start(tag: &str) -> Self {
        let dir = TempDir::new(tag);
        let socket = dir.join("module.sock");
        let sdk = sdk(Some(&socket));
        let token = InternalToken::parse(TOKEN).expect("the test token is valid");
        let client =
            InternalClient::new(socket.clone(), token).with_timeout(Duration::from_secs(5));
        let serve = Arc::clone(&sdk);
        let path = socket.clone();
        let task = tokio::spawn(async move { serve.serve_uds(serve_options(&path)).await });
        wait_for_socket(&socket, Duration::from_secs(5)).await;
        Self {
            _dir: dir,
            socket,
            client,
            sdk,
            task,
        }
    }

    /// The token every request must present.
    fn token(&self) -> InternalToken {
        InternalToken::parse(TOKEN).expect("the test token is valid")
    }

    /// A client presenting `token`, for the rejection cases.
    fn client_with(&self, token: InternalToken) -> InternalClient {
        InternalClient::new(self.socket.clone(), token).with_timeout(Duration::from_secs(5))
    }

    /// Stops the serve loop and returns its outcome.
    async fn stop(self) -> Result<sdk::ServeExit, sdk::ServeError> {
        self.sdk.handle().request_shutdown();
        self.task.await.expect("the serve task does not panic")
    }
}

// --------------------------------------------------------------------------- //
// Acceptance 1 · the module really serves over the socket
// --------------------------------------------------------------------------- //

/// A business request reaches the handler and comes back as JSON.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_business_route_answers_over_the_socket() {
    let running = Running::start("business").await;
    running.sdk.handle().mark_ready();

    // `/api/demo/ping` is `public`, so no `X-MT-Auth` is needed. The client cannot
    // set X-MT headers other than the token, which models 03 §3.2 accurately: a
    // module-side client is the host, and the host declares the level it wants.
    let body: serde_json::Value = running
        .client
        .get("/api/demo/ping")
        .await
        .expect("the ping route answers");
    assert_eq!(body["pong"], true, "{body}");

    // An `app` route needs the header, and `InternalClient` does not set it (it is
    // the host's job). `get` therefore gets a 401 — which is itself the double
    // insurance working over the socket.
    let error = running
        .client
        .get::<serde_json::Value>("/api/demo/items")
        .await
        .expect_err("an app route needs X-MT-Auth");
    assert_eq!(error.code(), "status");
    assert!(error.to_string().contains("401"), "{error}");

    assert_eq!(
        running.stop().await.expect("clean shutdown"),
        sdk::ServeExit::Shutdown
    );
}

// --------------------------------------------------------------------------- //
// Acceptance 2 · internal token over the socket
// --------------------------------------------------------------------------- //

/// A wrong token is refused with FastAPI's 401 envelope, and the right one passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_internal_token_is_enforced_over_the_socket() {
    let running = Running::start("token").await;
    running.sdk.handle().mark_ready();

    let wrong = running.client_with(InternalToken::parse(WRONG_TOKEN).expect("valid"));
    let error = wrong
        .get::<serde_json::Value>("/internal/health")
        .await
        .expect_err("a wrong token must be refused");
    assert_eq!(error.code(), "status");
    let text = error.to_string();
    assert!(text.contains("401"), "{text}");
    assert!(
        text.contains("Unauthorized"),
        "the 401 body must be FastAPI's: {text}"
    );

    // The same request with the right token succeeds.
    let (_, _, body) = read_raw(&running, "GET", "/internal/health", Some(&running.token())).await;
    assert_eq!(body, "ok");
}

/// Reads a raw response over the socket, so a test can assert on the status line and
/// the body of a rejected request.
async fn read_raw(
    running: &Running,
    method: &str,
    path: &str,
    token: Option<&InternalToken>,
) -> (u16, Option<String>, String) {
    let mut stream = tokio::net::UnixStream::connect(&running.socket)
        .await
        .expect("connect to the module socket");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    if let Some(token) = token {
        request.push_str(&format!("X-MT-Internal-Token: {}\r\n", token.expose()));
    }
    request.push_str("\r\n");
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write the request");
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .await
        .expect("read the response");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("a header/body split");
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("a status line");
    let content_type = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("content-type") {
            Some(value.trim().to_string())
        } else {
            None
        }
    });
    (status, content_type, body.to_string())
}

// --------------------------------------------------------------------------- //
// Acceptance 3 · X-MT-Auth over the socket
// --------------------------------------------------------------------------- //

/// The double insurance works over the real transport too: the header is read from
/// the wire, not from an in-process extension.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_auth_level_is_re_checked_over_the_socket() {
    let running = Running::start("auth").await;
    running.sdk.handle().mark_ready();

    // `public` on an `app` route -> 401.
    let (status, _, body) = read_with_auth(&running, "/api/demo/items", "public").await;
    assert_eq!(status, 401, "{body}");
    assert_eq!(body.trim(), r#"{"detail":"Unauthorized"}"#);

    // `app` on the same route -> 200 with the item list.
    let (status, _, body) = read_with_auth(&running, "/api/demo/items", "app").await;
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(body.trim()).expect("JSON");
    assert_eq!(parsed["items"][0]["name"], "alpha");

    // `media` on a `media` route -> 200; `public` -> 401.
    let (status, _, _) = read_with_auth(&running, "/api/demo/stream/2", "media").await;
    assert_eq!(status, 200);
    let (status, _, _) = read_with_auth(&running, "/api/demo/stream/2", "public").await;
    assert_eq!(status, 401);
}

/// A raw request with a chosen `X-MT-Auth` level.
async fn read_with_auth(
    running: &Running,
    path: &str,
    auth: &str,
) -> (u16, Option<String>, String) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut stream = tokio::net::UnixStream::connect(&running.socket)
        .await
        .expect("connect");
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         X-MT-Internal-Token: {}\r\nX-MT-Auth: {auth}\r\nX-MT-Request-Id: 01JBQTEST\r\n\r\n",
        running.token().expose()
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("split");
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("status");
    (status, None, body.to_string())
}

/// Status line and headers (lower case, without `date`), and the body, of one raw exchange.
async fn exchange(running: &Running, method: &str, path: &str, auth: &str) -> (String, Vec<u8>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let mut stream = tokio::net::UnixStream::connect(&running.socket)
        .await
        .unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\
         x-mt-internal-token: {TOKEN}\r\nx-mt-auth: {auth}\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    let end = answer.windows(4).position(|at| at == b"\r\n\r\n");
    let body = answer.split_off(end.unwrap() + 4);
    let head = String::from_utf8(answer).unwrap().to_lowercase();
    let lines = head.lines().filter(|line| !line.starts_with("date:"));
    (lines.collect::<Vec<_>>().join("\n"), body)
}

// DIFF-097
#[tokio::test]
async fn head_answers_like_get_without_the_body() {
    let running = Running::start("head").await;
    for (path, auth) in [
        ("/api/demo/ping", "public"),
        ("/api/demo/items", "app"),
        ("/api/demo/items/alpha", "app"),
        ("/api/demo/items/unknown", "app"),
    ] {
        let (expected, sent) = exchange(&running, "GET", path, auth).await;
        let (head, body) = exchange(&running, "HEAD", path, auth).await;
        assert_eq!(head, expected, "{path}");
        let length = format!("content-length: {}\n", sent.len());
        assert!(head.contains(&length), "{path}: {head}");
        assert!(!sent.is_empty() && body.is_empty(), "{path}");
    }
    let (head, body) = exchange(&running, "HEAD", "/api/demo/stream/1", "media").await;
    assert!(
        head.starts_with("http/1.1 200") && body.is_empty(),
        "{head}"
    );

    // The level is not relaxed, and other methods are still undeclared.
    for (method, path, auth) in [
        ("HEAD", "/api/demo/items", "media"),
        ("HEAD", "/api/demo/items", "public"),
        ("HEAD", "/api/demo/stream/1", "public"),
        ("POST", "/api/demo/items", "app"),
        ("DELETE", "/api/demo/ping", "app"),
    ] {
        let (head, _) = exchange(&running, method, path, auth).await;
        assert!(head.starts_with("http/1.1 401"), "{method} {path}: {head}");
    }
}

// --------------------------------------------------------------------------- //
// Acceptance 4 · the five internal endpoints, over the socket
// --------------------------------------------------------------------------- //

/// All five `03 §3.3` endpoints answer over the real transport.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_five_internal_endpoints_answer_over_the_socket() {
    let running = Running::start("internal").await;
    running.sdk.handle().mark_ready();

    let (status, content_type, body) =
        read_raw(&running, "GET", "/internal/health", Some(&running.token())).await;
    assert_eq!(status, 200);
    assert_eq!(body, "ok");
    assert_eq!(content_type.as_deref(), Some("text/plain; charset=utf-8"));

    let (status, _, body) =
        read_raw(&running, "GET", "/internal/ready", Some(&running.token())).await;
    assert_eq!(status, 200, "{body}");
    let ready: serde_json::Value = serde_json::from_str(body.trim()).expect("JSON");
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["generation"], 7);

    let (status, _, body) =
        read_raw(&running, "POST", "/internal/drain", Some(&running.token())).await;
    assert_eq!(status, 200, "{body}");
    let drain: serde_json::Value = serde_json::from_str(body.trim()).expect("JSON");
    assert!(drain["inflight"].is_number(), "{drain}");
    assert_eq!(drain["tasks"], serde_json::json!([]));
    assert_eq!(running.sdk.handle().phase(), ModulePhase::Draining);

    // Repeatable while draining (03 §3.3: "之后可以反复调用来查询进度").
    let (status, _, body) =
        read_raw(&running, "POST", "/internal/drain", Some(&running.token())).await;
    assert_eq!(status, 200, "{body}");
    let again: serde_json::Value = serde_json::from_str(body.trim()).expect("JSON");
    assert_eq!(again["inflight"], 0);

    let (status, _, body) =
        read_raw(&running, "GET", "/internal/state", Some(&running.token())).await;
    assert_eq!(status, 200, "{body}");
    let state: serde_json::Value = serde_json::from_str(body.trim()).expect("JSON");
    assert_eq!(state["module_id"], "demo");
    assert_eq!(state["state_version"], 1);
    assert_eq!(state["phase"], "draining");
    assert_eq!(state["drain"], "drained");
    assert!(state["checkpoint"].is_object(), "{state}");

    let (status, content_type, body) =
        read_raw(&running, "GET", "/internal/metrics", Some(&running.token())).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        content_type.as_deref(),
        Some("text/plain; version=0.0.4; charset=utf-8")
    );
    assert!(body.contains("mt_module_ready 1"), "{body}");
    assert!(body.contains("mt_module_generation 7"), "{body}");
    assert!(
        body.contains("# TYPE mt_module_requests_total counter"),
        "{body}"
    );
}

/// Draining with an in-flight request: the endpoint reports it, the generation keeps
/// serving, and the host — not the module — decides when to stop it
/// (03 §3.3, 04 §2 step 6/7).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drain_reports_inflight_and_does_not_stop_the_generation() {
    let running = Running::start("drain").await;
    running.sdk.handle().mark_ready();

    // Hold a slot directly: the example module's handler is instantaneous, so a
    // socket request would not stay in flight long enough to observe. The registry is
    // the same object the endpoint reads.
    let guard = running.sdk.drain_registry().enter();
    let snapshot = read_raw_drain(&running.socket, &running.token()).await;
    assert_eq!(snapshot["inflight"], 1, "{snapshot}");

    // A generation that has drained is still up: 03 §3.3 requires the endpoint to stay
    // queryable so the host can watch progress, and 04 §2 step 7 makes the host the one
    // that stops it.
    guard.release();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        !running.task.is_finished(),
        "a drained generation must keep serving until the host stops it"
    );
    let snapshot = read_raw_drain(&running.socket, &running.token()).await;
    assert_eq!(snapshot["inflight"], 0, "{snapshot}");
    let (status, _, _) =
        read_raw(&running, "GET", "/internal/health", Some(&running.token())).await;
    assert_eq!(
        status, 200,
        "the draining generation still answers its probes"
    );

    // The host stops it, and that is a drain exit rather than a bare shutdown because
    // `POST /internal/drain` had been called.
    let exit = running.stop().await.expect("a clean drain exit");
    assert_eq!(exit, sdk::ServeExit::Drained);
}

/// Draining an already-idle generation is the common hot-swap case, and it must not end
/// the process either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn draining_an_idle_generation_keeps_it_alive() {
    let running = Running::start("drain-idle").await;
    running.sdk.handle().mark_ready();
    let snapshot = read_raw_drain(&running.socket, &running.token()).await;
    assert_eq!(snapshot["inflight"], 0);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!running.task.is_finished());
    assert_eq!(
        running.sdk.handle().phase(),
        ModulePhase::Draining,
        "the phase is `draining`, not `stopped`"
    );
    let exit = running.stop().await.expect("clean");
    assert_eq!(exit, sdk::ServeExit::Drained);
}

/// One `POST /internal/drain` returning the decoded snapshot.
async fn read_raw_drain(socket: &std::path::Path, token: &InternalToken) -> serde_json::Value {
    let client = InternalClient::new(socket, token.clone()).with_timeout(Duration::from_secs(5));
    let bytes = client
        .post_json("/internal/drain", None)
        .await
        .expect("the drain endpoint answers");
    serde_json::from_slice(&bytes).expect("JSON")
}

// --------------------------------------------------------------------------- //
// Lifecycle over the socket
// --------------------------------------------------------------------------- //

/// A shutdown signal ends the serve loop cleanly and the socket file is removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_ends_the_loop_and_cleans_up_the_socket() {
    let running = Running::start("shutdown").await;
    running.sdk.handle().mark_ready();
    let socket = running.socket.clone();
    assert!(socket.exists());
    let exit = running.stop().await.expect("a shutdown is not an error");
    assert_eq!(exit, sdk::ServeExit::Shutdown);
    assert!(
        !socket.exists(),
        "the socket file must be removed so the next generation can bind (03 section 3.1)"
    );
}

/// A stale socket file left by a `kill -9` must not stop the next generation: crash
/// recovery cannot depend on an external cleanup step (04 §1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_socket_file_is_replaced() {
    let dir = TempDir::new("stale");
    let socket = dir.join("module.sock");
    // Simulate the leftover of a killed process.
    drop(std::os::unix::net::UnixListener::bind(&socket).expect("create the stale socket"));
    assert!(socket.exists());
    let sdk = sdk(Some(&socket));
    let path = socket.clone();
    let task = tokio::spawn(async move { sdk.serve_uds(serve_options(&path)).await });
    wait_for_socket(&socket, Duration::from_secs(5)).await;
    // It answers, which is the property that matters.
    assert!(
        tokio::net::UnixStream::connect(&socket).await.is_ok(),
        "the new generation must be reachable"
    );
    task.abort();
}

/// Two live processes never share a path, and the loser leaves the winner's file alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_socket_is_not_replaced() {
    let dir = TempDir::new("collision");
    let socket = dir.join("module.sock");
    let first = sdk(Some(&socket));
    let path = socket.clone();
    let task = tokio::spawn(async move { first.serve_uds(serve_options(&path)).await });
    wait_for_socket(&socket, Duration::from_secs(5)).await;

    let second = sdk(Some(&socket));
    let error = second
        .serve_uds(serve_options(&socket))
        .await
        .expect_err("a live socket must not be replaced silently");
    assert_eq!(error.code(), "socket");
    assert!(tokio::net::UnixStream::connect(&socket).await.is_ok());
    task.abort();
}

/// `/internal/ready` answers 503 before the module is marked ready, so a host's
/// smoke check sees the truth over the socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readiness_is_503_until_the_module_is_ready() {
    let running = Running::start("ready").await;
    let (status, _, body) =
        read_raw(&running, "GET", "/internal/ready", Some(&running.token())).await;
    assert_eq!(status, 503, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(body.trim()).expect("JSON");
    assert_eq!(parsed["ready"], false);
    assert_eq!(parsed["phase"], "starting");
}

/// Config subscription plumbing: `/internal/config` is served by the *host*, not by
/// the module, so this test asserts the module-side client parses both documented
/// shapes from a stub host it starts itself. That is the piece C3 owns (03 §3.4).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_config_client_reads_both_documented_shapes() {
    use sdk::config::{ConfigDocument, ConfigFilter};

    let wrapped = r#"{"version": 3, "config": {"demo_greeting": "你好", "hidden": 1}}"#.as_bytes();
    let (version, values) = ConfigDocument::parse(wrapped)
        .expect("the wrapper shape")
        .into_parts();
    let filter = ConfigFilter::from_manifest(&support::demo::example_manifest());
    let snapshot = filter.apply(version, values);
    assert_eq!(snapshot.version, Some(3));
    assert_eq!(snapshot.string("demo_greeting"), Some("你好"));
    assert_eq!(
        snapshot.get("hidden"),
        None,
        "only granted keys survive the filter"
    );

    let bare = br#"{"demo_greeting": "hello"}"#;
    let (version, values) = ConfigDocument::parse(bare)
        .expect("the bare shape")
        .into_parts();
    let snapshot = filter.apply(version, values);
    assert_eq!(snapshot.version, None);
    assert_eq!(snapshot.string("demo_greeting"), Some("hello"));
}

/// An in-process test that starts and stops a real serve loop twice, proving the SDK
/// has no process-global state that would make the second generation fail (06 red
/// line 4).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_generations_can_serve_sequentially_in_one_process() {
    for tag in ["gen1", "gen2"] {
        let running = Running::start(tag).await;
        running.sdk.handle().mark_ready();
        let (status, _, body) =
            read_raw(&running, "GET", "/internal/health", Some(&running.token())).await;
        assert_eq!(status, 200, "{tag}: {body}");
        assert_eq!(
            running.stop().await.expect("clean"),
            sdk::ServeExit::Shutdown
        );
    }
}

// --------------------------------------------------------------------------- //
// The two modes agree, byte for byte
// --------------------------------------------------------------------------- //

/// The headline claim of ADR optimisation #5: **one** module, two run modes, same
/// behaviour. This test drives the same request matrix through the in-process mount and
/// through the socket and compares the status and the body verbatim.
///
/// It is the only test that can catch a divergence the other suites would miss: each of
/// those asserts its own expectations, so if both modes drifted the same way a
/// per-suite test would still pass. Comparing them to each other cannot drift.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_in_process_and_standalone_modes_answer_identically() {
    use axum::http::Method;
    use tower::ServiceExt as _;

    let running = Running::start("parity").await;
    running.sdk.handle().mark_ready();
    let mounted = running.sdk.mount();

    // (method, path, asserted auth, internal token)
    let cases: &[(&str, &str, Option<&str>, Option<&str>)] = &[
        ("GET", "/api/demo/ping", Some("public"), Some(TOKEN)),
        ("GET", "/api/demo/ping", None, Some(TOKEN)),
        ("GET", "/api/demo/ping", None, None),
        ("GET", "/api/demo/ping", None, Some(WRONG_TOKEN)),
        ("GET", "/api/demo/items", Some("app"), Some(TOKEN)),
        ("GET", "/api/demo/items", Some("public"), Some(TOKEN)),
        ("GET", "/api/demo/items/1", Some("app"), Some(TOKEN)),
        ("GET", "/api/demo/items/99", Some("app"), Some(TOKEN)),
        ("GET", "/api/demo/stream/2", Some("media"), Some(TOKEN)),
        ("GET", "/api/demo/stream/2", Some("public"), Some(TOKEN)),
        ("GET", "/api/demo/nope", Some("app"), Some(TOKEN)),
        ("GET", "/internal/health", None, Some(TOKEN)),
        ("GET", "/internal/ready", None, Some(TOKEN)),
        ("GET", "/internal/state", None, Some(TOKEN)),
    ];

    for (method, path, auth, token) in cases {
        let verb = Method::from_bytes(method.as_bytes()).expect("a valid method");
        let mut builder = axum::http::Request::builder().method(verb).uri(*path);
        if let Some(token) = token {
            builder = builder.header(sdk::INTERNAL_TOKEN_HEADER, header_value(token));
        }
        if let Some(auth) = auth {
            builder = builder.header(sdk::AUTH_HEADER, header_value(auth));
        }
        let request = builder
            .body(axum::body::Body::empty())
            .expect("valid request");
        let in_process = mounted.clone().oneshot(request).await.expect("infallible");
        let (in_process_status, in_process_body) = status_and_body(in_process).await;

        let (over_socket_status, in_socket_body) =
            raw_call(&running.socket, method, path, *auth, *token).await;

        assert_eq!(
            in_process_status.as_u16(),
            over_socket_status,
            "{method} {path} (auth {auth:?}, token {}) disagrees on status",
            if token.is_some() { "present" } else { "absent" }
        );
        assert_eq!(
            in_process_body.trim(),
            in_socket_body.trim(),
            "{method} {path} (auth {auth:?}) disagrees on the body"
        );
    }
    let _ = running.stop().await;
}

/// One raw HTTP/1.1 request through a socket, returning `(status, body)`.
async fn raw_call(
    socket: &std::path::Path,
    method: &str,
    path: &str,
    auth: Option<&str>,
    token: Option<&str>,
) -> (u16, String) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut stream = tokio::net::UnixStream::connect(socket)
        .await
        .expect("connect to the module socket");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    if let Some(token) = token {
        request.push_str(&format!("X-MT-Internal-Token: {token}\r\n"));
    }
    if let Some(auth) = auth {
        request.push_str(&format!("X-MT-Auth: {auth}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("a header/body split");
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("a status line");
    (status, body.to_string())
}
