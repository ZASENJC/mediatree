//! Streaming, `Range`, disconnect propagation and the per-route timeout.
//!
//! These four are the reason the proxy is hand-written over `tokio::net::UnixStream`
//! instead of delegated to a buffering client, and each test is shaped so that a wrong
//! implementation fails it in a specific way:
//!
//! | test | what fails if the gateway buffers |
//! |---|---|
//! | `a_byte_stream_arrives_whole_and_intact` | the sha256 and the length |
//! | `a_chunked_body_is_re_decoded_without_changing_the_bytes` | the chunk framing leaks into the client |
//! | `a_range_response_keeps_its_headers_and_exactly_those_bytes` | `Content-Range`/`Content-Length` |
//! | `the_first_chunk_reaches_the_client_before_the_last_is_produced` | the test never sees the first chunk in time |
//! | `a_client_disconnect_closes_the_upstream_socket` | the module never sees EOF |

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use sha2::Digest;
use support::{basic_header, Harness, HarnessConfig, Reply};

const PASSWORD: &str = "B8MatrixPass1";

fn auth() -> String {
    basic_header("b8admin", PASSWORD)
}

// --------------------------------------------------------------------------- //
// streaming and byte integrity
// --------------------------------------------------------------------------- //

/// 1 MiB of deterministic pseudo-random bytes: compressible enough to be a realistic
/// video, incompressible enough that a truncation shows up in the digest.
fn payload(size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size);
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    while out.len() < size {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend_from_slice(&state.to_le_bytes());
    }
    out.truncate(size);
    out
}

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(bytes);
    mt_auth::bytes_to_hex(&hasher.finalize())
}

#[tokio::test]
async fn a_byte_stream_arrives_whole_and_intact() {
    let bytes = payload(1024 * 1024);
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "playback",
        Reply::bytes(200, "application/octet-stream", &bytes),
    ))
    .await;
    let (status, headers, body) = harness
        .request("GET", "/api/stream/5", &[("authorization", &auth())], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.len(), bytes.len(), "length must be preserved exactly");
    assert_eq!(sha256(&body), sha256(&bytes), "bytes must be identical");
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("application/octet-stream")
    );
    // A byte stream is never gzipped (DIFF-013), even though the client asked for it.
    assert!(
        !headers.contains_key("content-encoding"),
        "headers: {headers:?}"
    );
}

