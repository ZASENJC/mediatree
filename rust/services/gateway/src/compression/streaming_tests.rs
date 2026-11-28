//! Exercise the shipped middleware with a single-slot upstream. Only the test can
//! release another frame or EOF. Timeouts guard stalled tests, never order events.

use std::{convert::Infallible, io, io::Write, sync::Arc, time::Duration};

use axum::{body::Body, extract::Request, http::StatusCode, response::Response};
use bytes::Bytes;
use flate2::write::GzDecoder;
use futures_util::{stream, FutureExt};
use http_body_util::BodyExt;
use tokio::{sync::mpsc, time::timeout};
use tower::{service_fn, Layer, ServiceExt};

use crate::gateway::{AuthConfig, Gateway, GatewayConfig, GzipPool, GzipSlots};
use crate::routing::RoutingTable;
use crate::service::compress_layer;

#[path = "admission_tests.rs"]
mod admission;

const WAIT: Duration = Duration::from_secs(2);

fn source() -> (mpsc::Sender<io::Result<Bytes>>, Body) {
    let (sender, mut receiver) = mpsc::channel(1);
    let stream = stream::poll_fn(move |cx| receiver.poll_recv(cx));
    (sender, Body::from_stream(stream))
}

async fn through_layer(
    method: &str,
    path: &str,
    status: StatusCode,
    headers: &[(&str, &str)],
    upstream: Body,
) -> Response {
    on_gateway(
        Arc::new(test_gateway()),
        method,
        path,
        status,
        &[],
        headers,
        upstream,
    )
    .await
}

fn test_gateway() -> Gateway {
    Gateway::new(
        GatewayConfig::api_only(".", "test"),
        AuthConfig::default(),
        RoutingTable::empty(),
    )
}

async fn on_gateway(
    state: Arc<Gateway>,
    method: &str,
    path: &str,
    status: StatusCode,
    request_headers: &[(&str, &str)],
    headers: &[(&str, &str)],
    upstream: Body,
) -> Response {
    let mut template = Response::builder().status(status);
    for &(name, value) in headers {
        template = template.header(name, value);
    }
    let (mut parts, ()) = template.body(()).unwrap().into_parts();
    parts
        .headers
        .entry("content-type")
        .or_insert("text/plain".parse().unwrap());
    let handler = service_fn(move |request: Request| {
        std::future::ready(Ok::<_, Infallible>(Response::from_parts(
            parts.clone(),
            request.into_body(),
        )))
    });
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("accept-encoding", "gzip");
    for &(name, value) in request_headers {
        request = request.header(name, value);
    }
    let request = request.body(upstream).unwrap();
    axum::middleware::from_fn_with_state(state, compress_layer)
        .layer(handler)
        .oneshot(request)
        .await
        .unwrap()
}

async fn next_data(body: &mut Body) -> Bytes {
    timeout(WAIT, body.frame())
        .await
        .expect("a body frame before upstream EOF")
        .expect("another frame")
        .expect("successful frame")
        .into_data()
        .expect("data")
}

#[tokio::test]
async fn unknown_length_delivers_decodable_prefix_at_threshold_before_eof() {
    let (sender, body) = source();
    let headers = [("vary", "Origin"), ("vary", "User-Agent")];
    let response = through_layer("GET", "/api/folders", StatusCode::OK, &headers, body);
    tokio::pin!(response);
    let mut expected = vec![b'a'; 160];
    sender.try_send(Ok(Bytes::from(expected.clone()))).unwrap();
    assert!(response.as_mut().now_or_never().is_none());
    sender.try_send(Ok(Bytes::from(vec![b'b'; 96]))).unwrap();
    expected.extend_from_slice(&[b'b'; 96]);

    let mut response = timeout(WAIT, response)
        .await
        .expect("headers at 256 bytes, before EOF");
    assert_eq!(response.headers()["content-encoding"], "gzip");
    assert!(!response.headers().contains_key("content-length"));
    let vary: Vec<_> = response
        .headers()
        .get_all("vary")
        .iter()
        .flat_map(|value| value.to_str().unwrap().split(',').map(str::trim))
        .collect();
    assert_eq!(vary, ["Origin", "User-Agent", "accept-encoding"]);
    let mut decoder = GzDecoder::new(Vec::new());
    while decoder.get_ref().len() < expected.len() {
        decoder
            .write_all(&next_data(response.body_mut()).await)
            .unwrap();
        decoder.flush().unwrap();
    }
    assert_eq!(decoder.get_ref(), &expected);

    sender
        .try_send(Ok(Bytes::from_static(b"next title\n")))
        .unwrap();
    tokio::task::yield_now().await;
    assert_eq!(
        sender.capacity(),
        0,
        "a paused consumer must leave the next frame upstream"
    );
    drop(sender);
    let tail = response.into_body().collect().await.unwrap().to_bytes();
    decoder.write_all(&tail).unwrap();
    expected.extend_from_slice(b"next title\n");
    assert_eq!(decoder.finish().unwrap(), expected);
}

