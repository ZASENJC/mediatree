//! Transport contracts over a private Unix socket. All response bodies fit in two bytes.
mod support;

use axum::{
    body::{to_bytes, Body},
    routing::post,
    Router,
};
use bytes::Bytes;
use futures_util::{stream, FutureExt, StreamExt};
use gateway::{
    proxy::{self, BodyStream, ProxyError, ResponseHead, UpstreamRequest},
    timeouts,
};
use std::{convert::Infallible, future::Future, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::mpsc,
    task::JoinHandle,
    time,
};

const FIXED: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n";
const CHUNKED: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
const CLOSE: &[u8] = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";

async fn guarded<T>(stage: &str, future: impl Future<Output = T>) -> T {
    time::timeout(Duration::from_secs(2), future)
        .await
        .expect(stage)
}

struct Peer {
    _dir: support::TempDir,
    path: String,
    listener: UnixListener,
}

impl Peer {
    fn new() -> Self {
        let dir = support::TempDir::new("tx");
        let path = dir.path().join("s");
        let listener = UnixListener::bind(&path).unwrap();
        Self {
            _dir: dir,
            path: path.to_str().unwrap().into(),
            listener,
        }
    }

    fn forward(
        &self,
        method: &str,
        length: Option<usize>,
        body: Body,
        deadline: Option<Duration>,
    ) -> JoinHandle<Result<(ResponseHead, BodyStream), ProxyError>> {
        let mut headers = vec![("Host".into(), "localhost".into())];
        if let Some(length) = length {
            headers.push(("Content-Length".into(), length.to_string()));
        }
        let req = UpstreamRequest {
            method: method.into(),
            target: "/".into(),
            headers,
        };
        let path = self.path.clone();
        tokio::spawn(async move { proxy::forward(&path, &req, body, deadline).await })
    }

    async fn request_head(&self) -> UnixStream {
        guarded("upstream did not receive request headers", async {
            let (mut socket, _) = self.listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                assert!(head.len() < 1024);
                head.push(socket.read_u8().await.unwrap());
            }
            socket
        })
        .await
    }
}

fn upload_source() -> (mpsc::Sender<Bytes>, Body) {
    let (tx, rx) = mpsc::channel(1);
    let parts = stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|bytes| (Ok::<_, Infallible>(bytes), rx))
    });
    (tx, Body::from_stream(parts))
}

async fn upload(length: Option<usize>) {
    let peer = Peer::new();
    let (observed, mut first) = mpsc::channel(1);
    let app = Router::new().route(
        "/",
        post(move |headers: axum::http::HeaderMap, body: Body| {
            let observed = observed.clone();
            async move {
                match length {
                    Some(n) => {
                        assert_eq!(headers["content-length"].to_str().unwrap(), n.to_string());
                        assert!(!headers.contains_key("transfer-encoding"));
                    }
                    None => {
                        assert_eq!(headers["transfer-encoding"], "chunked");
                        assert!(!headers.contains_key("content-length"));
                    }
                }
                let mut data = body.into_data_stream();
                let prefix = data.next().await.transpose().unwrap().unwrap_or_default();
                observed.send(prefix.clone()).await.unwrap();
                let rest = to_bytes(Body::from_stream(data), 2).await.unwrap();
                [prefix.as_ref(), rest.as_ref()].concat()
            }
        }),
    );
    let (tx, body) = upload_source();
    let result = peer.forward("POST", length, body, None);
    let server = tokio::spawn(async move { axum::serve(peer.listener, app).await.unwrap() });
    tx.send(Bytes::from_static(b"a")).await.unwrap();
    assert_eq!(
        guarded("upstream waited for upload completion", first.recv())
            .await
            .unwrap()
            .as_ref(),
        b"a",
        "first decoded upload byte"
    );
    tx.send(Bytes::from_static(b"b")).await.unwrap();
    drop(tx);
    let (head, body) = guarded("upload response headers", result)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.status, 200);
    assert_eq!(
        guarded("upload echo", to_bytes(body.into_body(), 2))
            .await
            .unwrap()
            .as_ref(),
        b"ab"
    );
    server.abort();
}

