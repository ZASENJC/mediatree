//! Acceptance evidence for the two `mt-net` security requirements (task card C7).
//!
//! These tests use the **real** `HttpTransport` against a loopback-only HTTP server
//! that the test itself starts. Nothing leaves `127.0.0.1`, so 06 red line 13
//! ("测试中不允许访问真实网络") is respected, and the point of each test is exactly the
//! thing a fake transport cannot prove:
//!
//! 1. **`MT_NET_OFFLINE=1` refuses real connections.** The listener counts
//!    `accept()` calls; the assertion is that it records **zero** while the client
//!    returns `Offline`. This is the only honest form of that evidence - a stubbed
//!    transport would prove only that the stub was not called.
//! 2. **Redirects are followed by our code, not by `reqwest`.** The server answers
//!    `302` to a *different host name* for the same listener (`localhost` instead of
//!    `127.0.0.1`). With an allowlist of only `127.0.0.1`:
//!
//!    * if `reqwest` followed redirects itself, the request would succeed (200 with
//!      the target body) because both names reach the same socket;
//!    * with `Policy::none()` plus a per-hop check, hop two is refused by host name
//!      and the target is never requested.
//!
//!    The follow-up test allows both names and expects the 200, which proves the
//!    refusal above came from the allowlist rather than from redirects being broken.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use mt_net::{Allowlist, Client, HttpTransport, NetError, OFFLINE_ENV};

// NOTE on `MT_NET_OFFLINE` and test parallelism: `offline_mode_refuses_a_real_connection_and_opens_no_socket`
// sets the variable for the duration of one test, and Rust runs test functions in
// parallel threads of the same process, so the other tests must not depend on the
// ambient value. Every other test passes `.with_offline(false)` explicitly, and the
// control test uses `HttpTransport::new_online()`, so a race on the variable cannot
// make a passing test fail or a failing one pass. Flag *precedence* is pinned by the
// unit tests in `src/lib.rs`, which do not touch the process environment.

/// A loopback HTTP server that records how many connections it accepted.
struct LoopbackServer {
    port: u16,
    accepts: Arc<AtomicUsize>,
}

impl LoopbackServer {
    /// Start a server whose replies are produced by `respond`.
    fn start(respond: impl Fn(&str) -> String + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&accepts);

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                // A handler error means the *client* closed early (which two of these
                // tests do on purpose), not that the test failed. Swallowing it keeps
                // the server thread from panicking noisily on a normal disconnect.
                let _ = handle(stream, &respond);
            }
        });

        Self { port, accepts }
    }

    fn accepts(&self) -> usize {
        self.accepts.load(Ordering::SeqCst)
    }

    fn url(&self, host: &str, path: &str) -> String {
        format!(
            "http://{host}:{}/{}",
            self.port,
            path.trim_start_matches('/')
        )
    }
}

fn handle(stream: TcpStream, respond: &impl Fn(&str) -> String) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // Drain the headers so a keep-alive client is not left mid-request.
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();
    let response = respond(&path);
    let mut stream = stream;
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn http_response(status: &str, headers: &[(&str, &str)], body: &str) -> String {
    let mut response = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str(&format!("Content-Length: {}\r\n", body.len()));
    response.push_str("Connection: close\r\n\r\n");
    response.push_str(body);
    response
}

#[test]
fn offline_mode_refuses_a_real_connection_and_opens_no_socket() {
    // The server is up and would answer, so "no connection" cannot be explained by
    // "there was nothing to connect to".
    let server = LoopbackServer::start(|_path| http_response("200 OK", &[], "should-not-arrive"));

    std::env::set_var(OFFLINE_ENV, "1");
    // Both the transport and the client read the flag at construction, so they are
    // built after the environment is set - the production order.
    let transport = HttpTransport::new().expect("transport builds");
    assert!(transport.is_offline(), "transport must observe the flag");
    let client = Client::new(Allowlist::new(["127.0.0.1"]).unwrap(), transport);
    assert!(client.is_offline(), "client must observe the flag");

    let error = client
        .fetch(&server.url("127.0.0.1", "payload.json"))
        .expect_err("offline mode must refuse");
    std::env::remove_var(OFFLINE_ENV);

    match &error {
        NetError::Offline { url } => assert!(url.contains("127.0.0.1"), "{url}"),
        other => panic!("expected Offline, got {other:?}"),
    }

    // Give a (wrongly) connecting client a moment to show up, then assert zero.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        server.accepts(),
        0,
        "offline mode opened a socket to {}",
        server.url("127.0.0.1", "")
    );
}

