//! Final representations of gateway errors and SPA deep links, through the shipped router.
mod support;

use axum::http::StatusCode;
use flate2::read::GzDecoder;
use std::io::Read;
use support::{basic_header, Harness, HarnessConfig, Reply};

const GZIP: &str = "gzip, identity;q=0";
const UNAVAILABLE: &str = "br, *;q=0";
const ORIGIN: (&str, &str) = ("origin", "https://example.test");
const STREAM: &str = "/api/stream/5";
const ERROR: &str = r#"{"detail":"模块暂不可用","code":"module_unavailable","module":"playback"}"#;

fn decode_gzip(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut result).unwrap();
    result
}

#[tokio::test]
async fn offline_playback_keeps_503_and_returns_the_acceptable_envelope() {
    let h = Harness::start(HarnessConfig::configured()).await;
    let auth = basic_header("b8admin", "B8MatrixPass1");
    for offer in ["identity", GZIP, UNAVAILABLE] {
        let (status, headers, bytes) = h
            .request(
                "GET",
                STREAM,
                &[ORIGIN, ("authorization", &auth), ("accept-encoding", offer)],
                None,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{offer}: {headers:?}"
        );
        assert_eq!(headers["access-control-allow-origin"], "*");
        assert_eq!(headers["vary"], "accept-encoding");
        if offer == UNAVAILABLE {
            assert!(bytes.is_empty());
            assert!(!headers.contains_key("content-type"));
            assert!(!headers.contains_key("content-encoding"));
        } else {
            assert_eq!(headers["content-type"], "application/json");
            let envelope = if offer == GZIP {
                assert_eq!(headers["content-encoding"], "gzip");
                decode_gzip(&bytes)
            } else {
                assert!(!headers.contains_key("content-encoding"));
                bytes
            };
            assert_eq!(envelope, ERROR.as_bytes());
        }
    }
}

#[tokio::test]
async fn a_bodyless_503_keeps_retry_controls_and_drops_entity_metadata() {
    let mut reply = Reply::bytes(503, "text/plain", b"retry later");
    reply.headers.extend([
        ("retry-after".into(), "120".into()),
        ("cache-control".into(), "no-store, no-transform".into()),
        ("etag".into(), "\"unavailable\"".into()),
        ("content-language".into(), "en".into()),
        ("repr-digest".into(), "sha-256=:fixture:".into()),
    ]);
    let h = Harness::start(HarnessConfig::default().with_module("host", reply)).await;
    for (index, offer) in ["identity", GZIP, UNAVAILABLE].into_iter().enumerate() {
        let (status, headers, bytes) = h
            .request(
                "GET",
                "/api/version",
                &[ORIGIN, ("accept-encoding", offer)],
                None,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{offer}: {headers:?}"
        );
        assert_eq!(headers["retry-after"], "120");
        assert_eq!(headers["cache-control"], "no-store, no-transform");
        assert_eq!(headers["access-control-allow-origin"], "*");
        assert_eq!(headers["vary"], "accept-encoding");
        if offer == "identity" {
            assert_eq!(bytes, b"retry later");
        } else {
            assert!(bytes.is_empty());
            for field in [
                "etag",
                "content-type",
                "content-encoding",
                "content-language",
                "repr-digest",
            ] {
                assert!(!headers.contains_key(field), "{field}: {headers:?}");
            }
            if let Some(length) = headers.get("content-length") {
                assert_eq!(length, "0");
            }
        }
        assert_eq!(h.modules["host"].requests().await.len(), index + 1);
    }
}