#[tokio::test]
async fn fixed_upload_streams_to_axum() {
    upload(Some(2)).await;
}
#[tokio::test]
async fn unknown_length_upload_streams_to_axum() {
    upload(None).await;
}

async fn response(method: &str, head: &[u8], first: &[u8]) -> (BodyStream, UnixStream) {
    let peer = Peer::new();
    let result = peer.forward(method, None, Body::empty(), None);
    let mut socket = peer.request_head().await;
    socket.write_all(head).await.unwrap();
    socket.write_all(first).await.unwrap();
    let (head, body) = guarded("response headers", result).await.unwrap().unwrap();
    assert_eq!(head.status, 200);
    (body, socket)
}

async fn finished(head: &[u8], bytes: &[u8]) -> Result<Bytes, axum::Error> {
    let (body, mut socket) = response("GET", head, bytes).await;
    socket.shutdown().await.unwrap();
    guarded(
        "body completion after peer shutdown",
        to_bytes(body.into_body(), 8),
    )
    .await
}

#[tokio::test]
async fn close_delimited_body_is_complete() {
    assert_eq!(finished(CLOSE, b"ab").await.unwrap().as_ref(), b"ab");
}
#[tokio::test]
async fn fixed_body_is_complete() {
    assert_eq!(finished(FIXED, b"ab").await.unwrap().as_ref(), b"ab");
}
#[tokio::test]
async fn chunked_body_is_complete() {
    assert_eq!(
        finished(CHUNKED, b"1\r\na\r\n1\r\nb\r\n0\r\n\r\n")
            .await
            .unwrap()
            .as_ref(),
        b"ab"
    );
}
#[tokio::test]
async fn fixed_body_reports_early_close() {
    finished(FIXED, b"a")
        .await
        .expect_err("missing second byte");
}
#[tokio::test]
async fn chunked_body_reports_early_close() {
    finished(CHUNKED, b"1\r\na\r\n")
        .await
        .expect_err("missing terminal chunk");
}

#[tokio::test]
async fn head_finishes_while_peer_keeps_socket_open() {
    let (mut body, _socket) = response("HEAD", FIXED, b"").await;
    assert!(guarded("HEAD waited for representation bytes", body.next())
        .await
        .is_none());
}

#[tokio::test]
async fn chunk_prefix_arrives_before_tail() {
    let (mut body, mut socket) = response("GET", CHUNKED, b"2\r\na").await;
    assert_eq!(
        guarded("first byte waited for chunk tail", body.next())
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        b"a"
    );
    socket.write_all(b"b\r\n0\r\n\r\n").await.unwrap();
    assert_eq!(
        guarded("chunk tail", to_bytes(body.into_body(), 1))
            .await
            .unwrap()
            .as_ref(),
        b"b"
    );
}

#[tokio::test]
async fn dropping_body_releases_socket() {
    let (mut body, mut socket) = response("GET", FIXED, b"a").await;
    assert_eq!(
        guarded("first response byte", body.next())
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        b"a"
    );
    drop(body);
    assert_eq!(
        guarded("upstream did not observe EOF", socket.read(&mut [0]))
            .await
            .unwrap(),
        0
    );
}

// Advance only at protocol barriers. Resume before awaiting real socket I/O so the
// runtime cannot auto-advance a deadline while the kernel is delivering a byte.
async fn advance(seconds: u64) {
    time::pause();
    time::advance(Duration::from_secs(seconds)).await;
    time::resume();
}

fn ordinary() -> Option<Duration> {
    timeouts::for_route(120_000, "/api/folders")
}

#[tokio::test]
async fn deadline_expires_during_upload() {
    let peer = Peer::new();
    let (_tx, body) = upload_source();
    let result = peer.forward("POST", Some(2), body, ordinary());
    let _socket = peer.request_head().await;
    advance(121).await;
    guarded("upload outlived route deadline", result)
        .await
        .unwrap()
        .expect_err("upload deadline");
}

#[tokio::test]
async fn deadline_for_headers_includes_upload_time() {
    let peer = Peer::new();
    let (tx, body) = upload_source();
    let result = peer.forward("POST", Some(1), body, ordinary());
    let mut socket = peer.request_head().await;
    advance(70).await;
    tx.send(Bytes::from_static(b"a")).await.unwrap();
    drop(tx);
    assert_eq!(
        guarded("upload byte", socket.read_u8()).await.unwrap(),
        b'a'
    );
    advance(51).await;
    guarded("response headers outlived total deadline", result)
        .await
        .unwrap()
        .expect_err("header deadline");
}

