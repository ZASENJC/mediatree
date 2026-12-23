//! Exercise content negotiation and validators through the shipped router and UDS proxy.

mod support;

use std::{io::Read, sync::Arc};

use axum::{
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use flate2::read::GzDecoder;
use gateway::routing::{ModuleEndpoint, RoutingTable};
use http_body_util::BodyExt;
use support::{Harness, HarnessConfig, MockModule, Received, Reply};

const PATH: &str = "/api/version";
const SOURCE_TAG: &str = "\"source,1\"";
const LARGE: &[u8] = &[b'x'; 300];
const SMALL: &[u8] = b"hello";
const DIGEST_FIELDS: &[&str] = &["content-digest", "repr-digest", "digest", "content-md5"];

async fn module(handler: impl Fn(&Received) -> Reply + Send + Sync + 'static) -> Harness {
    let mut harness = Harness::start(HarnessConfig::default()).await;
    let upstream = MockModule::start_with(harness.dir.path(), "host", Arc::new(handler)).await;
    harness
        .gateway
        .set_routes(RoutingTable::with_modules([ModuleEndpoint::new(
            "host",
            1,
            upstream.socket.to_string_lossy(),
        )]));
    harness.modules.insert("host".into(), upstream);
    harness
}

fn source(req: &Received) -> Reply {
    let mut reply = Reply::bytes(200, "text/plain", LARGE);
    reply.headers.push(("vary".into(), "Origin".into()));
    reply.headers.push(("etag".into(), SOURCE_TAG.into()));
    if req
        .header("if-none-match")
        .is_some_and(|v| v.trim_start_matches("W/") == SOURCE_TAG)
    {
        reply.status = 304;
        // A 304 can omit Content-Type even though the corresponding GET is text.
        reply.headers.retain(|(k, _)| k != "content-type");
    }
    const SHA: &str = "DU4sqenLztenpTgOsp4aN4O5ttDbct42oQUQOOHB+8c=";
    for (field, value) in [
        ("content-digest", format!("sha-256=:{SHA}:")),
        ("repr-digest", format!("sha-256=:{SHA}:")),
        ("digest", format!("SHA-256={SHA}")),
        ("content-md5", "ikh26lXZmKXZHtWdt5avKA==".to_owned()),
    ] {
        reply.headers.push((field.into(), value));
    }
    if req.method == "HEAD" || reply.status == 304 {
        reply.body.clear();
        reply
            .headers
            .retain(|(k, _)| k != "content-digest" && k != "content-md5");
    }
    reply
}

async fn request(
    h: &Harness,
    method: &str,
    fields: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(PATH);
    for &(name, value) in fields {
        builder = builder.header(name, value);
    }
    let received = &h.modules["host"].received;
    let before = received.lock().await.len();
    let (parts, body) = h
        .send(builder.body(Body::empty()).unwrap())
        .await
        .into_parts();
    let body = body.collect().await.unwrap().to_bytes().to_vec();
    let seen = received.lock().await;
    assert_eq!(
        seen.len(),
        before + 1,
        "one upstream call for {method} {fields:?}"
    );
    assert_eq!(seen[before].method, method);
    assert_eq!(seen[before].target, PATH);
    (parts.status, parts.headers, body)
}

fn decode(bytes: &[u8]) -> Vec<u8> {
    let mut plain = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut plain).unwrap();
    plain
}

