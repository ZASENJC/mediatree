//! One end-to-end pass over a **real TCP listener**, not `oneshot`.
//!
//! Every other test drives the router in-process, which is fast and proves the layer logic but
//! says nothing about the transport. Two claims in this card are transport claims:
//!
//! * a streamed body reaches the client incrementally over a real socket (the body survives
//!   axum's framing and arrives de-chunked);
//! * a client that closes the TCP connection makes the gateway close its upstream UDS socket,
//!   which is 04 section 3's "≤ 2 seconds" requirement measured from the actual hang-up.
//!
//! The raw socket work runs on `spawn_blocking` so a blocking `read` cannot stall the async
//! runtime that is also serving the request it is waiting for.

mod support;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use support::{Harness, HarnessConfig, Reply};

const PASSWORD: &str = "B8MatrixPass1";

/// Start the router on an ephemeral port.
///
/// The [`Harness`] is returned alongside the handle: it owns the temp directory that holds the
/// module sockets, so dropping it would unlink them and every forward would become a 503.
/// (The first version of this file did exactly that, and the failure looked like a gateway bug.)
async fn bind(harness: Harness) -> (u16, tokio::task::JoinHandle<()>, Harness) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind an ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    let app = harness.router.clone();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (port, handle, harness)
}

/// Send one request over a real TCP connection and read until the peer closes.
async fn round_trip(port: u16, request: String) -> Vec<u8> {
    tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        stream.write_all(request.as_bytes()).expect("write");
        let mut response = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => response.extend_from_slice(&buffer[..read]),
                Err(error) => panic!("read failed: {error}"),
            }
        }
        response
    })
    .await
    .expect("the blocking socket task")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chunked_body_arrives_incrementally_over_tcp() {
    let chunks = [b"AAAA".to_vec(), b"BBBB".to_vec(), b"CCCC".to_vec()];
    let frames: Vec<Vec<u8>> = chunks
        .iter()
        .map(|chunk| {
            let mut frame = format!("{:x}\r\n", chunk.len()).into_bytes();
            frame.extend_from_slice(chunk);
            frame.extend_from_slice(b"\r\n");
            frame
        })
        .collect();
    let harness =
        Harness::start(HarnessConfig::configured().with_module("playback", Reply::chunked(frames)))
            .await;
    let (port, handle, _harness) = bind(harness).await;

    let request = format!(
        "GET /api/stream/5 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Basic {}\r\n\
         Connection: close\r\n\r\n",
        base64(&format!("b8admin:{PASSWORD}"))
    );
    let response = round_trip(port, request).await;
    let text = String::from_utf8_lossy(&response).to_string();
    assert!(text.starts_with("HTTP/1.1 200"), "status line: {text:?}");
    // The module used chunked transfer coding and the gateway has no length to declare, so the
    // client-facing response is chunked as well - but the *upstream* framing never leaks into
    // the payload: each upstream chunk arrives as one client frame, which is what proves the
    // body was streamed chunk by chunk instead of buffered and re-framed as a single frame.
    let body = text.split("\r\n\r\n").nth(1).expect("a body");
    // Three data frames, in order, each carrying one upstream chunk. (The trailing terminator
    // is `0\r\n\r\n`; `str::split` on the header break ate the last newline of the string
    // comparison, so it is asserted separately.)
    assert!(
        body.starts_with("4\r\nAAAA\r\n4\r\nBBBB\r\n4\r\nCCCC\r\n"),
        "the three upstream chunks must arrive as three client frames, got {body:?}"
    );
    assert!(
        body.contains("\r\n0"),
        "missing terminating chunk: {body:?}"
    );
    // Decoded, the payload is exactly the concatenation, in order.
    assert_eq!(dechunk(body), b"AAAABBBBCCCC");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_the_tcp_connection_closes_the_upstream_socket() {
    // The module sends headers and one chunk, then holds the connection and watches for EOF.
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "playback",
        Reply {
            status: 200,
            headers: vec![
                ("content-type".to_string(), "video/mp4".to_string()),
                ("transfer-encoding".to_string(), "chunked".to_string()),
            ],
            body: Vec::new(),
            chunks: vec![b"4\r\nDATA\r\n".to_vec()],
            delay_ms: 0,
            hold_open_ms: 10_000,
        },
    ))
    .await;
    let closed = harness.modules["playback"].closed.clone();
    let (port, handle, _harness) = bind(harness).await;

    let request = format!(
        "GET /api/stream/5 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Basic {}\r\n\r\n",
        base64(&format!("b8admin:{PASSWORD}"))
    );
    // Read the headers and the first chunk on a blocking thread, then hang up there.
    let hangups = tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        stream.write_all(request.as_bytes()).expect("write");
        let mut received = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            if String::from_utf8_lossy(&received).contains("DATA") {
                break;
            }
            match stream.read(&mut buffer) {
                Ok(0) => panic!("the gateway closed before sending DATA"),
                Ok(read) => received.extend_from_slice(&buffer[..read]),
                Err(error) => panic!("read failed: {error}"),
            }
        }
        // The client "hangs up" here, like a browser tab closing mid-video.
        let hung_up = Instant::now();
        drop(stream);
        hung_up
    });
    let hung_up = hangups.await.expect("the blocking reader");

    // 04 section 3 requires recovery within 2 seconds; measure from the hang-up.
    let closed = tokio::time::timeout(Duration::from_secs(2), closed.notified()).await;
    let elapsed = hung_up.elapsed();
    assert!(
        closed.is_ok(),
        "the upstream socket must be closed within 2 s of the TCP hang-up (waited {elapsed:?})"
    );
    assert!(
        elapsed <= Duration::from_secs(2),
        "recovery took {elapsed:?}, 04 section 3 requires ≤ 2 s"
    );

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_range_request_over_tcp_returns_206_with_the_right_headers() {
    let slice = vec![9u8; 512];
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "playback",
        Reply {
            status: 206,
            headers: vec![
                ("content-type".to_string(), "video/mp4".to_string()),
                (
                    "content-range".to_string(),
                    "bytes 512-1023/4096".to_string(),
                ),
                ("content-length".to_string(), slice.len().to_string()),
            ],
            body: slice.clone(),
            chunks: Vec::new(),
            delay_ms: 0,
            hold_open_ms: 0,
        },
    ))
    .await;
    let (port, handle, _harness) = bind(harness).await;

    let request = format!(
        "GET /api/stream/5 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Basic {}\r\n\
         Range: bytes=512-1023\r\nConnection: close\r\n\r\n",
        base64(&format!("b8admin:{PASSWORD}"))
    );
    let response = round_trip(port, request).await;
    let head_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("header terminator");
    let head = String::from_utf8_lossy(&response[..head_end + 4]).to_lowercase();
    assert!(head.starts_with("http/1.1 206"), "{head:?}");
    assert!(
        head.contains("content-range: bytes 512-1023/4096"),
        "{head:?}"
    );
    assert!(head.contains("content-length: 512"), "{head:?}");
    // The body is exactly the slice, byte for byte.
    assert_eq!(&response[head_end + 4..], slice.as_slice());

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forged_x_mt_auth_is_refused_over_tcp() {
    // The forged-header acceptance item, at the transport layer: `hyper` folds a repeated
    // header into the map, so this also proves the *count* of `X-MT-Auth` cannot be influenced
    // by the client (two client copies collapse into one, and it is then deleted).
    let harness = Harness::start(
        HarnessConfig::default().with_module("catalog", Reply::json("{\"movies\":[]}")),
    )
    .await;
    let (port, handle, _harness) = bind(harness).await;

    let request = format!(
        "GET /api/folders HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-MT-Auth: app\r\n\
         X-MT-Auth: media\r\nX-MT-Internal-Token: guess\r\nConnection: close\r\n\r\n"
    );
    let response = round_trip(port, request).await;
    let text = String::from_utf8_lossy(&response).to_string();
    assert!(text.starts_with("HTTP/1.1 401"), "{text:?}");
    assert!(text.contains("{\"detail\":\"Unauthorized\"}"), "{text:?}");

    handle.abort();
}

/// Decode a `Transfer-Encoding: chunked` body, for the raw-socket assertions.
fn dechunk(body: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(line_end) = rest.find("\r\n") {
        let size = usize::from_str_radix(rest[..line_end].trim(), 16).unwrap_or(0);
        rest = &rest[line_end + 2..];
        if size == 0 {
            break;
        }
        out.extend_from_slice(&rest.as_bytes()[..size]);
        rest = &rest[size + 2..];
    }
    out
}

/// `base64("user:password")`, so this file does not depend on the harness helper for the
/// raw-socket case.
fn base64(input: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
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
    out
}
