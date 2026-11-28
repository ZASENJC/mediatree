use crate::{
    gateway::{AuthConfig, Gateway, GatewayConfig, GzipSlots},
    routing::RoutingTable,
    service::compress_layer,
    timeouts::{RouteDeadline, LOCAL_MS},
};
use axum::{body::Body, extract::Request, http::StatusCode, response::Response};
use futures_util::FutureExt;
use http_body_util::BodyExt;
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::time::{advance, Instant};
use tower::{service_fn, Layer, ServiceExt};

fn single_slot_gateway(auth: AuthConfig) -> Arc<Gateway> {
    let mut gateway = Gateway::new(
        GatewayConfig::api_only(".", "test"),
        auth,
        RoutingTable::empty(),
    );
    gateway.gzip_slots = GzipSlots::new(1);
    Arc::new(gateway)
}

#[tokio::test(start_paused = true)]
async fn offline_playback_delivers_503_headers_within_one_second() {
    const PATH: &str = "/api/stream/5";
    const GZIP: &str = "gzip, identity;q=0";
    let gateway = single_slot_gateway(AuthConfig {
        user: "reader".into(),
        password: "fixture-password".into(),
        ..AuthConfig::default()
    });
    let token = gateway
        .auth()
        .state
        .sign_session(i64::MAX, "offline")
        .unwrap();
    let router = crate::build_router(gateway.clone());
    for (offer, busy, representation) in [
        ("identity", true, Some("identity")),
        (GZIP, false, Some("gzip")),
        ("br, *;q=0", true, None),
        (GZIP, true, None),
    ] {
        let _held = if busy {
            Some(gateway.gzip_slots.for_path(PATH).acquire().await.unwrap())
        } else {
            None
        };
        let request = Request::builder()
            .uri(PATH)
            .header("authorization", format!("Bearer {token}"))
            .header("accept-encoding", offer)
            .header("origin", "https://example.test")
            .body(Body::empty())
            .unwrap();
        let start = Instant::now();
        let response =
            tokio::time::timeout(Duration::from_secs(1), router.clone().oneshot(request))
                .await
                .unwrap_or_else(|_| {
                    panic!("{offer}, busy={busy}: offline headers missed one second")
                })
                .unwrap();
        let elapsed = start.elapsed(); // Capture header delivery before polling the body.
        eprintln!(
            "offline offer={offer:?} busy={busy} headers_ms={} status={}",
            elapsed.as_millis(),
            response.status()
        );
        assert!(
            elapsed <= Duration::from_secs(1),
            "{offer}, busy={busy}: {elapsed:?}"
        );
        assert_offline_response(response, representation).await;
    }
}

async fn assert_offline_response(response: Response, representation: Option<&str>) {
    use flate2::read::GzDecoder;
    use std::io::Read;

    const ENVELOPE: &str =
        r#"{"detail":"模块暂不可用","code":"module_unavailable","module":"playback"}"#;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let headers = response.headers();
    assert_eq!(headers["vary"], "accept-encoding");
    assert_eq!(headers["access-control-allow-origin"], "*");
    assert_eq!(
        headers.get("content-type").map(|v| v.to_str().unwrap()),
        representation.map(|_| "application/json")
    );
    assert_eq!(
        headers.get("content-encoding").map(|v| v.to_str().unwrap()),
        representation.filter(|coding| *coding == "gzip")
    );
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    if representation == Some("gzip") {
        let mut decoded = String::new();
        GzDecoder::new(&bytes[..])
            .read_to_string(&mut decoded)
            .unwrap();
        assert_eq!(decoded, ENVELOPE);
    } else {
        assert_eq!(
            bytes.as_ref(),
            representation.map_or(&[][..], |_| ENVELOPE.as_bytes())
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_same_error_envelope_without_an_offline_decision_can_wait_for_gzip() {
    let gateway = single_slot_gateway(AuthConfig::default());
    let path = "/api/stream/5";
    let held = gateway.gzip_slots.for_path(path).acquire().await.unwrap();
    // A proxy error can use exactly the same local envelope as an offline route.
    let handler = service_fn(|_: Request| {
        std::future::ready(Ok::<_, Infallible>(crate::local::module_unavailable(
            "playback",
        )))
    });
    let request = Request::builder()
        .uri(path)
        .header("origin", "https://example.test")
        .header("accept-encoding", "gzip, identity;q=0")
        .body(Body::empty())
        .unwrap();
    let headers = axum::middleware::from_fn_with_state(gateway, compress_layer)
        .layer(handler)
        .oneshot(request);
    tokio::pin!(headers);
    assert!(headers.as_mut().now_or_never().is_none());
    advance(Duration::from_secs(2)).await;
    assert!(headers.as_mut().now_or_never().is_none());
    drop(held);
    let response = tokio::time::timeout(Duration::from_secs(1), headers)
        .await
        .unwrap()
        .unwrap();
    assert_offline_response(response, Some("gzip")).await;
}

#[tokio::test(start_paused = true)]
async fn expired_encoding_work_keeps_the_original_error_and_retry_fields() {
    let gateway = single_slot_gateway(AuthConfig::default());
    let _occupied = gateway
        .gzip_slots
        .for_path("/api/version")
        .acquire()
        .await
        .unwrap();

    // Exercise admission expiry and the same wait interrupted by a shorter route deadline.
    for (route_limit, status) in [
        (None, StatusCode::SERVICE_UNAVAILABLE),
        (Some(25), StatusCode::TOO_MANY_REQUESTS),
        (Some(25), StatusCode::UNAUTHORIZED),
    ] {
        let handler = service_fn(move |_: Request| {
            let mut response = Response::builder()
                .status(status)
                .header("retry-after", "120")
                .header("cache-control", "private")
                .header("vary", "Origin")
                .header("content-type", "application/json")
                .header("etag", "\"error\"")
                .body(Body::from(r#"{"detail":"retry later"}"#))
                .unwrap();
            if status == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    "www-authenticate",
                    "Basic realm=\"fixture\"".parse().unwrap(),
                );
            }
            if let Some(ms) = route_limit {
                response.extensions_mut().insert(RouteDeadline::new(
                    Instant::now() + Duration::from_millis(ms),
                    "host",
                ));
            }
            std::future::ready(Ok::<_, Infallible>(response))
        });
        let request = Request::builder()
            .uri("/api/version")
            .header("accept-encoding", "gzip, identity;q=0")
            .header("origin", "https://example.test")
            .body(Body::empty())
            .unwrap();
        let task = axum::middleware::from_fn_with_state(gateway.clone(), compress_layer)
            .layer(handler)
            .oneshot(request);
        tokio::pin!(task);
        assert!(task.as_mut().now_or_never().is_none());
        advance(Duration::from_millis(route_limit.unwrap_or(LOCAL_MS))).await;
        let response = task.await.unwrap();
        assert_eq!(response.status(), status);
        if status == StatusCode::UNAUTHORIZED {
            assert_eq!(
                response.headers()["www-authenticate"],
                "Basic realm=\"fixture\""
            );
        }
        assert_eq!(
            response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
            Some("120")
        );
        assert_eq!(response.headers()["cache-control"], "private");
        assert_eq!(response.headers()["access-control-allow-origin"], "*");
        assert_eq!(
            response
                .headers()
                .get_all("vary")
                .iter()
                .map(|v| v.to_str().unwrap())
                .collect::<Vec<_>>(),
            ["Origin", "accept-encoding"]
        );
        for field in ["content-type", "content-encoding", "etag"] {
            assert!(!response.headers().contains_key(field));
        }
        assert!(response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty());
    }
}
