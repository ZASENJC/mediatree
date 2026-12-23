//! One encoder and more responses than that: nobody waits and nobody gets an error.

use super::{
    next_data, on_gateway, source, stream, test_gateway, timeout, Arc, Body, BodyExt, Bytes,
    Gateway, GzDecoder, GzipSlots, Infallible, Request, Response, ServiceExt, StatusCode, Write,
    WAIT,
};

const TAG: &str = "\"v1\"";

fn one_encoder() -> Gateway {
    let mut gateway = test_gateway();
    gateway.gzip_slots = GzipSlots::new(1);
    gateway
}

/// 200 KB in which every position matters.
fn text() -> Bytes {
    let lines: String = (0..20_000).map(|line| format!("{line:09}\n")).collect();
    lines.into()
}

/// Twelve answers were asked for before the first body is read. One of them has the encoder.
async fn assert_complete(gateway: &Gateway, path: &str, answers: Vec<Response>, length: bool) {
    assert_eq!(answers.len(), 12);
    let (text, mut encoded) = (text(), 0);
    for answer in answers {
        assert_eq!(answer.status(), StatusCode::OK);
        let headers = answer.headers().clone();
        assert_eq!(headers["vary"], "accept-encoding");
        let body = answer.into_body().collect();
        let body = timeout(WAIT, body).await.unwrap().unwrap().to_bytes();
        let tag = headers.get("etag").map(|tag| tag.to_str().unwrap());
        if headers.contains_key("content-encoding") {
            encoded += 1;
            assert!(!headers.contains_key("content-length"));
            assert!(tag.is_none_or(|tag| tag.starts_with("W/")));
            let mut decoder = GzDecoder::new(Vec::new());
            decoder.write_all(&body).unwrap();
            assert!(decoder.finish().unwrap() == text);
        } else {
            let declared = headers.get("content-length");
            let declared = declared.map(|value| value.to_str().unwrap().to_owned());
            assert_eq!(declared, length.then(|| text.len().to_string()));
            assert!(tag.is_none_or(|tag| tag.starts_with('"')));
            assert!(body == text, "{} bytes", body.len());
        }
    }
    assert_eq!(encoded, 1);
    let pool = gateway.gzip_slots.for_path(path);
    timeout(WAIT, pool.returned()).await.unwrap();
}