#[tokio::test]
async fn deadline_for_body_includes_header_time() {
    let peer = Peer::new();
    let result = peer.forward("GET", None, Body::empty(), ordinary());
    let mut socket = peer.request_head().await;
    advance(70).await;
    socket.write_all(FIXED).await.unwrap();
    socket.write_all(b"a").await.unwrap();
    let (_, mut body) = guarded("headers within deadline", result)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        guarded("body within deadline", body.next())
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        b"a"
    );
    advance(51).await;
    guarded("body outlived total deadline", body.next())
        .await
        .expect("deadline must surface as a body error")
        .expect_err("body deadline");
}

#[tokio::test]
async fn zero_deadline_allows_late_headers() {
    let peer = Peer::new();
    let result = peer.forward(
        "GET",
        None,
        Body::empty(),
        timeouts::for_route(0, "/api/scan"),
    );
    let mut socket = peer.request_head().await;
    advance(301).await;
    tokio::task::yield_now().await;
    assert!(
        !result.is_finished(),
        "zero-deadline request ended before headers"
    );
    socket.write_all(FIXED).await.unwrap();
    let (head, _) = guarded("late headers", result).await.unwrap().unwrap();
    assert_eq!(head.status, 200);
}

#[tokio::test]
async fn zero_deadline_allows_late_body() {
    let peer = Peer::new();
    let result = peer.forward(
        "GET",
        None,
        Body::empty(),
        timeouts::for_route(0, "/api/scan"),
    );
    let mut socket = peer.request_head().await;
    socket.write_all(FIXED).await.unwrap();
    let (_, body) = guarded("headers", result).await.unwrap().unwrap();
    let mut body = Box::pin(to_bytes(body.into_body(), 2));
    assert!(body.as_mut().now_or_never().is_none());
    advance(301).await;
    assert!(
        body.as_mut().now_or_never().is_none(),
        "zero-deadline body ended before its bytes arrived"
    );
    socket.write_all(b"ab").await.unwrap();
    assert_eq!(guarded("late body", body).await.unwrap().as_ref(), b"ab");
}

#[tokio::test]
async fn successful_early_headers_allow_the_upload_to_finish() {
    let peer = Peer::new();
    let (tx, body) = upload_source();
    let result = peer.forward("POST", Some(2), body, None);
    let mut socket = peer.request_head().await;
    socket.write_all(FIXED).await.unwrap();
    let (_, body) = guarded("early response", result).await.unwrap().unwrap();
    tx.send(Bytes::from_static(b"ab"))
        .await
        .expect("upload still open");
    drop(tx);
    let mut bytes = [0; 2];
    guarded("upload after headers", socket.read_exact(&mut bytes))
        .await
        .unwrap();
    // The upstream's Content-Length delimits the message. Verify that the peer is
    // still connected while it prepares its final response, just like a standard server.
    assert!(
        matches!(socket.try_read(&mut [0]), Err(e) if e.kind()==std::io::ErrorKind::WouldBlock)
    );
    socket.write_all(&bytes).await.unwrap();
    assert_eq!(
        guarded("echo", to_bytes(body.into_body(), 2))
            .await
            .unwrap(),
        "ab"
    );
}

#[tokio::test]
async fn an_early_final_refusal_ends_the_upload_without_losing_the_reply() {
    let peer = Peer::new();
    let (_tx, body) = upload_source();
    let result = peer.forward("POST", None, body, None);
    let mut socket = peer.request_head().await;
    socket
        .write_all(b"HTTP/1.1 409 Conflict\r\nContent-Length: 2\r\n\r\n")
        .await
        .unwrap();
    let (head, body) = guarded("final response", result).await.unwrap().unwrap();
    let mut byte = [0];
    assert_eq!(
        guarded("cancelled upload half closes", socket.read(&mut byte))
            .await
            .unwrap(),
        0
    );
    socket.write_all(b"no").await.unwrap();
    assert_eq!(head.status, 409);
    assert_eq!(to_bytes(body.into_body(), 2).await.unwrap(), "no");
}

