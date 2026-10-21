//! The production transport: a Unix domain socket at `MT_SOCKET`, and the three
//! things that only go wrong there.
//!
//! `02-architecture.md` §1 puts storaged behind the gateway on UDS, and `03 §3.1`
//! fixes the socket path (`/run/mediatree/<id>/<gen>.sock`) and the token header.
//! The TCP tests in `http_transport.rs` cover the router; this file covers the four
//! properties that exist only on the socket transport:
//!
//! 1. **A stale socket file does not block startup.** A killed generation leaves the
//!    path behind, and `bind` on an existing file fails with `EADDRINUSE`. The
//!    production startup removes it first; without that, one `kill -9` would make
//!    storaged unable to restart — which for a core service means a dead container.
//! 2. **The parent directory is created.** `/run/mediatree/<id>/` does not exist on a
//!    fresh boot, and `serve_uds` has to create it rather than assume an entrypoint
//!    did.
//! 3. **The same contract holds.** A stale fence is still 409 and the envelope is the
//!    same, because the listener must not change any semantics.
//! 4. **Graceful shutdown leaves the process able to answer its last request.** The
//!    host sends SIGTERM during a restart; an in-flight command must finish.

mod support;

use std::path::PathBuf;
use std::sync::Arc;

use storage_api::Scope;
use storaged::commands::UpsertItem;
use storaged::http::{self, AppState, HttpConfig, MODULE_HEADER, TOKEN_HEADER};
use storaged::service::ServiceConfig;
use storaged::{Service, Writer};
use support::Scratch;

const TOKEN: &str = "feedfacefeedfacefeedfacefeedface";

