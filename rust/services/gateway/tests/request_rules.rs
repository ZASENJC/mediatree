//! Answers a client can tell apart: methods, trailing slashes, bodies, headers.
mod support;

use axum::body::Body;
use axum::http::StatusCode;
use futures_util::{StreamExt, TryStreamExt};
use serde_json::{json, Value};
use support::{basic_header, Harness, HarnessConfig, Reply};

fn admin() -> String {
    basic_header("b8admin", "B8MatrixPass1")
}

/// Measured on Python 1.1.02 with a signed-in client, except for the redirect target:
/// DIFF-098 keeps the `Host` header, which anyone can forge, out of it.
#[tokio::test]
async fn wrong_methods_and_trailing_slashes_are_not_unknown_routes() {
    let harness = Harness::start(HarnessConfig::configured()).await;
    let admin = admin();
    for (method, path, status, header) in [
        ("DELETE", "/api/folders", 405, Some(("allow", "GET"))),
        ("PATCH", "/api/movies/5", 405, Some(("allow", "PUT"))),
        ("GET", "/api/auth/login", 405, Some(("allow", "POST"))),
        (
            "GET",
            "/api/folders/?sort=a%2Fb",
            307,
            Some(("location", "/api/folders?sort=a%2Fb")),
        ),
        (
            "DELETE",
            "/api/folders/",
            307,
            Some(("location", "/api/folders")),
        ),
        ("POST", "/api/subtitle-fonts/", 405, Some(("allow", "GET"))),
        ("DELETE", "/api/media/", 405, Some(("allow", "GET"))),
        ("GET", "/api/media/", 404, None),
        ("GET", "/api/nope", 404, None),
        ("GET", "/api/stream/", 404, None),
    ] {
        let signed_in = [("authorization", admin.as_str()), ("host", "evil.example")];
        let (actual, headers, _) = harness.request(method, path, &signed_in, None).await;
        assert_eq!(actual, status, "{method} {path}");
        if let Some((name, value)) = header {
            assert_eq!(headers.get(name).map(String::as_str), Some(value));
        }
        // A stranger cannot tell any of them apart.
        let (actual, _, _) = harness.request(method, path, &[], None).await;
        let public = path == "/api/auth/login" && method == "GET";
        let expected = if public { 405 } else { 401 };
        assert_eq!(actual, expected, "{method} {path} without a session");
    }
}

/// DIFF-054
#[tokio::test]
async fn a_font_without_a_name_does_not_exist() {
    let harness = Harness::start(HarnessConfig::configured()).await;
    let admin = admin();
    let signed_in = [("authorization", admin.as_str())];
    for (method, stranger) in [("GET", 404), ("HEAD", 404), ("DELETE", 401)] {
        for path in ["/api/subtitle-fonts/", "/api/subtitle-fonts//"] {
            let (status, headers, _) = harness.request(method, path, &signed_in, None).await;
            assert_eq!(status, 404, "{method} {path}");
            assert!(!headers.contains_key("location"));
            let (status, _, _) = harness.request(method, path, &[], None).await;
            assert_eq!(status, stranger, "{method} {path} without a session");
        }
    }
}

