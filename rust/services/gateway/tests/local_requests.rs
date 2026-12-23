//! Ordinary SDK links and small, bounded JSON requests through the assembled router.
mod support;

use axum::{
    body::{Body, Bytes},
    extract::DefaultBodyLimit,
    http::{Request, StatusCode},
};
use futures_util::{stream, StreamExt};
use serde_json::Value;
use std::{
    convert::Infallible,
    sync::atomic::{AtomicUsize, Ordering},
    sync::Arc,
};
use support::{basic_header, Harness, HarnessConfig, Reply};
use tower::ServiceExt;

fn configured() -> HarnessConfig {
    HarnessConfig {
        auth: gateway::AuthConfig {
            user: "b8admin".into(),
            password: "B8MatrixPass1".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[tokio::test]
async fn sdk_media_links_reach_playback_and_artwork_with_original_target() {
    let harness = Harness::start(
        configured()
            .with_module("playback", Reply::bytes(200, "video/mp4", b"video"))
            .with_module("artwork", Reply::bytes(200, "image/jpeg", b"cover")),
    )
    .await;
    let (_, _, body) = harness
        .request(
            "POST",
            "/api/media-token",
            &[("authorization", &basic_header("b8admin", "B8MatrixPass1"))],
            None,
        )
        .await;
    let value: Value = serde_json::from_slice(&body).unwrap();
    // ':' is the only character encodeURIComponent escapes in a normally issued token.
    let encoded = value["token"].as_str().unwrap().replace(':', "%3A");
    for (module, path, expected) in [
        ("playback", "/api/stream/5", "video"),
        ("artwork", "/api/cover/5", "cover"),
    ] {
        let target = format!("{path}?label=a%2Bb&token={encoded}");
        let (status, _, bytes) = harness.get(&target).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, expected.as_bytes());
        assert_eq!(harness.modules[module].last().await.target, target);
    }
    // Separately exercise a query with repeated names (the normal SDK links above have one token).
    let repeated = format!("/api/stream/5?token=&token={encoded}");
    let (status, _, bytes) = harness.get(&repeated).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"video");
    assert_eq!(harness.modules["playback"].last().await.target, repeated);
}

#[tokio::test]
async fn sdk_download_link_retains_raw_binding_and_is_single_use() {
    let harness = Harness::start(
        configured().with_module("backup", Reply::bytes(200, "application/gzip", b"fixture")),
    )
    .await;
    let bound = "/api/backup?backup_type=%66ull&%64l=previous-link&label=a+b";
    let (_, _, body) = harness
        .request(
            "POST",
            "/api/download-token",
            &[
                ("authorization", &basic_header("b8admin", "B8MatrixPass1")),
                ("content-type", "application/json"),
            ],
            Some(&serde_json::json!({"method":"GET","path":bound}).to_string()),
        )
        .await;
    let value: Value = serde_json::from_slice(&body).unwrap();
    let encoded = value["token"].as_str().unwrap().replace(':', "%3A");
    let target = format!("{bound}&dl={encoded}");
    let (status, _, body) = harness.get(&target).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"fixture");
    assert_eq!(harness.modules["backup"].last().await.target, target);
    assert_eq!(harness.get(&target).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn local_json_enforces_the_budget_while_reading_frames() {
    let harness = Harness::start(configured()).await;
    let router = harness.router.layer(DefaultBodyLimit::max(2));
    for (suffix, expected) in [
        ("}", StatusCode::CONFLICT),
        ("} ", StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let polls = Arc::new(AtomicUsize::new(0));
        let seen = polls.clone();
        let chunks = stream::iter(["{", suffix, ""]).map(move |text| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Infallible>(Bytes::from_static(text.as_bytes()))
        });
        let req = Request::post("/api/auth/setup")
            .header("content-type", "application/json")
            .body(Body::from_stream(chunks))
            .unwrap();
        let response = router.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::PAYLOAD_TOO_LARGE {
            assert_eq!(polls.load(Ordering::SeqCst), 2);
        }
    }
    let req = Request::post("/api/auth/login")
        .body(Body::from("{} "))
        .unwrap();
    assert_eq!(
        router.oneshot(req).await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}