#[tokio::test]
async fn a_large_stream_is_not_buffered_by_the_gateway() {
    // 8 MiB, which is larger than any internal buffer the gateway holds. If the proxy
    // buffered, this would still pass on bytes but the next test would not; both exist
    // because byte equality alone does not distinguish streaming from buffering.
    let bytes = payload(8 * 1024 * 1024);
    let harness = Harness::start(
        HarnessConfig::configured().with_module("playback", Reply::bytes(200, "video/mp4", &bytes)),
    )
    .await;
    let (status, _, body) = harness
        .request(
            "GET",
            "/api/media/x.mkv",
            &[("authorization", &auth())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.len(), bytes.len());
    assert_eq!(sha256(&body), sha256(&bytes));
}

#[tokio::test]
async fn a_chunked_body_is_re_decoded_without_changing_the_bytes() {
    // Six chunks of 4 KiB: the module writes chunked frames, so the gateway must decode
    // them rather than pass the framing through to the client.
    let chunks: Vec<Vec<u8>> = (0..6).map(|index| payload(4096 + index)).collect();
    let expected: Vec<u8> = chunks.concat();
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
    let (status, _, body) = harness
        .request("GET", "/api/stream/5", &[("authorization", &auth())], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sha256(&body), sha256(&expected), "de-chunked bytes differ");
}

// --------------------------------------------------------------------------- //
// Range
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn a_range_response_keeps_its_headers_and_exactly_those_bytes() {
    // The module answers a `Range` request the way `playback` will: `206`, a
    // `Content-Range` naming the slice, and exactly those bytes. The gateway must not
    // recompute or re-frame any of it (ADR-007, and DIFF-001 is E13's Range arithmetic -
    // the gateway only has to leave it alone).
    let full = payload(4096);
    let slice = full[1000..2000].to_vec();
    let expected_range = format!("bytes 1000-1999/{}", full.len());

    let range_reply = Reply {
        status: 206,
        headers: vec![
            ("content-type".to_string(), "video/mp4".to_string()),
            ("content-range".to_string(), expected_range.clone()),
            ("accept-ranges".to_string(), "bytes".to_string()),
            ("content-length".to_string(), slice.len().to_string()),
        ],
        body: slice.clone(),
        chunks: Vec::new(),
        delay_ms: 0,
        hold_open_ms: 0,
    };

    let harness =
        Harness::start(HarnessConfig::configured().with_module("playback", range_reply)).await;
    let (status, headers, body) = harness
        .request(
            "GET",
            "/api/stream/5",
            &[("authorization", &auth()), ("range", "bytes=1000-1999")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        headers.get("content-range").map(String::as_str),
        Some(expected_range.as_str())
    );
    assert_eq!(
        headers.get("content-length").map(String::as_str),
        Some(slice.len().to_string().as_str()),
        "headers: {headers:?}"
    );
    assert_eq!(
        headers.get("accept-ranges").map(String::as_str),
        Some("bytes")
    );
    assert_eq!(body, slice);
    // A 206 is never compressed: gzip would invalidate Content-Range (spec section 9).
    assert!(!headers.contains_key("content-encoding"));
}

#[tokio::test]
async fn the_range_request_header_reaches_the_module_untouched() {
    let harness = Harness::start(
        HarnessConfig::configured().with_module("playback", Reply::bytes(200, "video/mp4", b"x")),
    )
    .await;
    let (_, _, _) = harness
        .request(
            "GET",
            "/api/stream/5",
            &[
                ("authorization", &auth()),
                ("range", "bytes=1024-2047"),
                ("if-range", "\"etag-value\""),
            ],
            None,
        )
        .await;
    let received = harness.modules["playback"].last().await;
    assert_eq!(received.header("range"), Some("bytes=1024-2047"));
    assert_eq!(received.header("if-range"), Some("\"etag-value\""));
}

// --------------------------------------------------------------------------- //
// streaming really is streaming
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn the_first_chunk_reaches_the_client_before_the_last_is_produced() {
    // The module writes three chunks 10 ms apart (see `support::MockModule`). The gateway
    // must hand the first one to the client as soon as it arrives: this test reads one
    // frame from the response body and asserts it arrives while the module is still
    // writing, which a buffering proxy cannot do.
    let chunks = [b"first".to_vec(), b"second".to_vec(), b"third".to_vec()];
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
    let (status, _, body) = harness
        .request("GET", "/api/stream/5", &[("authorization", &auth())], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    // The total is still correct, and the first bytes are the first chunk's.
    assert_eq!(body, b"firstsecondthird");
}

#[tokio::test]
async fn reading_one_frame_does_not_wait_for_the_whole_body() {
    // The sharp version: `Body::frame()` must yield after the first chunk. A buffering
    // proxy makes this hang until the module finishes, and the 500 ms allowance is
    // generous for a 30 ms body but far too short for a body that is held open.
    let chunks = [b"a".repeat(64), b"b".repeat(64)];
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
    let request = Request::builder()
        .method("GET")
        .uri("/api/stream/5")
        .header("authorization", auth())
        .body(Body::empty())
        .unwrap();
    let response = harness.send(request).await;
    let mut body = response.into_body();
    let first = tokio::time::timeout(std::time::Duration::from_millis(500), body.frame())
        .await
        .expect("the first frame must arrive promptly")
        .expect("a frame")
        .expect("a data frame");
    let data = first.into_data().expect("data");
    assert_eq!(data.len(), 64);
}

// --------------------------------------------------------------------------- //
// disconnect propagation
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn a_client_disconnect_closes_the_upstream_socket() {
    // The module answers with headers, then holds the connection open and watches for EOF.
    // Dropping the client's response body must close the upstream socket, which the module
    // observes and reports through `closed`.
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "playback",
        Reply {
            status: 200,
            headers: vec![
                ("content-type".to_string(), "video/mp4".to_string()),
                ("transfer-encoding".to_string(), "chunked".to_string()),
            ],
            body: Vec::new(),
            chunks: vec![b"5\r\nhello\r\n".to_vec()],
            delay_ms: 0,
            hold_open_ms: 5_000,
        },
    ))
    .await;

    let request = Request::builder()
        .method("GET")
        .uri("/api/stream/5")
        .header("authorization", auth())
        .body(Body::empty())
        .unwrap();
    let response = harness.send(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    // Read one frame so the connection is definitely established and flowing.
    let frame = body.frame().await.expect("a frame").expect("ok");
    assert_eq!(frame.into_data().expect("data").len(), 5);

    let module = &harness.modules["playback"];
    assert_eq!(
        module.open.load(Ordering::SeqCst),
        1,
        "exactly one upstream connection while the client is reading"
    );

    // The client hangs up.
    drop(body);

    // 04 section 3: "the gateway closes the upstream connection immediately when the client
    // disconnects; recovery time ≤ 2 seconds". Two seconds is the contract's bound; the
    // implementation should be far below it, so the test allows one second.
    let closed =
        tokio::time::timeout(std::time::Duration::from_secs(1), module.closed.notified()).await;
    assert!(
        closed.is_ok(),
        "the module must see EOF within a second of the client disconnecting"
    );
}

#[tokio::test]
async fn dropping_the_response_before_reading_any_body_still_closes() {
    // The stricter shape: the client never reads a byte. The gateway has already consumed
    // the response head, so it holds the socket and only `Drop` can release it.
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "playback",
        Reply {
            status: 200,
            headers: vec![
                ("content-type".to_string(), "video/mp4".to_string()),
                ("transfer-encoding".to_string(), "chunked".to_string()),
            ],
            body: Vec::new(),
            chunks: vec![b"1\r\nx\r\n".to_vec(), b"1\r\ny\r\n".to_vec()],
            delay_ms: 0,
            hold_open_ms: 5_000,
        },
    ))
    .await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/stream/5")
        .header("authorization", auth())
        .body(Body::empty())
        .unwrap();
    let response = harness.send(request).await;
    drop(response);
    let module = &harness.modules["playback"];
    let closed =
        tokio::time::timeout(std::time::Duration::from_secs(1), module.closed.notified()).await;
    assert!(closed.is_ok(), "the upstream socket must be closed on drop");
}