#[tokio::test]
async fn declared_length_returns_headers_on_time_and_drop_closes_source() {
    let (sender, body) = source();
    sender
        .try_send(Ok(Bytes::from_static(b"first title\n")))
        .unwrap();
    let mut response = timeout(
        WAIT,
        through_layer(
            "GET",
            "/api/folders",
            StatusCode::OK,
            &[("content-length", "512")],
            body,
        ),
    )
    .await
    .expect("known-length headers while the tail is withheld");
    assert_eq!(response.headers()["content-encoding"], "gzip");
    assert!(!response.headers().contains_key("content-length"));
    assert_eq!(sender.capacity(), 0, "known length needs no probe");
    let mut decoder = GzDecoder::new(Vec::new());
    decoder
        .write_all(&next_data(response.body_mut()).await)
        .unwrap();
    decoder.flush().unwrap();
    assert_eq!(decoder.get_ref(), b"first title\n");
    sender
        .try_send(Ok(Bytes::from_static(b"second title\n")))
        .unwrap();
    drop(response);
    timeout(WAIT, sender.closed())
        .await
        .expect("cancel releases the source even with a queued frame");
}

#[tokio::test]
async fn a_single_source_frame_is_encoded_in_bounded_steps() {
    // The gateway's UDS read buffer is 32 KiB. A local body can supply a larger frame.
    let budget = 32 * 1024;
    let expected: Vec<u8> = (0..=budget).map(|i| b'a' + (i % 26) as u8).collect();
    let (sender, body) = source();
    sender.try_send(Ok(Bytes::from(expected.clone()))).unwrap();
    drop(sender);
    let length = expected.len().to_string();
    let mut response = through_layer(
        "GET",
        "/api/folders",
        StatusCode::OK,
        &[("content-length", &length)],
        body,
    )
    .await;
    let mut decoder = GzDecoder::new(Vec::new());
    decoder
        .write_all(&next_data(response.body_mut()).await)
        .unwrap();
    decoder.flush().unwrap();
    let decoded = decoder.get_ref().len();
    assert!(
        (1..=budget).contains(&decoded),
        "first frame decoded {decoded} input bytes"
    );
    decoder
        .write_all(&response.into_body().collect().await.unwrap().to_bytes())
        .unwrap();
    assert_eq!(decoder.finish().unwrap(), expected);
}

#[test]
fn queued_compression_yields_the_async_worker_and_cancel_releases_the_source() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        // A gate in the sole blocking thread makes the scheduling assertion deterministic.
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = tokio::sync::oneshot::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = gate.blocking_recv();
        });
        ready.await.unwrap();
        let (sender, body) = source();
        sender.try_send(Ok(Bytes::from(vec![b'a'; 256]))).unwrap();
        let mut response = timeout(
            WAIT,
            through_layer(
                "GET",
                "/api/folders",
                StatusCode::OK,
                &[("content-length", "256")],
                body,
            ),
        )
        .await
        .unwrap();
        assert!(
            response.body_mut().frame().now_or_never().is_none(),
            "the async worker must not compress the frame itself"
        );
        assert_eq!(
            sender.capacity(),
            1,
            "the submitted job has received its input slice"
        );
        drop(response);
        assert!(
            sender.is_closed(),
            "a queued blocking job must not retain the source"
        );
        drop(release);
        blocker.await.unwrap();
    });
}

#[tokio::test]
async fn cancelling_a_pending_threshold_probe_drops_the_source() {
    let (sender, body) = source();
    sender
        .try_send(Ok(Bytes::from_static(b"one title")))
        .unwrap();
    let mut response = Box::pin(through_layer(
        "GET",
        "/api/folders",
        StatusCode::OK,
        &[],
        body,
    ));
    assert!(response.as_mut().now_or_never().is_none());
    drop(response);
    assert!(sender.is_closed());
}

#[tokio::test]
async fn empty_and_short_unknown_bodies_keep_the_original_bytes() {
    for size in [0, 1, 255] {
        let chunks = vec![
            Bytes::new(),
            Bytes::from(vec![b'a'; size / 2]),
            Bytes::from(vec![b'a'; size - size / 2]),
        ];
        let body = Body::from_stream(stream::iter(chunks.into_iter().map(Ok::<_, Infallible>)));
        let response = through_layer("GET", "/api/folders", StatusCode::OK, &[], body).await;
        assert!(
            !response.headers().contains_key("content-encoding"),
            "{size} bytes"
        );
        assert_eq!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .as_ref(),
            vec![b'a'; size]
        );
    }
}