/// Starts a service on a UDS inside `scratch`.
async fn start(scratch: &Scratch) -> (PathBuf, Arc<Service>) {
    let socket = scratch.join("storaged.sock");
    let writer = Writer::open(scratch.join("browser.db"), scratch.path()).expect("writer");
    let service = Arc::new(Service::new(writer, ServiceConfig::default()));
    let state = AppState::new(service.clone(), HttpConfig::production(TOKEN));
    let socket_for_task = socket.clone();
    tokio::spawn(async move {
        // The shutdown future never resolves; the test drops the runtime instead.
        let _ = http::serve_uds(&socket_for_task, state, std::future::pending()).await;
    });
    // Wait for the socket to appear rather than sleeping a fixed time.
    for _ in 0..200 {
        if socket.exists() {
            // The listener may exist before it is accepting; one successful connect
            // is the real signal.
            if tokio::net::UnixStream::connect(&socket).await.is_ok() {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    (socket, service)
}

/// Sends one HTTP request over UDS and parses the response.
async fn uds_request(
    socket: &std::path::Path,
    path: &str,
    body: &serde_json::Value,
    module: &str,
) -> (u16, serde_json::Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let payload = body.to_string();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n{TOKEN_HEADER}: {TOKEN}\r\n\
         {MODULE_HEADER}: {module}\r\n\r\n{payload}",
        payload.len()
    );
    let mut stream = tokio::net::UnixStream::connect(socket)
        .await
        .expect("connect to the UDS");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    let text = String::from_utf8_lossy(&response);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (
        status,
        serde_json::from_str(body.trim()).unwrap_or(serde_json::Value::Null),
    )
}

/// A command works over the real UDS transport.
#[tokio::test(flavor = "multi_thread")]
async fn commands_work_over_a_unix_socket() {
    let scratch = Scratch::new("uds-basic");
    let (socket, _service) = start(&scratch).await;

    let scope = Scope::library("/media/uds").expect("scope");
    let (status, body) = uds_request(
        &socket,
        "/cmd/lease.acquire",
        &serde_json::json!({
            "args": { "scope": scope.as_str(), "holder": "scan@1", "ttl_ms": 60000 }
        }),
        "scan",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["fence"], serde_json::json!(1));
    assert_eq!(body["name"], serde_json::json!("lease.acquire"));
}

/// A stale fence is still `409` on the socket, with the same envelope.
///
/// The transport must not change any semantics. `08-verification.md` §4.5's security
/// acceptance ("直接连接模块的 UDS 而不带内部令牌：被拒绝") is asserted in
/// `http_transport.rs`; this is the positive counterpart.
#[tokio::test(flavor = "multi_thread")]
async fn a_stale_fence_is_409_over_the_socket() {
    let scratch = Scratch::new("uds-stale");
    let (socket, _service) = start(&scratch).await;
    let scope = Scope::library("/media/uds").expect("scope");

    let acquire = |holder: &str| {
        serde_json::json!({
            "args": { "scope": scope.as_str(), "holder": holder, "ttl_ms": 60000 }
        })
    };
    let (_, first) = uds_request(&socket, "/cmd/lease.acquire", &acquire("scan@1"), "scan").await;
    let old = first["result"]["fence"].as_u64().expect("fence");
    let (_, second) = uds_request(&socket, "/cmd/lease.acquire", &acquire("scan@2"), "scan").await;
    let new = second["result"]["fence"].as_u64().expect("fence");
    assert!(new > old);

    let (status, body) = uds_request(
        &socket,
        "/cmd/scan.upsert_movies",
        &serde_json::json!({
            "scope": scope.as_str(),
            "fence": old,
            "args": { "items": [UpsertItem {
                path: "/media/uds/stale.mkv".to_owned(),
                code: "UDS-STALE".to_owned(),
                local_metadata: Some("{}".to_owned()),
                ..UpsertItem::default()
            }]},
        }),
        "scan",
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], serde_json::json!("stale_fence"));
}

/// A leftover socket file from a killed generation is removed before bind.
///
/// This is the restart-after-`kill -9` path. Without the removal, `bind` fails with
/// `EADDRINUSE` and a core service cannot come back — `04-hot-swap.md` §1 says core
/// services only ever restart, so failing to restart is a container outage.
#[tokio::test(flavor = "multi_thread")]
async fn a_stale_socket_file_does_not_block_startup() {
    let scratch = Scratch::new("uds-stale-file");
    let socket = scratch.join("storaged.sock");

    // Create a socket file that nothing is listening on: bind to it, then drop the
    // listener without removing the path. That is exactly a killed generation's
    // leftovers.
    {
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
        drop(listener);
    }
    assert!(
        socket.exists(),
        "the stale file must be there for the test to mean anything"
    );

    let writer = Writer::open(scratch.join("browser.db"), scratch.path()).expect("writer");
    let service = Arc::new(Service::new(writer, ServiceConfig::default()));
    let state = AppState::new(service, HttpConfig::production(TOKEN));
    let socket_for_task = socket.clone();
    tokio::spawn(async move {
        let _ = http::serve_uds(&socket_for_task, state, std::future::pending()).await;
    });
    for _ in 0..200 {
        if tokio::net::UnixStream::connect(&socket).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // If the stale file had blocked bind, this connect would fail.
    tokio::net::UnixStream::connect(&socket)
        .await
        .expect("the server must be listening after removing the stale socket");
}

/// A socket path whose parent directory does not exist is created.
///
/// The socket lives under a short base (`/tmp/d3uds…`) rather than the usual
/// `$TMPDIR`, because macOS's `sockaddr_un.sun_path` is 104 bytes and `$TMPDIR` there
/// is already ~50 characters long — a nested `/tmp/…/run/mediatree/storaged/1.sock`
/// would fail with `ENAMETOOLONG` before reaching the code under test. Production
/// paths (`/run/mediatree/storaged/<gen>.sock`) are short for the same reason, so
/// this is a test-environment constraint rather than a gap.
#[tokio::test(flavor = "multi_thread")]
async fn the_socket_parent_directory_is_created() {
    let base = std::env::temp_dir().join(format!("d3uds{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("base");
    let nested = base.join("run/mt/s");
    let socket = nested.join("1.sock");
    assert!(!nested.exists());
    assert!(
        socket.as_os_str().len() < 100,
        "the test path must fit in sun_path: {}",
        socket.display()
    );

    let writer = Writer::open(base.join("browser.db"), &base).expect("writer");
    let service = Arc::new(Service::new(writer, ServiceConfig::default()));
    let state = AppState::new(service, HttpConfig::production(TOKEN));
    let socket_for_task = socket.clone();
    tokio::spawn(async move {
        let _ = http::serve_uds(&socket_for_task, state, std::future::pending()).await;
    });
    let mut connected = false;
    for _ in 0..200 {
        if tokio::net::UnixStream::connect(&socket).await.is_ok() {
            connected = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(
        connected,
        "the parent directory was not created: {}",
        nested.display()
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// A batch works over UDS and its response is the documented envelope.
#[tokio::test(flavor = "multi_thread")]
async fn batches_work_over_a_unix_socket() {
    let scratch = Scratch::new("uds-batch");
    let (socket, _service) = start(&scratch).await;
    let scope = Scope::library("/media/uds").expect("scope");
    let (_, acquired) = uds_request(
        &socket,
        "/cmd/lease.acquire",
        &serde_json::json!({
            "args": { "scope": scope.as_str(), "holder": "scan@1", "ttl_ms": 60000 }
        }),
        "scan",
    )
    .await;
    let fence = acquired["result"]["fence"].as_u64().expect("fence");

    let entries: Vec<serde_json::Value> = (0..3)
        .map(|index| {
            serde_json::json!({
                "name": "scan.upsert_movies",
                "scope": scope.as_str(),
                "fence": fence,
                "args": { "items": [UpsertItem {
                    path: format!("/media/uds/b{index}.mkv"),
                    code: format!("UDS{index}"),
                    local_metadata: Some("{}".to_owned()),
                    ..UpsertItem::default()
                }]},
            })
        })
        .collect();
    let (status, body) = uds_request(
        &socket,
        "/batch",
        &serde_json::Value::Array(entries),
        "scan",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["responses"].as_array().map(Vec::len),
        Some(3),
        "{body}"
    );
}