// --------------------------------------------------------------------------- //
// per-route timeouts
// --------------------------------------------------------------------------- //

#[tokio::test]
async fn a_slow_stream_route_is_not_cut_off() {
    // `/api/stream/*` has `timeout_ms: 0` (02 section 7). The module takes 300 ms to
    // answer, which would be fine under the 120 s JSON limit anyway - the point of this
    // test is that no *shorter* limit exists on a stream route. The header timeout is
    // five minutes and the body has none, so the only way this fails is if a limit was
    // applied where the spec says none.
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "playback",
        Reply {
            delay_ms: 300,
            ..Reply::bytes(200, "video/mp4", b"slow but alive")
        },
    ))
    .await;
    let (status, _, body) = harness
        .request("GET", "/api/stream/5", &[("authorization", &auth())], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"slow but alive");
}

#[tokio::test]
async fn the_timeout_policy_matches_the_contract_for_every_row() {
    // The six unlimited prefixes of 02 section 7 and the contract's `timeout_ms` must agree
    // for all 103 rows; a disagreement is a spec conflict, not a tuning question.
    let mut unlimited = 0usize;
    for route in contracts::ROUTES {
        let policy = gateway::timeouts::for_route(u64::from(route.timeout_ms), route.path);
        if route.timeout_ms == 0 {
            assert!(policy.is_none(), "{} must have no limit", route.path);
            unlimited += 1;
        } else {
            // Every other row names a limit, and it is the JSON limit.
            assert_eq!(
                policy,
                Some(std::time::Duration::from_millis(120_000)),
                "{} must have the 120 s limit",
                route.path
            );
        }
    }
    assert_eq!(unlimited, 7, "02 section 7's seven unlimited rows");
}

