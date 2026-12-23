use crate::{
    gateway::{AuthConfig, Gateway, GatewayConfig, GzipSlots},
    routing::RoutingTable,
    service::compress_layer,
    timeouts::RouteDeadline,
};
use axum::{body::Body, extract::Request, http::StatusCode, response::Response};
use bytes::Bytes;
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

#[tokio::test]
async fn an_offline_module_is_reported_in_whatever_coding_is_possible() {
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
        let pool = gateway.gzip_slots.for_path(PATH);
        let _held = busy.then(|| pool.try_acquire().unwrap());
        let request = Request::builder()
            .uri(PATH)
            .header("authorization", format!("Bearer {token}"))
            .header("accept-encoding", offer)
            .header("origin", "https://example.test")
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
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
async fn an_error_that_cannot_be_encoded_keeps_its_status_and_retry_fields() {
    let gateway = single_slot_gateway(AuthConfig::default());
    let pool = gateway.gzip_slots.for_path("/api/version");
    let _occupied = pool.try_acquire().unwrap();

    // The client refuses a plain error, or the error stalls until the route's deadline.
    for (offer, stalls, status) in [
        ("gzip, identity;q=0", false, StatusCode::SERVICE_UNAVAILABLE),
        ("gzip, identity;q=0", false, StatusCode::TOO_MANY_REQUESTS),
        ("gzip", true, StatusCode::UNAUTHORIZED),
    ] {
        let handler = service_fn(move |_: Request| {
            let mut response = Response::builder()
                .status(status)
                .header("retry-after", "120")
                .header("cache-control", "private")
                .header("vary", "Origin")
                .header("content-type", "application/json")
                .header("etag", "\"error\"")
                .body(if stalls {
                    Body::from_stream(futures_util::stream::pending::<Result<Bytes, Infallible>>())
                } else {
                    Body::from(r#"{"detail":"retry later"}"#)
                })
                .unwrap();
            if status == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    "www-authenticate",
                    "Basic realm=\"fixture\"".parse().unwrap(),
                );
            }
            let end = Instant::now() + Duration::from_millis(25);
            let deadline = RouteDeadline::new(end, "host");
            response.extensions_mut().insert(deadline);
            std::future::ready(Ok::<_, Infallible>(response))
        });
        let request = Request::builder()
            .uri("/api/version")
            .header("accept-encoding", offer)
            .header("origin", "https://example.test")
            .body(Body::empty())
            .unwrap();
        let task = axum::middleware::from_fn_with_state(gateway.clone(), compress_layer)
            .layer(handler)
            .oneshot(request);
        tokio::pin!(task);
        let answered = task.as_mut().now_or_never();
        assert_eq!(answered.is_none(), stalls);
        let response = match answered {
            Some(response) => response.unwrap(),
            None => {
                advance(Duration::from_millis(25)).await;
                task.await.unwrap()
            }
        };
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