/// DIFF-097
#[tokio::test]
async fn head_answers_like_get_without_the_body() {
    let config = HarnessConfig::configured()
        .with_index("<html></html>")
        .with_module("catalog", Reply::json(r#"{"movies":[]}"#))
        .with_module("playback", Reply::bytes(200, "video/mp4", b"film"));
    let harness = Harness::start(config).await;
    let admin = admin();
    let signed_in = [("authorization", admin.as_str())];
    for path in ["/api/folders", "/api/stream/5", "/api/auth/status"] {
        let get = harness.request("GET", path, &signed_in, None).await;
        let head = harness.request("HEAD", path, &signed_in, None).await;
        assert_eq!(get.0, StatusCode::OK, "{path}");
        assert_eq!((head.0, &head.1), (get.0, &get.1), "{path}");
        assert!(!get.2.is_empty() && head.2.is_empty(), "{path}");
    }
    // The module decides what it can skip, so it has to see the real method.
    assert_eq!(harness.modules["playback"].last().await.method, "HEAD");
    let login = harness.request("HEAD", "/api/auth/login", &[], None).await;
    assert_eq!(login.0, StatusCode::METHOD_NOT_ALLOWED, "only for GET");
}

#[tokio::test]
async fn a_body_that_is_not_an_object_never_reaches_the_credentials() {
    let harness = Harness::start(HarnessConfig::configured()).await;
    let json_type = Some("application/json");
    let object = r#"{"username":"b8admin","password":"B8MatrixPass1"}"#;
    let error = |kind: &str, message: &str, input: Value| json!({ "detail": [{ "type": kind, "loc": ["body"], "msg": message, "input": input }] });
    let dictionary = "Input should be a valid dictionary";
    for (content_type, body, status, expected) in [
        (
            None,
            "",
            422,
            error("missing", "Field required", Value::Null),
        ),
        (
            json_type,
            "null",
            422,
            error("missing", "Field required", Value::Null),
        ),
        (
            json_type,
            "[\"b8admin\"]",
            422,
            error("dict_type", dictionary, json!(["b8admin"])),
        ),
        (
            // A cross-site form cannot send JSON without a preflight.
            Some("text/plain"),
            object,
            422,
            error("dict_type", dictionary, json!(object)),
        ),
        (
            None,
            object,
            422,
            error("dict_type", dictionary, json!(object)),
        ),
        (
            json_type,
            "{\"username\":\"密码\",}",
            422,
            json!({ "detail": [{
                "type": "json_invalid",
                "loc": ["body", 17],
                "msg": "JSON decode error",
                "input": {},
                "ctx": { "error": "Expecting property name enclosed in double quotes" },
            }] }),
        ),
        (
            json_type,
            "{\"username\":null}",
            401,
            json!({ "detail": "Invalid credentials" }),
        ),
    ] {
        let headers: Vec<_> = content_type
            .map(|v| ("content-type", v))
            .into_iter()
            .collect();
        let answer = harness.request("POST", "/api/auth/login", &headers, Some(body));
        let (actual, _, answer) = answer.await;
        assert_eq!(actual, status, "{body}");
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer, expected, "{body}");
    }
    let headers = [("content-type", "application/json; charset=utf-8")];
    let answer = harness.request("POST", "/api/auth/login", &headers, Some(object));
    assert_eq!(answer.await.0, StatusCode::OK);
}

#[tokio::test]
async fn internal_headers_and_credentials_do_not_cross_the_gateway() {
    let mut reply = Reply::json("{}");
    reply
        .headers
        .push(("X-MT-Internal-Token".into(), "echoed".into()));
    reply.headers.push(("x-mt-gen".into(), "1".into()));
    reply.headers.push(("x-other".into(), "kept".into()));
    let harness = Harness::start(HarnessConfig::configured().with_module("playback", reply)).await;
    let headers = [
        ("authorization", &*admin()),
        ("x-mediatree-media-token", "media:1:n:s"),
        ("cookie", "theme=dark"),
    ];
    let (status, answer, _) = harness
        .request("GET", "/api/stream/5", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(answer.keys().all(|name| !name.starts_with("x-mt-")));
    assert_eq!(answer.get("x-other").map(String::as_str), Some("kept"));
    let received = harness.modules["playback"].last().await;
    assert_eq!(received.header("authorization"), None);
    assert_eq!(received.header("x-mediatree-media-token"), None);
    assert_eq!(received.header("cookie"), Some("theme=dark"));
}

/// A module compares `X-MT-Auth` with the level its manifest declares.
#[tokio::test]
async fn a_download_route_opened_with_a_session_is_announced_as_download() {
    let backup = Reply::bytes(200, "application/gzip", b"archive");
    let harness = Harness::start(HarnessConfig::configured().with_module("backup", backup)).await;
    let headers = [("authorization", &*admin())];
    let answer = harness.request("GET", "/api/backup", &headers, None).await;
    assert_eq!(answer.0, StatusCode::OK);
    let received = harness.modules["backup"].last().await;
    assert_eq!(received.header("x-mt-auth"), Some("download"));
}

#[tokio::test]
async fn download_links_are_refused_for_other_routes_and_limited_in_number() {
    let harness = Harness::start(HarnessConfig::configured()).await;
    let headers = [
        ("authorization", &*admin()),
        ("content-type", "application/json"),
    ];
    let issue = |path: &str| {
        let body = json!({ "method": "GET", "path": path }).to_string();
        let (harness, headers) = (&harness, &headers);
        async move {
            let answer = harness.request("POST", "/api/download-token", headers, Some(&body));
            let (status, _, body) = answer.await;
            (status, serde_json::from_slice::<Value>(&body).unwrap())
        }
    };
    for path in ["", "/api/folders", "/api/backups", "/api/backup/schedule"] {
        let (status, body) = issue(path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(body["code"], "not_downloadable");
    }
    let (_, first) = issue("/api/backup?backup_type=core").await;
    let expires = first["expires_at"].as_i64().unwrap() - mt_auth::now_unix();
    assert!((58..=60).contains(&expires), "{expires}");
    for _ in 1..256 {
        assert_eq!(issue("/api/backup").await.0, StatusCode::OK);
    }
    let (status, body) = issue("/api/backup").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "too_many_downloads");
}

/// DIFF-124: the gateway limits the time for its own small bodies. An upload to a module ends with an
/// error once the client has stopped sending.
#[tokio::test]
async fn a_request_body_that_never_ends_is_a_timeout_not_a_broken_module() {
    let config = HarnessConfig::configured().with_module("catalog", Reply::json("{}"));
    let harness = Harness::start(config).await;
    let post = |path: &str| {
        axum::http::Request::post(path)
            .header("authorization", admin())
            .header("content-type", "application/json")
            .header("content-length", "9")
    };
    let first = || futures_util::stream::iter([Ok("{"), Err(std::io::ErrorKind::TimedOut)]);
    let upload = Body::from_stream(first().map_err(std::io::Error::from));
    let upload = harness.send(post("/api/folder/delete").body(upload).unwrap());
    let upload = support::collect(upload.await).await;

    tokio::time::pause();
    let endless = first().take(1).map_err(std::io::Error::from);
    let endless = Body::from_stream(endless.chain(futures_util::stream::pending()));
    let login = harness.send(post("/api/auth/login").body(endless).unwrap());
    let login = support::collect(login.await).await;
    for (status, _, body) in [upload, login] {
        assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
        let body: Value = serde_json::from_slice(&body).unwrap();
        let detail = "没有收到完整的请求内容，请检查网络后重试。";
        assert_eq!(body, json!({ "detail": detail }));
    }
}
