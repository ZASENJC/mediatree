//! HTTP/1.1 interim responses and per-hop fields are local to the upstream connection.
mod support;

use axum::body::Body;
use gateway::proxy::{self, UpstreamRequest};
use http_body_util::BodyExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn the_final_head_after_early_hints_describes_the_forwarded_body() {
    let dir = support::TempDir::new("hints");
    let path = dir.path().join("hints.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        while stream.read_line(&mut line).await.unwrap() != 0 && line != "\r\n" {
            line.clear();
        }
        stream
            .get_mut()
            .write_all(
                b"HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\nX-Label: \xe9\r\n\r\nok",
            )
            .await
            .unwrap();
    });
    let request = UpstreamRequest {
        method: "GET".into(),
        target: "/notes".into(),
        headers: vec![],
    };
    let (head, body) = proxy::forward(path.to_str().unwrap(), &request, Body::empty(), None)
        .await
        .unwrap();
    assert_eq!(head.status, 200);
    let label = head.headers.iter().find(|(k, _)| k == "x-label").unwrap();
    assert_eq!(label.1.as_bytes(), b"\xe9");
    assert_eq!(body.into_body().collect().await.unwrap().to_bytes(), "ok");
    peer.await.unwrap();
}

#[tokio::test]
async fn a_strong_validator_round_trips_opaque_octets_to_the_module() {
    use axum::{
        http::{header, HeaderMap, HeaderValue, Request, StatusCode},
        routing::get,
        Router,
    };
    let harness = support::Harness::start(support::HarnessConfig::default()).await;
    let socket = harness.dir.path().join("validator.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    harness
        .gateway
        .swap_module(gateway::routing::ModuleEndpoint::new(
            "host",
            1,
            socket.to_str().unwrap(),
        ));
    let tag = HeaderValue::from_bytes(b"\"library-\xe9\"").unwrap();
    let module = Router::new().route(
        "/api/version",
        get(move |headers: HeaderMap| {
            let tag = tag.clone();
            async move {
                let status = if headers
                    .get(header::IF_MATCH)
                    .is_some_and(|value| value != tag)
                {
                    StatusCode::PRECONDITION_FAILED
                } else {
                    StatusCode::OK
                };
                (status, [(header::ETAG, tag)], "fixture")
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, module).await.unwrap() });
    let initial = harness
        .send(Request::get("/api/version").body(Body::empty()).unwrap())
        .await;
    assert_eq!(initial.status(), StatusCode::OK);
    let preserved = initial.headers()[header::ETAG].clone();
    assert_eq!(preserved.as_bytes(), b"\"library-\xe9\"");
    let check = Request::get("/api/version")
        .header(header::IF_MATCH, preserved)
        .body(Body::empty())
        .unwrap();
    assert_eq!(harness.send(check).await.status(), StatusCode::OK);
    server.abort();
}