#[tokio::test]
async fn upstream_error_before_threshold_returns_existing_failure_response() {
    let body = Body::from_stream(stream::iter([
        Ok(Bytes::from_static(b"one title")),
        Err(io::Error::other("fixture stopped")),
    ]));
    let response = through_layer("GET", "/api/folders", StatusCode::OK, &[], body).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!response.headers().contains_key("content-encoding"));
    let json: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(json, serde_json::json!({"detail": "Internal Server Error"}));
}

#[tokio::test]
async fn upstream_error_after_first_compressed_frame_terminates_the_body() {
    for kind in [io::ErrorKind::Other, io::ErrorKind::TimedOut] {
        assert_stream_error(kind).await;
    }
}

async fn assert_stream_error(kind: io::ErrorKind) {
    let (sender, body) = source();
    sender.try_send(Ok(Bytes::from(vec![b'a'; 256]))).unwrap();
    let mut response = timeout(
        WAIT,
        through_layer("GET", "/api/folders", StatusCode::OK, &[], body),
    )
    .await
    .expect("response before the next source frame");
    let first = next_data(response.body_mut()).await;
    sender
        .try_send(Err(io::Error::new(kind, "fixture stopped")))
        .unwrap();
    drop(sender);
    assert!(
        response.into_body().collect().await.is_err(),
        "no clean EOF after an upstream error"
    );
    let mut decoder = GzDecoder::new(Vec::new());
    decoder.write_all(&first).unwrap();
    assert!(
        decoder.finish().is_err(),
        "an incomplete gzip member must not have a valid trailer"
    );
}

#[tokio::test]
async fn head_negotiates_gzip_like_get_without_polling_an_upstream_frame() {
    for (length, gzip, vary) in [
        (Some("512"), true, true),
        (Some("16"), false, true),
        (None, false, true),
    ] {
        let mut headers = vec![("vary", "Origin")];
        if let Some(length) = length {
            headers.push(("content-length", length));
        }
        let (sender, body) = source();
        let response = timeout(
            WAIT,
            through_layer(
                "HEAD",
                "/assets/credits.txt",
                StatusCode::OK,
                &headers,
                body,
            ),
        )
        .await
        .expect("HEAD must not wait for a data frame");
        assert_eq!(
            response
                .headers()
                .get("content-encoding")
                .map(|v| v.to_str().unwrap()),
            gzip.then_some("gzip")
        );
        assert_eq!(
            response
                .headers()
                .get("content-length")
                .map(|v| v.to_str().unwrap()),
            length.filter(|_| !gzip)
        );
        assert_eq!(
            response
                .headers()
                .get_all("vary")
                .iter()
                .any(|v| v == "accept-encoding"),
            vary
        );
        assert_eq!(response.headers()["vary"], "Origin");
        assert!(response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty());
        assert!(sender.is_closed());
    }
}

#[tokio::test]
async fn cache_control_no_transform_on_request_or_response_preserves_representation() {
    let quoted = [(
        "cache-control",
        r#"private="X-Note, no-transform, X-Other""#,
    )];
    let encoded = on_gateway(
        Arc::new(test_gateway()),
        "GET",
        "/api/folders",
        StatusCode::OK,
        &[],
        &quoted,
        Body::from(vec![b'a'; 300]),
    )
    .await;
    assert_eq!(encoded.headers()["content-encoding"], "gzip");
    let directives = [
        ("cache-control", "public"),
        ("cache-control", "max-age=60, No-Transform"),
    ];
    for (request, reply) in [(&directives[..], &[][..]), (&[][..], &directives[..])] {
        for method in ["GET", "HEAD"] {
            let mut headers = reply.to_vec();
            headers.push(("content-length", "300"));
            let response = on_gateway(
                Arc::new(test_gateway()),
                method,
                "/api/folders",
                StatusCode::OK,
                request,
                &headers,
                Body::from(vec![b'a'; 300]),
            )
            .await;
            assert!(
                !response.headers().contains_key("content-encoding"),
                "{method} {request:?} {reply:?}"
            );
            assert_eq!(response.headers()["content-length"], "300");
            let expected = if method == "HEAD" {
                vec![]
            } else {
                vec![b'a'; 300]
            };
            assert_eq!(
                response
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes()
                    .as_ref(),
                expected
            );
        }
    }
}