#[test]
fn online_mode_reaches_the_same_server_so_the_zero_above_means_something() {
    // Negative control for the test above: without the flag the same client and the
    // same server do connect. Without this, "0 accepts" could be a broken test.
    std::env::remove_var(OFFLINE_ENV);
    let server = LoopbackServer::start(|_path| http_response("200 OK", &[], "arrived"));

    // `new_online` rather than `new`: the previous test in this binary may have
    // raced on the environment variable, and the control is about the network path,
    // not about flag precedence (which the unit tests pin).
    let transport = HttpTransport::new_online();
    assert!(!transport.is_offline());
    let client = Client::new(Allowlist::new(["127.0.0.1"]).unwrap(), transport);

    let response = client
        .with_offline(false)
        .fetch(&server.url("127.0.0.1", "ok"))
        .expect("loopback request succeeds");
    assert_eq!(response.status, 200);
    assert_eq!(response.text(), "arrived");
    assert_eq!(server.accepts(), 1);
}

#[test]
fn a_real_302_to_a_foreign_host_is_refused_before_the_second_hop() {
    // The server redirects 127.0.0.1 -> localhost on the same port. Both names hit
    // the same socket, so if reqwest followed the redirect internally we would see
    // a 200 with "target-body" and two accepted connections.
    // The port is only known after binding, so the closure reads it from a slot the
    // test fills in immediately afterwards.
    let target_slot: Arc<std::sync::Mutex<String>> = Arc::new(std::sync::Mutex::new(String::new()));
    let slot = Arc::clone(&target_slot);
    let server = LoopbackServer::start(move |path| {
        let redirect_target = slot.lock().unwrap().clone();
        if path.starts_with("/start") {
            http_response("302 Found", &[("Location", &redirect_target)], "")
        } else {
            http_response("200 OK", &[], "target-body")
        }
    });
    *target_slot.lock().unwrap() = format!("http://localhost:{}/target", server.port);

    let transport = HttpTransport::new_online();
    let client = Client::new(Allowlist::new(["127.0.0.1"]).unwrap(), transport).with_offline(false);

    let error = client
        .fetch(&server.url("127.0.0.1", "start"))
        .expect_err("a redirect to a non-allowlisted host must be refused");

    match &error {
        NetError::HostNotAllowed { host, allowed } => {
            assert_eq!(host, "localhost");
            assert_eq!(allowed, &vec!["127.0.0.1".to_string()]);
        }
        other => panic!("expected HostNotAllowed, got {other:?}"),
    }

    std::thread::sleep(Duration::from_millis(200));
    // Exactly one request: the allowlisted one. The target was never fetched.
    assert_eq!(
        server.accepts(),
        1,
        "the redirect target was contacted; reqwest followed the redirect itself"
    );
}

#[test]
fn allowing_both_hosts_lets_the_same_redirect_succeed() {
    // Positive control: proves the refusal above is the allowlist working, not
    // redirect-following being broken.
    let server_holder: Arc<std::sync::Mutex<Option<String>>> =
        Arc::new(std::sync::Mutex::new(None));
    let target_slot = Arc::clone(&server_holder);
    let server = LoopbackServer::start(move |path| {
        if path.starts_with("/start") {
            let target = target_slot
                .lock()
                .unwrap()
                .clone()
                .expect("target registered before the request");
            http_response("302 Found", &[("Location", &target)], "")
        } else {
            http_response("200 OK", &[], "target-body")
        }
    });
    *server_holder.lock().unwrap() = Some(format!("http://localhost:{}/target", server.port));

    let transport = HttpTransport::new_online();
    let client = Client::new(
        Allowlist::new(["127.0.0.1", "localhost"]).unwrap(),
        transport,
    )
    .with_offline(false);

    let response = client
        .fetch(&server.url("127.0.0.1", "start"))
        .expect("both hosts are allowlisted, so the chain resolves");
    assert_eq!(response.status, 200);
    assert_eq!(response.text(), "target-body");
    assert_eq!(
        response.url,
        format!("http://localhost:{}/target", server.port)
    );
    // Two hops, both allowlisted, both contacted.
    assert_eq!(server.accepts(), 2);
}

#[test]
fn the_response_cap_is_enforced_against_a_real_stream() {
    // 64 KiB body with a 1 KiB cap. `Content-Length` is present but the cap is
    // enforced on the stream, so a lying header would not help either.
    let server = LoopbackServer::start(|_path| {
        let body = "x".repeat(64 * 1024);
        http_response("200 OK", &[("Content-Type", "application/json")], &body)
    });

    let transport = HttpTransport::new_online();
    let client = Client::new(Allowlist::new(["127.0.0.1"]).unwrap(), transport)
        .with_offline(false)
        .with_max_bytes(1024);

    match client
        .fetch(&server.url("127.0.0.1", "big.json"))
        .expect_err("an oversized body must be refused, not truncated silently")
    {
        NetError::ResponseTooLarge { read, .. } => assert_eq!(read, 1024),
        other => panic!("expected ResponseTooLarge, got {other:?}"),
    }
}