#[tokio::test]
async fn fixed_last_frame_releases_socket_without_waiting_for_consumer() {
    let (body, mut socket) = response("GET", FIXED, b"ab").await;
    let mut b = [0];
    assert_eq!(
        guarded("fixed response finished upstream", socket.read(&mut b))
            .await
            .unwrap(),
        0
    );
    assert_eq!(to_bytes(body.into_body(), 2).await.unwrap(), "ab");
}

#[tokio::test]
async fn expired_queued_bytes_cannot_be_delivered_as_success() {
    let peer = Peer::new();
    let result = peer.forward("GET", None, Body::empty(), ordinary());
    let mut socket = peer.request_head().await;
    socket.write_all(FIXED).await.unwrap();
    socket.write_all(b"a").await.unwrap();
    let (_, mut body) = guarded("head", result).await.unwrap().unwrap();
    tokio::task::yield_now().await;
    advance(121).await;
    assert!(guarded("expired response", body.next())
        .await
        .unwrap()
        .is_err());
}

#[tokio::test]
async fn gzip_negotiation_preserves_the_original_response_deadline() {
    let config = support::HarnessConfig {
        auth: gateway::AuthConfig {
            user: "fixture".into(),
            password: "value".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let harness = support::Harness::start(config.with_module(
        "catalog",
        support::Reply {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: b"{}".to_vec(),
            chunks: Vec::new(),
            delay_ms: 0,
            hold_open_ms: 0,
        },
    ))
    .await;
    let req = axum::http::Request::get("/api/folders")
        .header("authorization", support::basic_header("fixture", "value"))
        .header("accept-encoding", "gzip")
        .body(Body::empty())
        .unwrap();
    let response = harness.send(req).await;
    assert_eq!(response.status(), 200);
    advance(121).await;
    assert!(
        to_bytes(response.into_body(), 16).await.is_err(),
        "negotiation must not grant a new delivery deadline"
    );
}

#[tokio::test]
async fn a_complete_early_success_still_drives_the_upload_to_completion() {
    let peer = Peer::new();
    let (tx, body) = upload_source();
    let result = peer.forward("POST", Some(1), body, None);
    let mut socket = peer.request_head().await;
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        .await
        .unwrap();
    let (_, reply) = guarded("early success head", result)
        .await
        .unwrap()
        .unwrap();
    tx.send(Bytes::from_static(b"x"))
        .await
        .expect("early success keeps upload open");
    drop(tx);
    assert_eq!(
        guarded("last upload byte", socket.read_u8()).await.unwrap(),
        b'x'
    );
    assert!(to_bytes(reply.into_body(), 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_delivered_complete_body_has_stable_eof_after_the_deadline() {
    let peer = Peer::new();
    let result = peer.forward("GET", None, Body::empty(), ordinary());
    let mut socket = peer.request_head().await;
    socket.write_all(FIXED).await.unwrap();
    socket.write_all(b"ab").await.unwrap();
    let (_, mut reply) = guarded("fixed head", result).await.unwrap().unwrap();
    assert_eq!(
        guarded("final frame", reply.next()).await.unwrap().unwrap(),
        "ab"
    );
    advance(121).await;
    assert!(reply.next().await.is_none());
}

#[tokio::test]
async fn an_early_unknown_length_response_does_not_probe_gzip_before_acknowledging_upload() {
    early_router_reply(None).await;
}

#[tokio::test]
async fn a_duplex_reply_keeps_its_http_body_open_until_the_upload_finishes() {
    early_router_reply(Some(2)).await;
}

async fn early_router_reply(length: Option<usize>) {
    let harness = support::Harness::start(support::HarnessConfig {
        auth: gateway::AuthConfig {
            user: "fixture".into(),
            password: "value".into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .await;
    let peer = Peer::new();
    harness
        .gateway
        .swap_module(gateway::routing::ModuleEndpoint::new("host", 1, &peer.path));
    let (tx, body) = upload_source();
    let req = axum::http::Request::post("/api/config")
        .header("authorization", support::basic_header("fixture", "value"))
        .header("accept-encoding", "gzip")
        .header("content-length", "1")
        .body(body)
        .unwrap();
    let result = tokio::spawn(async move { harness.send(req).await });
    let mut socket = peer.request_head().await;
    let framing = length
        .map(|n| format!("Content-Length: {n}\r\n"))
        .unwrap_or_default();
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{framing}Connection: close\r\n\r\n").as_bytes()).await.unwrap();
    let response = guarded("duplex upload needs the response headers first", result)
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(
        !response.headers().contains_key("content-length"),
        "the HTTP driver must poll through the end of the duplex exchange"
    );
    tx.send(Bytes::from_static(b"x")).await.unwrap();
    drop(tx);
    assert_eq!(
        guarded("acknowledged upload", socket.read_u8())
            .await
            .unwrap(),
        b'x'
    );
    socket.write_all(b"{}").await.unwrap();
    socket.shutdown().await.unwrap();
    assert_eq!(to_bytes(response.into_body(), 2).await.unwrap(), "{}");
}

#[tokio::test]
async fn early_no_content_through_http_keeps_the_final_upload_byte() {
    let harness = support::Harness::start(support::HarnessConfig {
        auth: gateway::AuthConfig {
            user: "fixture".into(),
            password: "value".into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .await;
    let peer = Peer::new();
    harness
        .gateway
        .swap_module(gateway::routing::ModuleEndpoint::new("host", 1, &peer.path));
    let listener = UnixListener::bind(harness.dir.path().join("edge.sock")).unwrap();
    let path = listener
        .local_addr()
        .unwrap()
        .as_pathname()
        .unwrap()
        .to_owned();
    let server = tokio::spawn(async move { axum::serve(listener, harness.router).await.unwrap() });
    let mut client = UnixStream::connect(path).await.unwrap();
    client.write_all(format!("POST /api/config HTTP/1.1\r\nHost: localhost\r\nAuthorization: {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\na",support::basic_header("fixture","value")).as_bytes()).await.unwrap();
    let mut module = peer.request_head().await;
    assert_eq!(guarded("first byte", module.read_u8()).await.unwrap(), b'a');
    module
        .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
        .await
        .unwrap();
    let mut reply = Vec::new();
    guarded("independent 204 response", async {
        while !reply.ends_with(b"\r\n\r\n") {
            reply.push(client.read_u8().await.unwrap());
        }
    })
    .await;
    assert!(reply.starts_with(b"HTTP/1.1 204"));
    client.write_all(b"b").await.unwrap();
    assert_eq!(
        guarded("last byte of upload", module.read_u8())
            .await
            .unwrap(),
        b'b'
    );
    let mut extra = [0];
    assert_eq!(
        guarded("closed after complete upload", client.read(&mut extra))
            .await
            .unwrap(),
        0
    );
    server.abort();
}

#[tokio::test]
async fn early_range_delivers_progress_then_completes_the_still_open_upload() {
    let peer = Peer::new();
    let (tx, upload) = upload_source();
    let result = peer.forward("POST", Some(1), upload, None);
    let mut module = peer.request_head().await;
    module.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1/3\r\nContent-Length: 2\r\n\r\nab").await.unwrap();
    let (head, response) = guarded("range head", result).await.unwrap().unwrap();
    assert_eq!(head.status, 206);
    assert_eq!(head.header("content-length"), Some("2"));
    assert_eq!(
        guarded(
            "entire range before upload completion",
            to_bytes(response.into_body(), 2)
        )
        .await
        .unwrap(),
        "ab"
    );
    tx.send(Bytes::from_static(b"x")).await.unwrap();
    drop(tx);
    assert_eq!(
        guarded("range upload byte", module.read_u8())
            .await
            .unwrap(),
        b'x'
    );
}

#[tokio::test]
async fn module_closing_only_its_response_half_can_still_receive_upload() {
    for (status, response) in [(204, b"HTTP/1.1 204 No Content\r\n\r\n".as_slice()), (206, b"HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nContent-Range: bytes 0-0/2\r\n\r\nx".as_slice())] {
        let peer = Peer::new();
        let (tx,upload) = upload_source();
        let result=peer.forward("POST",Some(2),upload,None);
        let mut module=peer.request_head().await;
        tx.send(Bytes::from_static(b"a")).await.unwrap();
        assert_eq!(module.read_u8().await.unwrap(),b'a');
        module.write_all(response).await.unwrap();
        module.shutdown().await.unwrap(); // only write side: this module still reads
        let (sent,received)=tokio::sync::oneshot::channel();
        let tail=tokio::spawn(async move { let byte=module.read_u8().await; let _=sent.send(byte); });
        // The receiver stays open while the application prepares the last upload byte.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(tx.send(Bytes::from_static(b"b")).await.is_ok(),"half-close does not discard upload"); drop(tx);
        assert_eq!(guarded("module's retained upload tail",received).await.unwrap().unwrap(),b'b');
        let (head,body)=guarded("finished response",result).await.unwrap().unwrap();
        assert_eq!(head.status,status);
        let bytes=to_bytes(body.into_body(),1).await.unwrap();
        assert_eq!(bytes.as_ref(),if status==204 {b"".as_slice()} else {b"x".as_slice()});
        tail.await.unwrap();
    }
}

#[tokio::test]
async fn completed_response_does_not_wait_forever_for_an_idle_open_upload() {
    // Neither absence of FIN nor a response-side half-close tells us whether a peer
    // will read another request byte. The client waits for its known final result.
    for (head, reply) in [(b"HTTP/1.1 204 No Content\r\n\r\n".as_slice(),b"".as_slice()), (b"HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nContent-Range: bytes 0-0/2\r\n\r\nx".as_slice(),b"x".as_slice())] {
        let peer=Peer::new(); let (_sender,upload)=upload_source();
        let result=peer.forward("POST",Some(1),upload,None);
        let mut module=peer.request_head().await;
        module.write_all(head).await.unwrap();
        let received=guarded("completed response must reach the waiting client",async {
            let (_,body)=result.await.unwrap().unwrap(); to_bytes(body.into_body(),1).await.unwrap()
        }).await;
        assert_eq!(received.as_ref(),reply);
    }
}

#[tokio::test]
async fn a_complete_range_does_not_cancel_a_slow_in_progress_upload() {
    let peer = Peer::new();
    let (tx, upload) = upload_source();
    let result = peer.forward("POST", Some(4), upload, ordinary());
    let mut module = peer.request_head().await;
    tx.send(Bytes::from_static(b"a")).await.unwrap();
    assert_eq!(module.read_u8().await.unwrap(), b'a');
    module.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1/3\r\nContent-Length: 2\r\n\r\nxy").await.unwrap();
    let (_, body) = guarded("range progress", result).await.unwrap().unwrap();
    assert_eq!(
        guarded("complete range", to_bytes(body.into_body(), 2))
            .await
            .unwrap(),
        "xy"
    );
    for byte in *b"bcd" {
        time::pause();
        time::advance(Duration::from_secs(2)).await;
        time::resume();
        tx.send(Bytes::copy_from_slice(&[byte])).await.unwrap();
        assert_eq!(
            guarded("forwarded upload progress", module.read_u8())
                .await
                .unwrap(),
            byte
        );
    }
    drop(tx);
}

#[tokio::test]
async fn cancel_after_response_progress_releases_both_sides_of_a_duplex_upload() {
    let peer = Peer::new();
    let (tx, upload) = upload_source();
    let result = peer.forward("POST", Some(2), upload, None);
    let mut module = peer.request_head().await;
    tx.send(Bytes::from_static(b"a")).await.unwrap();
    assert_eq!(module.read_u8().await.unwrap(), b'a');
    module.write_all(FIXED).await.unwrap();
    module.write_all(b"x").await.unwrap();
    let (_, mut reply) = guarded("duplex response", result).await.unwrap().unwrap();
    assert_eq!(
        guarded("progress before cancel", reply.next())
            .await
            .unwrap()
            .unwrap(),
        "x"
    );
    drop(reply);
    guarded("client upload source released", tx.closed()).await;
    assert_eq!(
        guarded("upstream released", module.read(&mut [0]))
            .await
            .unwrap(),
        0
    );
}

#[path = "proxy_transport/post_response.rs"]
mod post_response;