#[test]
fn encoder_permit_covers_queued_cleanup_and_waiters_release_their_source() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut gateway = test_gateway();
        gateway.gzip_slots = GzipSlots::new(2);
        let gateway = Arc::new(gateway);
        let slots = gateway.gzip_slots.for_path("/api/folders");
        let get = |body| {
            on_gateway(
                gateway.clone(),
                "GET",
                "/api/folders",
                StatusCode::OK,
                &[],
                &[],
                body,
            )
        };
        let (first_source, body) = source();
        first_source
            .try_send(Ok(Bytes::from(vec![b'x'; 256])))
            .unwrap();
        let mut first = get(body).await;
        next_data(first.body_mut()).await;

        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = tokio::sync::oneshot::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = gate.blocking_recv();
        });
        ready.await.unwrap();
        drop(first);
        assert!(first_source.is_closed());
        assert_eq!(
            slots.available_permits(),
            0,
            "a codec queued for cleanup still owns its permit"
        );

        for plain in ["", "short"] {
            let short = timeout(WAIT, get(Body::from(plain))).await.unwrap();
            assert!(!short.headers().contains_key("content-encoding"));
            assert_eq!(short.into_body().collect().await.unwrap().to_bytes(), plain);
        }
        let (waiting_source, body) = source();
        waiting_source
            .try_send(Ok(Bytes::from(vec![b'y'; 256])))
            .unwrap();
        let mut waiting = Box::pin(get(body));
        assert!(
            waiting.as_mut().now_or_never().is_none(),
            "wait for the codec before returning headers"
        );
        drop(waiting);
        assert!(waiting_source.is_closed());
        assert_eq!(slots.available_permits(), 0);
        drop(release);
        blocker.await.unwrap();
        let permit = timeout(WAIT, slots.acquire())
            .await
            .expect("cleanup releases admission")
            .unwrap();
        drop(permit);
        let resumed = get(Body::from(vec![b'z'; 256])).await;
        assert!(resumed.into_body().collect().await.is_ok());
        assert_eq!(
            slots.available_permits(),
            1,
            "normal finish returns the permit"
        );
    });
}

#[tokio::test]
async fn encoded_partial_and_byte_stream_responses_do_not_probe_or_transform() {
    for (path, status, headers) in [
        ("/api/folders", StatusCode::OK, ("content-encoding", "br")),
        (
            "/api/folders",
            StatusCode::PARTIAL_CONTENT,
            ("content-range", "bytes 0-5/20"),
        ),
        (
            "/api/subtitle-file/1/0/a.vtt",
            StatusCode::OK,
            ("content-type", "text/vtt"),
        ),
    ] {
        let (sender, body) = source();
        let mut response = timeout(
            WAIT,
            on_gateway(
                Arc::new(test_gateway()),
                "GET",
                path,
                status,
                &[("accept-encoding", "br")],
                &[headers],
                body,
            ),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            response
                .headers()
                .get("content-encoding")
                .map(|v| v.to_str().unwrap()),
            (headers.0 == "content-encoding").then_some(headers.1)
        );
        if status == StatusCode::PARTIAL_CONTENT {
            assert_eq!(response.headers()["content-range"], headers.1);
        }
        sender.try_send(Ok(Bytes::from_static(b"sample"))).unwrap();
        assert_eq!(next_data(response.body_mut()).await, "sample");
    }
}

#[tokio::test]
async fn route_deadline_releases_a_stalled_gzip_codec_without_another_body_poll() {
    let slots = GzipPool::new(1);
    let (_hold, input) = source();
    _hold.try_send(Ok(Bytes::from_static(b"first"))).unwrap();
    let mut resp = Response::new(input);
    resp.headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    let end = tokio::time::Instant::now() + Duration::from_secs(120);
    let mut resp = crate::timeouts::RouteDeadline::new(end, "catalog")
        .transform(super::streaming::stream_response(
            resp,
            Some(512),
            &slots,
            true,
        ))
        .await;
    let _ = next_data(resp.body_mut()).await;
    assert_eq!(slots.available_permits(), 0);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();
    let permit = timeout(WAIT, slots.acquire())
        .await
        .expect("stalled response releases codec on deadline")
        .unwrap();
    drop(permit);
    assert!(resp.body_mut().frame().await.unwrap().is_err());
}