#[tokio::test]
async fn twelve_copies_of_a_static_file_are_complete() {
    let dist = std::env::temp_dir().join(format!("gateway-busy-{}", crate::headers::ulid()));
    std::fs::create_dir_all(dist.join("assets")).unwrap();
    std::fs::write(dist.join("assets/index.js"), text()).unwrap();
    let mut gateway = one_encoder();
    gateway.files = crate::static_files::StaticFiles::from_dist(&dist);
    let gateway = Arc::new(gateway);
    let router = crate::build_router(Arc::clone(&gateway));
    let get = || {
        let request = Request::builder().uri("/assets/index.js");
        let request = request.header("accept-encoding", "gzip, br");
        router.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    let answers = futures_util::future::try_join_all((0..12).map(|_| get())).await;
    std::fs::remove_dir_all(dist).unwrap();
    assert_complete(&gateway, "/assets/index.js", answers.unwrap(), true).await;
}

#[tokio::test]
async fn a_file_with_a_compressed_copy_needs_no_encoder() {
    let dist = std::env::temp_dir().join(format!("gateway-copy-{}", crate::headers::ulid()));
    let copy = b"\x1f\x8bprepared by the bundle";
    std::fs::create_dir_all(dist.join("assets")).unwrap();
    std::fs::write(dist.join("assets/index.js"), text()).unwrap();
    std::fs::write(dist.join("assets/index.js.gz"), copy).unwrap();
    std::fs::write(dist.join("assets/plain.js"), text()).unwrap();
    let mut gateway = one_encoder();
    gateway.files = crate::static_files::StaticFiles::from_dist(&dist);
    let gateway = Arc::new(gateway);
    let pool = gateway.gzip_slots.for_path("/assets/index.js");
    let router = crate::build_router(Arc::clone(&gateway));
    let ask = |method, path, headers: &[(&str, &str)]| {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        router.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    let gzip = ("accept-encoding", "gzip, br");
    let whole = text();

    for (method, body) in [("GET", copy.as_slice()), ("HEAD", &[])] {
        let answer = ask(method, "/assets/index.js", &[gzip]).await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let headers = answer.headers();
        assert_eq!(headers["content-encoding"], "gzip");
        assert_eq!(headers["content-length"], copy.len().to_string());
        assert_eq!(headers["content-type"], "text/javascript; charset=utf-8");
        assert_eq!(headers["vary"], "accept-encoding");
        assert!(!headers.contains_key("etag"));
        assert_eq!(pool.available_permits(), 1);
        let sent = answer.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(sent, body, "{method}");
    }

    for headers in [
        &[][..],
        &[("accept-encoding", "gzip;q=0")],
        &[gzip, ("range", "bytes=0-9")],
    ] {
        let answer = ask("GET", "/assets/index.js", headers).await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        assert!(!answer.headers().contains_key("content-encoding"));
        assert_eq!(answer.headers()["content-length"], whole.len().to_string());
        assert_eq!(answer.headers()["vary"], "accept-encoding");
        let sent = answer.into_body().collect().await.unwrap().to_bytes();
        assert!(sent == whole, "{headers:?}");
    }

    for headers in [&[][..], &[gzip]] {
        let answer = ask("GET", "/assets/index.js.gz", headers).await.unwrap();
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
    }

    // Without a copy the gateway compresses, as before.
    let answer = ask("GET", "/assets/plain.js", &[gzip]).await.unwrap();
    std::fs::remove_dir_all(dist).unwrap();
    assert_eq!(answer.headers()["content-encoding"], "gzip");
    assert_eq!(pool.available_permits(), 0);
}

#[tokio::test]
async fn twelve_api_answers_are_complete() {
    let gateway = Arc::new(one_encoder());
    let length = text().len().to_string();
    let headers = [("content-length", length.as_str()), ("etag", TAG)];
    let get = || {
        let state = Arc::clone(&gateway);
        let body = Body::from(text());
        on_gateway(
            state,
            "GET",
            "/api/movies",
            StatusCode::OK,
            &[],
            &headers,
            body,
        )
    };
    let answers = futures_util::future::join_all((0..12).map(|_| get())).await;
    assert_complete(&gateway, "/api/movies", answers, true).await;
}

#[tokio::test]
async fn twelve_answers_of_unknown_length_are_complete() {
    let gateway = Arc::new(one_encoder());
    let get = || {
        let state = Arc::clone(&gateway);
        // The 256 bytes that decide about gzip end inside the third frame.
        let (mut rest, mut frames) = (text(), Vec::new());
        for size in [1, 200, 100_000] {
            frames.push(Ok::<_, Infallible>(rest.split_to(size)));
        }
        frames.push(Ok(rest));
        let body = Body::from_stream(stream::iter(frames));
        on_gateway(state, "GET", "/api/movies", StatusCode::OK, &[], &[], body)
    };
    let answers = futures_util::future::join_all((0..12).map(|_| get())).await;
    assert_complete(&gateway, "/api/movies", answers, false).await;
}

#[tokio::test]
async fn an_interrupted_answer_gives_its_encoder_back() {
    let gateway = Arc::new(one_encoder());
    let pool = gateway.gzip_slots.for_path("/api/movies");
    let get = |body| {
        let state = Arc::clone(&gateway);
        on_gateway(state, "GET", "/api/movies", StatusCode::OK, &[], &[], body)
    };
    let (sender, body) = source();
    sender.try_send(Ok(text())).unwrap();
    let mut answer = get(body).await;
    assert_eq!(answer.headers()["content-encoding"], "gzip");
    next_data(answer.body_mut()).await;
    assert_eq!(pool.available_permits(), 0);
    drop(answer);
    assert!(sender.is_closed());
    timeout(WAIT, pool.returned()).await.unwrap();

    // An uncompressed one never had any, and lets go of its source as well.
    let _busy = pool.try_acquire().unwrap();
    let (sender, body) = source();
    sender.try_send(Ok(text())).unwrap();
    let mut answer = get(body).await;
    assert!(!answer.headers().contains_key("content-encoding"));
    next_data(answer.body_mut()).await;
    drop(answer);
    assert!(sender.is_closed());
}

/// A browser may have kept either coding. Both tags are confirmed, and the answer does not
/// say which bytes it is about.
#[tokio::test]
async fn revalidation_does_not_depend_on_a_free_encoder() {
    let gateway = Arc::new(one_encoder());
    let pool = gateway.gzip_slots.for_path("/api/movies");
    for busy in [true, false] {
        let _busy = busy.then(|| pool.try_acquire().unwrap());
        for known in [TAG, "W/\"v1\""] {
            let answer = on_gateway(
                Arc::clone(&gateway),
                "GET",
                "/api/movies",
                StatusCode::OK,
                &[("if-none-match", known)],
                &[("content-length", "200000"), ("etag", TAG)],
                Body::from(text()),
            )
            .await;
            assert_eq!(answer.status(), StatusCode::NOT_MODIFIED);
            assert_eq!(answer.headers()["etag"], "W/\"v1\"");
            assert_eq!(answer.headers()["vary"], "accept-encoding");
            for field in ["content-encoding", "content-length"] {
                assert!(!answer.headers().contains_key(field), "{field}");
            }
        }
    }
}