#[tokio::test]
async fn a_missing_route_and_a_missing_owner_are_distinct() {
    let h = Harness::start(HarnessConfig::configured()).await;
    let auth = basic_header("b8admin", "B8MatrixPass1");
    for (path, expected) in [
        ("/api/nonexistent", StatusCode::NOT_FOUND),
        (STREAM, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let headers = [
            ORIGIN,
            ("authorization", auth.as_str()),
            ("accept-encoding", UNAVAILABLE),
        ];
        let (status, reply, bytes) = h.request("GET", path, &headers, None).await;
        assert_eq!(status, expected, "{path}");
        assert!(bytes.is_empty());
        assert_eq!(reply["access-control-allow-origin"], "*");
        assert_eq!(reply["vary"], "accept-encoding");
    }
}

#[tokio::test]
async fn deep_link_get_and_head_negotiate_the_final_html() {
    let index = format!(
        "<!doctype html><title>MediaTree</title><main>{}</main>",
        "page".repeat(96)
    );
    let h = Harness::start(HarnessConfig::configured().with_index(&index)).await;
    let auth = basic_header("b8admin", "B8MatrixPass1");
    for authenticated in [true, false] {
        for offer in [GZIP, "identity", UNAVAILABLE] {
            let mut request = vec![ORIGIN, ("accept-encoding", offer)];
            if authenticated {
                request.push(("authorization", &auth));
            }
            let (status, get, bytes) = h.request("GET", "/favorites", &request, None).await;
            let (head_status, head, head_bytes) =
                h.request("HEAD", "/favorites", &request, None).await;
            assert_eq!(head_status, status);
            assert!(head_bytes.is_empty());
            for field in ["content-type", "content-encoding", "content-length", "vary"] {
                assert_eq!(head.get(field), get.get(field), "HEAD {offer}: {field}");
            }
            assert!(!get.contains_key("access-control-allow-origin"));
            assert!(!head.contains_key("access-control-allow-origin"));
            if offer == UNAVAILABLE {
                assert_eq!(status, StatusCode::NOT_ACCEPTABLE);
                assert!(bytes.is_empty());
            } else {
                assert_eq!(status, StatusCode::OK, "{offer}: {get:?}");
                assert_eq!(get["content-type"], "text/html; charset=utf-8");
                if offer == GZIP {
                    assert_eq!(
                        get.get("content-encoding").map(String::as_str),
                        Some("gzip"),
                        "{get:?}"
                    );
                    assert_eq!(decode_gzip(&bytes), index.as_bytes());
                } else {
                    assert_eq!(bytes, index.as_bytes());
                    assert_eq!(get["content-length"], index.len().to_string());
                }
            }
            assert_eq!(get["vary"], "accept-encoding");
        }
    }
}

#[tokio::test]
async fn preflight_auth_and_an_available_byte_stream_keep_their_own_semantics() {
    let h = Harness::start(
        HarnessConfig::configured()
            .with_index("index")
            .with_module("playback", Reply::bytes(200, "text/plain", b"stream")),
    )
    .await;
    let (status, headers, bytes) = h
        .request(
            "OPTIONS",
            STREAM,
            &[
                ORIGIN,
                ("access-control-request-method", "GET"),
                ("accept-encoding", UNAVAILABLE),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"OK");
    assert_eq!(headers["access-control-allow-origin"], "*");
    assert!(!headers.contains_key("vary"));
    for (method, offer) in [("GET", "identity"), ("GET", GZIP), ("OPTIONS", UNAVAILABLE)] {
        let (status, headers, bytes) = h
            .request(method, STREAM, &[ORIGIN, ("accept-encoding", offer)], None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        if offer == UNAVAILABLE {
            assert!(bytes.is_empty());
        } else {
            let detail = if offer == GZIP {
                assert_eq!(headers["content-encoding"], "gzip");
                decode_gzip(&bytes)
            } else {
                bytes
            };
            assert_eq!(detail, br#"{"detail":"Unauthorized"}"#);
        }
        assert_eq!(headers["access-control-allow-origin"], "*");
    }
    assert!(h.modules["playback"].requests().await.is_empty());
    let auth = basic_header("b8admin", "B8MatrixPass1");
    for offer in ["identity", GZIP] {
        let (status, headers, bytes) = h
            .request(
                "GET",
                STREAM,
                &[ORIGIN, ("authorization", &auth), ("accept-encoding", offer)],
                None,
            )
            .await;
        assert_eq!(headers["access-control-allow-origin"], "*");
        if offer == "identity" {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(bytes, b"stream");
        } else {
            assert_eq!(status, StatusCode::NOT_ACCEPTABLE);
            assert!(bytes.is_empty());
        }
    }
    assert_eq!(h.modules["playback"].requests().await.len(), 2);
}