#[tokio::test]
async fn gzip_response_headers_already_own_the_encoding_permit() {
    for declared in [Some(256), None] {
        let slots = GzipPool::new(1);
        let response = Response::new(Body::from(vec![b'x'; 256]));
        let response = super::streaming::stream_response(response, declared, &slots, true).await;
        assert_eq!(response.headers()["content-encoding"], "gzip");
        assert_eq!(slots.available_permits(), 0, "gzip headers reserve a codec");
        drop(response);
        assert_eq!(slots.available_permits(), 1, "cancel before the first poll");
    }
}

#[test]
fn gzip_budget_is_split_between_static_and_api_including_on_one_cpu() {
    for (cpus, api_count, static_count) in [(1, 1, 1), (2, 1, 1), (3, 2, 1), (8, 4, 4)] {
        let pools = GzipSlots::new(cpus);
        let api = pools.for_path("/api/folders");
        let assets = pools.for_path("/assets/index.css");
        assert!(!std::ptr::eq(api, assets));
        assert_eq!(api.available_permits(), api_count);
        assert_eq!(assets.available_permits(), static_count);
        assert_eq!(api_count + static_count, cpus.max(2));
        for path in [
            "/modules/ui/index.js",
            "/fonts/cjk.woff2",
            "/site-logo.png",
            "/login-logo.png",
        ] {
            assert!(std::ptr::eq(assets, pools.for_path(path)), "{path}");
        }
    }
}

#[tokio::test]
async fn paused_static_text_leaves_admission_for_an_independent_api_response() {
    // Both responses travel through the production router. Only the test polls each body.
    let dist = std::env::temp_dir().join(format!("gateway-gzip-{}", crate::headers::ulid()));
    let css = ".title { color: blue; }\n".repeat(12);
    std::fs::create_dir_all(dist.join("assets")).unwrap();
    std::fs::write(dist.join("assets/title.css"), css.as_bytes()).unwrap();
    let mut gateway = test_gateway();
    gateway.files = crate::static_files::StaticFiles::from_dist(&dist);
    gateway.gzip_slots = GzipSlots::new(1);
    let gateway = Arc::new(gateway);
    let api_slots = gateway.gzip_slots.for_path("/api/auth/status");
    let asset_slots = gateway.gzip_slots.for_path("/assets/title.css");
    let router = crate::build_router(gateway.clone());
    let get = |path, offered| {
        Request::builder()
            .uri(path)
            .header("accept-encoding", offered)
            .body(Body::empty())
            .unwrap()
    };
    let mut asset = router
        .clone()
        .oneshot(get("/assets/title.css", "gzip"))
        .await
        .unwrap();
    std::fs::remove_dir_all(dist).unwrap();
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(asset.headers()["content-encoding"], "gzip");
    let mut decoder = GzDecoder::new(Vec::new());
    decoder
        .write_all(&next_data(asset.body_mut()).await)
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();
    assert_eq!(
        asset_slots.available_permits(),
        0,
        "static member is unfinished"
    );
    assert_eq!(
        api_slots.available_permits(),
        1,
        "static transfer preserves API admission"
    );

    let api = timeout(
        WAIT,
        router.oneshot(get("/api/auth/status", "gzip, identity;q=0")),
    )
    .await
    .expect("the API obtains its own encoder while the asset is paused")
    .unwrap();
    assert_eq!(api.status(), StatusCode::OK);
    assert_eq!(api.headers()["content-encoding"], "gzip");
    assert_eq!(api_slots.available_permits(), 0);
    let mut json_decoder = GzDecoder::new(Vec::new());
    json_decoder
        .write_all(&api.into_body().collect().await.unwrap().to_bytes())
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&json_decoder.finish().unwrap()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"need_auth": true, "auth_configured": false})
    );
    assert_eq!(api_slots.available_permits(), 1);
    decoder
        .write_all(&asset.into_body().collect().await.unwrap().to_bytes())
        .unwrap();
    assert_eq!(decoder.finish().unwrap(), css.as_bytes());
    assert_eq!(asset_slots.available_permits(), 1);
}

#[tokio::test]
async fn delivered_gzip_footer_remains_complete_even_after_idle_timer_cleanup() {
    let slots = GzipPool::new(1);
    let response = Response::new(Body::from(vec![b'x'; 512]));
    let end = tokio::time::Instant::now() + Duration::from_secs(60);
    let mut reply = crate::timeouts::RouteDeadline::new(end, "catalog")
        .transform(super::streaming::stream_response(
            response,
            Some(512),
            &slots,
            true,
        ))
        .await;
    // One bounded input slice and the gzip footer. Pause only after receiving them.
    let _ = reply.body_mut().frame().await.unwrap().unwrap();
    let _ = reply.body_mut().frame().await.unwrap().unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::task::yield_now().await;
    assert!(reply.body_mut().frame().await.is_none());
}