fn vary(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all("vary")
        .iter()
        .flat_map(|v| v.to_str().unwrap().split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .collect()
}

#[tokio::test]
async fn selects_the_offered_coding_across_fields_and_weights() {
    let h = module(source).await;
    for (offer, gzip) in [
        (vec!["gzip;Q=0"], false),
        (vec!["br", "GZIP"], true),
        (vec!["br, GZIP"], true),
        (vec!["identity;q=1, gzip;Q=0.3"], false),
        (vec!["identity;q=0.2, *;q=0.7"], true),
        (vec!["*;q=1, gzip;q=0"], false),
        (vec![""], false),
        (vec![], false),
    ] {
        let fields: Vec<_> = offer.iter().map(|v| ("accept-encoding", *v)).collect();
        let (status, headers, body) = request(&h, "GET", &fields).await;
        assert_eq!(status, StatusCode::OK, "{offer:?}");
        assert_eq!(headers.get("content-encoding").is_some(), gzip, "{offer:?}");
        assert_eq!(if gzip { decode(&body) } else { body }, LARGE);
    }
}

#[tokio::test]
async fn never_returns_an_unacceptable_identity_even_below_the_threshold() {
    for declared in [true, false] {
        let h = module(move |_| {
            let mut reply = Reply::bytes(200, "text/plain", SMALL);
            if !declared {
                reply.headers.retain(|(k, _)| k != "content-length");
            }
            reply
        })
        .await;
        let (status, headers, body) =
            request(&h, "GET", &[("accept-encoding", "gzip, identity;q=0")]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-encoding"], "gzip");
        assert_eq!(decode(&body), SMALL);
        let (status, _, body) = request(&h, "GET", &[("accept-encoding", "br, *;q=0")]).await;
        assert_eq!(status, StatusCode::NOT_ACCEPTABLE);
        assert!(body.is_empty());
    }
}

#[tokio::test]
async fn preencoded_and_partial_responses_keep_their_bytes_when_acceptable() {
    for (coding, status) in [(Some("gzip"), 200), (None, 206)] {
        let wire = if coding.is_some() {
            support::gzip(SMALL)
        } else {
            SMALL.to_vec()
        };
        let source_wire = wire.clone();
        let h = module(move |_| {
            let mut reply = Reply::bytes(status, "text/plain", &source_wire);
            reply.headers.push(("etag".into(), SOURCE_TAG.into()));
            if let Some(coding) = coding {
                reply
                    .headers
                    .push(("content-encoding".into(), coding.into()));
            }
            if status == 206 {
                reply
                    .headers
                    .push(("content-range".into(), "bytes 0-4/300".into()));
            }
            reply
        })
        .await;
        let mut fields = vec![("accept-encoding", "br, gzip")];
        if status == 206 {
            fields.push(("range", "bytes=0-4"));
        }
        let (ok, headers, body) = request(&h, "GET", &fields).await;
        assert_eq!(ok.as_u16(), status);
        assert_eq!(headers["etag"], SOURCE_TAG);
        if status == 206 {
            assert_eq!(headers["content-range"], "bytes 0-4/300");
        }
        assert_eq!(body, wire);
        assert_eq!(
            headers.get("content-encoding").map(|v| v.to_str().unwrap()),
            coding
        );
        assert_eq!(headers["content-length"], wire.len().to_string());
        fields[0] = ("accept-encoding", "br, *;q=0");
        let (rejected, _, _) = request(&h, "GET", &fields).await;
        assert_eq!(rejected, StatusCode::NOT_ACCEPTABLE);
    }
}

#[tokio::test]
async fn vary_and_validators_describe_each_get_head_and_revalidation() {
    let h = module(source).await;
    for offer in ["identity", "gzip"] {
        let (_, get, bytes) = request(&h, "GET", &[("accept-encoding", offer)]).await;
        let tag = get["etag"].to_str().unwrap();
        if offer == "gzip" {
            assert_ne!(tag, SOURCE_TAG);
            assert_eq!(decode(&bytes), LARGE);
        } else {
            assert_eq!(tag, SOURCE_TAG);
            assert_eq!(bytes, LARGE);
        }
        for field in DIGEST_FIELDS {
            assert_eq!(get.contains_key(*field), offer == "identity");
        }
        assert_eq!(vary(&get), ["origin", "accept-encoding"]);
        for method in ["GET", "HEAD"] {
            let list = format!(r#""old,tag", {tag}"#);
            let (status, headers, body) = request(
                &h,
                method,
                &[("accept-encoding", offer), ("if-none-match", &list)],
            )
            .await;
            assert_eq!(status, StatusCode::NOT_MODIFIED, "{method} {offer}");
            assert!(body.is_empty());
            assert_eq!(vary(&headers), vary(&get));
            assert_eq!(headers["etag"], tag);
            for field in ["content-digest", "content-md5"] {
                assert!(!headers.contains_key(field));
            }
            for field in ["repr-digest", "digest"] {
                assert_eq!(headers.get(field), get.get(field));
            }
            assert!(!headers.contains_key("content-encoding"));
            if let Some(length) = headers.get("content-length") {
                assert_eq!(Some(length), get.get("content-length"));
            }
        }
        let (status, head, body) = request(&h, "HEAD", &[("accept-encoding", offer)]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.is_empty());
        assert_eq!(vary(&head), vary(&get));
        for field in [
            "etag",
            "content-length",
            "content-encoding",
            "repr-digest",
            "digest",
        ] {
            assert_eq!(head.get(field), get.get(field));
        }
        assert!(!head.contains_key("content-digest"));
        assert!(!head.contains_key("content-md5"));
    }
    // The source would return a sparse 304. The tag of the gzip representation is weakly
    // equivalent to the source's. The coding stays open: with no encoder free, the client
    // got the identity bytes.
    let (status, headers, body) = request(
        &h,
        "GET",
        &[
            ("accept-encoding", "gzip, identity;q=0"),
            ("if-none-match", SOURCE_TAG),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    assert_eq!(headers["etag"], format!("W/{SOURCE_TAG}"));
    for field in ["content-encoding", "content-length"] {
        assert!(!headers.contains_key(field), "{field}");
    }
}

const DATE: &str = "Wed, 21 Oct 2015 07:28:00 GMT";

#[tokio::test]
async fn tag_precedence_and_wildcard_apply_to_existing_representations_only() {
    let h = module(|req| {
        let mut reply = source(req);
        if req.header("if-modified-since").is_some() {
            reply.status = 304;
            reply.body.clear();
        }
        reply
    })
    .await;
    for method in ["GET", "HEAD"] {
        for (tag, date, expected) in [
            (r#""old""#, DATE, StatusCode::OK),
            (
                SOURCE_TAG,
                "Wed, 21 Oct 2015 07:27:59 GMT",
                StatusCode::NOT_MODIFIED,
            ),
        ] {
            let (status, headers, bytes) = request(
                &h,
                method,
                &[
                    ("accept-encoding", "gzip"),
                    ("if-none-match", tag),
                    ("if-modified-since", date),
                ],
            )
            .await;
            assert_eq!(status, expected);
            let coding = headers.get("content-encoding");
            assert_eq!(coding.is_some(), status == StatusCode::OK);
            assert_eq!(headers["etag"], format!("W/{SOURCE_TAG}"));
            if method == "GET" && status == StatusCode::OK {
                assert_eq!(decode(&bytes), LARGE);
            } else {
                assert!(bytes.is_empty());
            }
        }
    }
    let (status, _, _) = request(
        &h,
        "GET",
        &[("if-none-match", r#""old""#), ("if-none-match", SOURCE_TAG)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    for expected in [200, 404] {
        let h = module(move |_| Reply::bytes(expected, "text/plain", SMALL)).await;
        let (status, headers, body) = request(&h, "GET", &[("if-none-match", "*")]).await;
        assert_eq!(status.as_u16(), if expected == 200 { 304 } else { 404 });
        assert_eq!(body.is_empty(), expected == 200);
        assert!(!headers.contains_key("etag"));
    }
}

#[tokio::test]
async fn date_revalidation_preserves_vary_star_and_omits_unproven_metadata() {
    for complete in [true, false] {
        let h = module(move |req| {
            assert_eq!(req.header("if-modified-since"), Some(DATE));
            let mut reply = source(req);
            reply.status = 304;
            reply.body.clear();
            reply
                .headers
                .retain(|(k, _)| k != "vary" && (complete || k != "content-type"));
            reply.headers.push(("vary".into(), "*".into()));
            reply
        })
        .await;
        let (status, headers, body) = request(
            &h,
            "GET",
            &[("if-modified-since", DATE), ("accept-encoding", "gzip")],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert!(body.is_empty());
        assert_eq!(vary(&headers), ["*"]);
        assert_eq!(headers["etag"], format!("W/{SOURCE_TAG}"));
        assert!(!headers.contains_key("content-length"));
        assert!(!headers.contains_key("content-encoding"));
    }
}

#[tokio::test]
async fn strong_preconditions_are_checked_against_the_original_representation() {
    let h = module(|req| {
        if req.header("if-match") == Some(SOURCE_TAG) {
            source(req)
        } else {
            Reply::bytes(412, "text/plain", b"precondition failed")
        }
    })
    .await;
    let (ok, headers, body) = request(
        &h,
        "GET",
        &[("if-match", SOURCE_TAG), ("accept-encoding", "gzip")],
    )
    .await;
    assert_eq!(ok, StatusCode::OK);
    assert_eq!(headers["etag"], SOURCE_TAG);
    assert!(!headers.contains_key("content-encoding"));
    assert_eq!(body, LARGE);
    let (unavailable, _, body) = request(
        &h,
        "GET",
        &[
            ("if-match", SOURCE_TAG),
            ("accept-encoding", "gzip, identity;q=0"),
        ],
    )
    .await;
    assert_eq!(unavailable, StatusCode::NOT_ACCEPTABLE);
    assert!(body.is_empty());
    let weak = format!("W/{SOURCE_TAG}");
    let (failed, _, _) = request(
        &h,
        "GET",
        &[("if-match", &weak), ("accept-encoding", "gzip")],
    )
    .await;
    assert_eq!(failed, StatusCode::PRECONDITION_FAILED);
}

#[tokio::test]
async fn unknown_length_conditionals_select_the_same_tag_as_the_full_get() {
    for bytes in [SMALL, LARGE] {
        let h = module(move |req| {
            let mut reply = source(req);
            reply.body = bytes.to_vec();
            reply.headers.retain(|(key, _)| key != "content-length");
            reply
        })
        .await;
        let (_, full, body) = request(&h, "GET", &[("accept-encoding", "gzip")]).await;
        assert_eq!(
            if full.contains_key("content-encoding") {
                decode(&body)
            } else {
                body
            },
            bytes
        );
        let (status, cached, body) = request(
            &h,
            "GET",
            &[("accept-encoding", "gzip"), ("if-none-match", SOURCE_TAG)],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert!(!cached.contains_key("content-encoding"));
        assert_eq!(cached["etag"], full["etag"]);
        assert!(!cached.contains_key("content-length"));
        assert!(body.is_empty());
    }
}

/// The module acknowledges the first request byte in a short text response, then
/// waits for the second byte. Seeing the acknowledgment must never require EOF.
#[tokio::test]
async fn early_response_starts_in_an_acceptable_coding_before_upload_finishes() {
    use axum::{response::IntoResponse, routing::any, Router};
    use bytes::Bytes;
    use futures_util::{stream, StreamExt};
    use std::{convert::Infallible, io::Write, time::Duration};
    use tokio::{net::UnixListener, sync::mpsc, time::timeout};

    let harness = Harness::start(HarnessConfig::default()).await;
    let socket = harness.dir.path().join("duplex.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    harness
        .gateway
        .swap_module(ModuleEndpoint::new("host", 1, socket.to_string_lossy()));
    let app = Router::new().fallback(any(|body: Body| async move {
        let mut upload = body.into_data_stream();
        assert_eq!(upload.next().await.unwrap().unwrap(), "a");
        let first = stream::once(async { Ok::<_, Infallible>(Bytes::from_static(b"ready")) });
        let last = stream::once(async move {
            assert_eq!(upload.next().await.unwrap().unwrap(), "b");
            Ok(Bytes::from_static(b"done"))
        });
        (
            [("content-type", "text/plain")],
            Body::from_stream(first.chain(last)),
        )
            .into_response()
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for (offer, gzip) in [("gzip", false), ("gzip, identity;q=0", true)] {
        let (sender, mut rx) = mpsc::channel(1);
        let stream = stream::poll_fn(move |cx| rx.poll_recv(cx));
        sender
            .try_send(Ok::<_, Infallible>(Bytes::from_static(b"a")))
            .unwrap();
        let req = Request::builder()
            .uri(PATH)
            .header("content-length", 2)
            .header("accept-encoding", offer)
            .body(Body::from_stream(stream))
            .unwrap();
        let mut reply = timeout(Duration::from_secs(3), harness.send(req))
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(reply.headers().get("content-encoding").is_some(), gzip);
        assert_eq!(vary(reply.headers()), ["accept-encoding"]);
        let first = timeout(Duration::from_secs(3), reply.body_mut().frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap();
        if gzip {
            let mut decoder = flate2::write::GzDecoder::new(Vec::new());
            decoder.write_all(&first).unwrap();
            decoder.flush().unwrap();
            assert_eq!(decoder.get_ref(), b"ready");
        } else {
            assert_eq!(first, "ready");
        }
        sender.send(Ok(Bytes::from_static(b"b"))).await.unwrap();
        drop(sender);
        let tail = timeout(Duration::from_secs(3), reply.into_body().collect())
            .await
            .unwrap()
            .unwrap()
            .to_bytes();
        let body = [first, tail].concat();
        assert_eq!(if gzip { decode(&body) } else { body }, b"readydone");
    }
    server.abort();
}

#[tokio::test]
async fn wildcard_if_match_checks_existence_and_allows_the_selected_coding() {
    for exists in [true, false] {
        let h = module(move |req| {
            assert_eq!(req.header("if-match"), Some("*"));
            if exists {
                source(req)
            } else {
                Reply::status(412, "no current representation")
            }
        })
        .await;
        for method in ["GET", "HEAD"] {
            let (status, headers, body) = request(
                &h,
                method,
                &[("if-match", "*"), ("accept-encoding", "gzip, identity;q=0")],
            )
            .await;
            assert_eq!(status.as_u16(), if exists { 200 } else { 412 });
            assert_eq!(headers["content-encoding"], "gzip");
            if method == "HEAD" {
                assert!(body.is_empty());
            } else if exists {
                assert_eq!(decode(&body), LARGE);
            }
        }
    }
}

#[tokio::test]
async fn date_validation_requiring_an_encoding_uses_one_origin_selection() {
    for (content_type, modified, queried, expected) in [
        ("image/jpeg", Some(DATE), DATE, 406),
        (
            "text/plain",
            Some(DATE),
            "Wed, 21 Oct 2015 07:27:59 GMT",
            200,
        ),
        ("text/plain", None, DATE, 200),
        ("text/plain", Some(DATE), "unknown", 200),
        ("text/plain", Some("unknown"), DATE, 200),
        ("text/plain", Some(DATE), DATE, 304),
        (
            "text/plain",
            Some(DATE),
            "Wed, 21 Oct 2015 07:28:01 GMT",
            304,
        ),
        (
            "text/plain",
            Some(DATE),
            "Wednesday, 21-Oct-15 07:28:00 GMT",
            304,
        ),
        ("text/plain", Some(DATE), "Wed Oct 21 07:28:00 2015", 304),
    ] {
        let h = module(move |req| {
            let mut reply = Reply::bytes(200, content_type, LARGE);
            reply.headers.push(("vary".into(), "Origin".into()));
            reply.headers.push(("etag".into(), SOURCE_TAG.into()));
            if let Some(date) = modified {
                reply.headers.push(("last-modified".into(), date.into()));
            }
            if req.header("if-modified-since") == modified && modified.is_some() {
                reply.status = 304;
                reply.body.clear();
                reply.headers.retain(|(k, _)| k == "last-modified");
            }
            if req.method == "HEAD" {
                reply.body.clear();
            }
            reply
        })
        .await;
        for method in ["GET", "HEAD"] {
            let (status, headers, body) = request(
                &h,
                method,
                &[
                    ("accept-encoding", "gzip, identity;q=0"),
                    ("if-modified-since", queried),
                ],
            )
            .await;
            assert_eq!(
                status.as_u16(),
                expected,
                "{method}: modified={modified:?} queried={queried}"
            );
            assert_eq!(vary(&headers), ["origin", "accept-encoding"]);
            if expected == 406 {
                assert!(!headers.contains_key("etag"));
                assert!(!headers.contains_key("content-encoding"));
            } else {
                assert_eq!(headers["content-encoding"], "gzip");
                assert_eq!(headers["etag"], format!("W/{SOURCE_TAG}"));
            }
            if expected == 304 {
                assert_eq!(headers["last-modified"], DATE);
                assert!(!headers.contains_key("content-length"));
            }
            if method == "GET" && expected == 200 {
                assert_eq!(decode(&body), LARGE);
            } else {
                assert!(body.is_empty());
            }
        }
    }
}

#[tokio::test]
async fn head_omits_the_tag_only_when_the_coding_depends_on_reading_the_body() {
    let h = module(|req| {
        let mut reply = Reply::bytes(200, "text/plain", SMALL);
        reply.headers.retain(|(key, _)| key != "content-length");
        reply.headers.push(("etag".into(), SOURCE_TAG.into()));
        if req.method == "HEAD" {
            reply.body.clear();
        }
        reply
    })
    .await;
    let (_, full, bytes) = request(&h, "GET", &[("accept-encoding", "gzip")]).await;
    assert_eq!(bytes, SMALL);
    assert_eq!(full["etag"], SOURCE_TAG);
    for (offer, tag) in [
        ("gzip", None),
        ("identity", Some(SOURCE_TAG)),
        ("gzip, identity;q=0", Some(r#"W/"source,1""#)),
    ] {
        let (status, head, body) = request(&h, "HEAD", &[("accept-encoding", offer)]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.is_empty());
        assert_eq!(
            head.get("etag").map(|v| v.to_str().unwrap()),
            tag,
            "{offer}"
        );
    }
}