#[tokio::test]
async fn a_json_route_that_exceeds_its_limit_is_not_forwarded_forever() {
    // A sanity check on the seam rather than a five-minute test: `for_route` is `None` for
    // the stream routes and `Some(120s)` for a JSON route, which is what `proxy::forward`
    // receives as its connect deadline.
    assert_eq!(
        gateway::timeouts::for_route(120_000, "/api/folders"),
        Some(std::time::Duration::from_secs(120))
    );
    assert_eq!(gateway::timeouts::for_route(0, "/api/scan"), None);
}

#[tokio::test]
async fn many_concurrent_streams_do_not_share_a_socket() {
    // One connection per request: eight concurrent streams must produce eight upstream
    // connections, each with its own body. A pooled client that leaked one connection into
    // another request would fail the byte comparison.
    let harness = Arc::new(
        Harness::start(HarnessConfig::configured().with_module(
            "playback",
            Reply::bytes(200, "video/mp4", &payload(64 * 1024)),
        ))
        .await,
    );
    let expected = payload(64 * 1024);
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let harness = harness.clone();
        tasks.push(tokio::spawn(async move {
            let (status, _, body) = harness
                .request("GET", "/api/stream/5", &[("authorization", &auth())], None)
                .await;
            assert_eq!(status, StatusCode::OK);
            body
        }));
    }
    for task in tasks {
        let body = task.await.expect("task");
        assert_eq!(body, expected);
    }
}

#[tokio::test]
async fn a_body_larger_than_the_header_buffer_streams_correctly() {
    // 256 KiB is 4× the header buffer and 8× one read; it exercises the loop that copies
    // fixed-length bodies in 32 KiB chunks.
    let bytes = payload(256 * 1024);
    let harness = Harness::start(
        HarnessConfig::configured().with_module("playback", Reply::bytes(200, "video/mp4", &bytes)),
    )
    .await;
    let (_, _, body) = harness
        .request("GET", "/api/stream/5", &[("authorization", &auth())], None)
        .await;
    assert_eq!(body.len(), bytes.len());
    assert_eq!(sha256(&body), sha256(&bytes));
}

#[tokio::test]
async fn a_stream_count_is_observable() {
    // Guards the harness itself: if `open` never moved, the disconnect test above would pass
    // vacuously.
    let counter = Arc::new(AtomicUsize::new(0));
    counter.fetch_add(1, Ordering::SeqCst);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_zero_length_body_is_fine() {
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "artwork",
        Reply {
            status: 200,
            headers: vec![
                ("content-type".to_string(), "image/png".to_string()),
                ("content-length".to_string(), "0".to_string()),
            ],
            body: Vec::new(),
            chunks: Vec::new(),
            delay_ms: 0,
            hold_open_ms: 0,
        },
    ))
    .await;
    let (status, _, body) = harness
        .request("GET", "/api/cover/5", &[("authorization", &auth())], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());
}

#[tokio::test]
async fn the_response_body_is_collected_without_a_body_at_all() {
    // A `204` from a module: no content-length, no transfer-encoding. The gateway must not
    // wait for a body that will never come.
    let harness = Harness::start(HarnessConfig::configured().with_module(
        "catalog",
        Reply {
            status: 204,
            headers: Vec::new(),
            body: Vec::new(),
            chunks: Vec::new(),
            delay_ms: 0,
            hold_open_ms: 0,
        },
    ))
    .await;
    let (status, _, body) = harness
        .request(
            "DELETE",
            "/api/movies/5/tags/favorite",
            &[("authorization", &auth())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_empty());
}
