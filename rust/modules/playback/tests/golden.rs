//! 对照金标与语料；同一批请求也经过真实的 ffmpeg。

#[path = "../../media-probe/tests/support/mod.rs"]
mod support;

use std::fs;

use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, Request};
use axum::routing::get;
use axum::Router;
use playback::Playback;
use sdk::testkit::{Reply, TestApp, TestWorld};
use serde_json::{json, Value};
use support::{
    assert_contract, assert_row, corpus, golden, linked_worlds, matrix, sha256, workspace, world,
};

const MODULE: &str = "playback";

async fn mount(world: &TestWorld) -> TestApp<Playback> {
    world
        .mount(|platform| Playback::new(platform).unwrap())
        .await
}

/// 与 media-probe、subtitles 的内部接口形状相同。
fn provide_dependencies(world: &TestWorld) {
    let duration = |Path(id): Path<u32>| async move {
        let duration = if id == 5 { 2.005 } else { 2.023 };
        sdk::web::json(&json!({ "duration": duration, "streams": [] }))
    };
    let subtitles = |Path(id): Path<u32>| async move {
        let name = match id {
            5 => "葬送的芙莉莲 S01E01.chs.srt",
            _ => "沙丘 Dune (2021) - 2160p.chi.ass",
        };
        sdk::web::json(&json!([{ "index": 1000, "name": name }]))
    };
    world.host().provide(
        "media.probe@1",
        Router::new().route("/internal/media-probe/movies/{id}", get(duration)),
    );
    world.host().provide(
        "subtitles.external@1",
        Router::new().route("/internal/subtitles/movies/{id}/external", get(subtitles)),
    );
}

async fn fetch(app: &TestApp<Playback>, uri: &str, headers: &[(&str, &str)]) -> Reply {
    let mut request = Request::get(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    app.send(request.body(Body::empty()).unwrap()).await
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|value| value.to_str().unwrap())
}

#[tokio::test]
async fn replays_the_http_corpus() {
    let world = world(MODULE).await;
    provide_dependencies(&world);
    let app = mount(&world).await;
    let mut different = Vec::new();
    for case in corpus("playback") {
        let reply = app.send(case.request()).await;
        if case.differs() {
            let range = header(&reply.headers, "content-range").map(str::to_owned);
            different.push((case.id().to_owned(), reply.status.as_u16(), range.unwrap()));
        } else {
            case.assert_matches(&reply);
        }
    }
    let row =
        |id: &str, status, range: &str| (format!("playback.stream.{id}"), status, range.to_owned());
    assert_eq!(
        different,
        [
            row("range-out-of-bounds", 416, "bytes */16124"),
            row("range-suffix", 206, "bytes 16120-16123/16124"),
            row("range-inverted", 416, "bytes */16124"),
        ]
    );
}

#[test]
fn the_manifest_matches_the_route_contract() {
    assert_contract(include_str!("../module.json"));
}

#[tokio::test]
async fn replays_the_route_matrix() {
    let world = world(MODULE).await;
    provide_dependencies(&world);
    let app = mount(&world).await;
    for row in matrix("playback") {
        assert_row(&row, &app.get(row["request"].as_str().unwrap()).await);
    }
}

/// Python 出错或不合规范的写法，按 DIFF-001 应得的状态与范围。
fn corrected(range: &str) -> Option<(u16, &'static str)> {
    let fixed = match range {
        "bytes=-500" => (206, "bytes 14611-15110/15111"),
        "bytes=-1000" => (206, "bytes 14111-15110/15111"),
        "bytes=-1" => (206, "bytes 15110-15110/15111"),
        "bytes=-15111" | "bytes=-15112" | "bytes=0-999999999" | "bytes=0-15111"
        | "bytes=0-99999" => (206, "bytes 0-15110/15111"),
        "bytes=100-999999" => (206, "bytes 100-15110/15111"),
        "BYTES=0-99" => (206, "bytes 0-99/15111"),
        "bytes=-0" | "bytes=200-100" | "bytes=999999999-" | "bytes=15111-" | "bytes=15211-" => {
            (416, "bytes */15111")
        }
        "bytes=0-1,5-6" | "bytes=" | "bytes=-" | "bytes=abc" | "bytes=0-abc" | "items=0-5"
        | "bytes =0-99" | "bytes=0x10-0x20" | "bytes= 0-99" | "bytes=0 - 99" | "bytes=+5-10"
        | "bytes=5-5-5" | "bytes=0-0-0" => (200, ""),
        _ => return None,
    };
    Some(fixed)
}

#[tokio::test]
async fn the_range_matrix_matches_python_or_diff_001() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let golden = golden("range_matrix.json");
    let disk = fs::read(workspace().join(golden["referenced_path"].as_str().unwrap())).unwrap();
    let uri = format!("/api/stream/{}", golden["movie_id"]);
    for row in golden["rows"].as_array().unwrap() {
        let range = row["range_header"].as_str();
        let headers: Vec<_> = range.iter().map(|range| ("range", *range)).collect();
        let reply = fetch(&app, &uri, &headers).await;
        let python = &row["python"];
        let Some((status, content_range)) = range.and_then(corrected) else {
            assert_eq!(reply.status.as_u16(), python["status"], "{range:?}");
            assert_eq!(sha256(&reply.body), python["delivered_sha256"], "{range:?}");
            for (name, value) in python["headers"].as_object().unwrap() {
                assert_eq!(
                    header(&reply.headers, name),
                    value.as_str(),
                    "{range:?} {name}"
                );
            }
            continue;
        };
        assert_eq!(reply.status.as_u16(), status, "{range:?}");
        let sent = header(&reply.headers, "content-range").unwrap_or_default();
        assert_eq!(sent, content_range, "{range:?}");
        let expected = match status {
            200 => &disk[..],
            206 => {
                let bounds = content_range["bytes ".len()..].split('/').next().unwrap();
                let (start, end) = bounds.split_once('-').unwrap();
                &disk[start.parse().unwrap()..=end.parse().unwrap()]
            }
            _ => &[],
        };
        assert!(reply.body == expected, "{range:?}");
        let length = expected.len().to_string();
        assert_eq!(
            header(&reply.headers, "content-length"),
            Some(&*length),
            "{range:?}"
        );
    }
}

#[tokio::test]
async fn transcoding_matches_the_golden_headers_and_produces_mp4() {
    let world = world(MODULE).await;
    provide_dependencies(&world);
    let app = mount(&world).await;
    let golden = golden("transcode.json");
    for row in golden["rows"].as_array().unwrap() {
        let query = row["query"].as_str().unwrap();
        let uri = format!("/api/stream/{}?{query}", golden["movie_id"]);
        let reply = fetch(&app, &uri, &[("range", "bytes=0-9")]).await;
        assert_eq!(reply.status.as_u16(), row["status"], "{query}");
        for (name, value) in row["headers"].as_object().unwrap() {
            assert_eq!(
                header(&reply.headers, name),
                value.as_str(),
                "{query} {name}"
            );
        }
        assert_eq!(header(&reply.headers, "content-length"), None);
        assert_eq!(&reply.body[4..8], b"ftyp", "{query}");
    }
    assert_eq!(app.module().active_transcodes(), 0);
}

#[tokio::test]
async fn without_its_dependencies_playback_still_works() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let transcoded = app.get("/api/stream/20?transcode=audio").await;
    assert_eq!(transcoded.status, 200);
    assert_eq!(header(&transcoded.headers, "x-content-duration"), None);
    assert_eq!(&transcoded.body[4..8], b"ftyp");
    let headers = [("x-forwarded-host", "tree.lan"), ("x-forwarded-port", "80")];
    let playlist = fetch(&app, "/api/external-play/20.m3u?token=a%3Ab", &headers).await;
    assert_eq!(
        playlist.text(),
        "#EXTM3U\n#EXTINF:-1,The Matrix 1999\nhttp://tree.lan/api/stream/20?token=a%3Ab\n"
    );
    assert_eq!(app.get("/api/external-play/20").await.status, 404);
}

// DIFF-104：单段范围与 Python 一致（取自 Starlette 1.11.2 的 FileResponse），
// 多段与格式错误得到完整内容，而不是 multipart 或 400。
#[tokio::test]
async fn media_files_follow_the_same_range_rules_as_streams() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let uri = "/api/media/media/JAV/SNIS-001/poster.jpg";
    let whole = app.get(uri).await;
    assert_eq!(whole.body.len(), 241);
    for (range, first, last) in [
        ("bytes=0-0", 0, 0),
        ("bytes=10-19", 10, 19),
        ("bytes=10-", 10, 240),
        ("bytes=240-", 240, 240),
        ("bytes=-1", 240, 240),
        ("bytes=-10", 231, 240),
        ("bytes=-999", 0, 240),
        ("bytes=0-240", 0, 240),
        ("bytes=0-9999", 0, 240),
        ("BYTES=0-9", 0, 9),
    ] {
        let part = fetch(&app, uri, &[("range", range)]).await;
        assert_eq!(part.status, 206, "{range}");
        assert_eq!(part.body, whole.body[first..=last], "{range}");
        let content_range = format!("bytes {first}-{last}/241");
        let length = (last - first + 1).to_string();
        for (name, value) in [
            ("content-range", &*content_range),
            ("content-length", &length),
            ("content-type", "image/jpeg"),
        ] {
            assert_eq!(header(&part.headers, name), Some(value), "{range}");
        }
    }
    for range in ["bytes=241-", "bytes=241-300", "bytes=-0", "bytes=20-10"] {
        let outside = fetch(&app, uri, &[("range", range)]).await;
        let size = header(&outside.headers, "content-range");
        assert_eq!((outside.status.as_u16(), size), (416, Some("bytes */241")));
        assert!(outside.body.is_empty(), "{range}");
    }
    for range in [
        "bytes=0-1,5-6",
        "bytes=0-1,999-",
        "bytes=",
        "bytes=-",
        "bytes=abc",
        "bytes=0-abc",
        "bytes=5-5-5",
        "items=0-5",
        "bytes",
        "",
    ] {
        let reply = fetch(&app, uri, &[("range", range)]).await;
        assert_eq!(reply.status, 200, "{range:?}");
        assert_eq!(reply.body, whole.body, "{range:?}");
        assert_eq!(header(&reply.headers, "content-range"), None, "{range:?}");
    }
}

#[tokio::test]
async fn media_files_support_ranges_and_validators() {
    let world = world(MODULE).await;
    let app = mount(&world).await;
    let uri = "/api/media/media/JAV/SNIS-001/poster.jpg";
    let whole = app.get(uri).await;
    let etag = header(&whole.headers, "etag").unwrap();
    let modified = header(&whole.headers, "last-modified").unwrap();
    for validator in [etag, modified] {
        let part = fetch(
            &app,
            uri,
            &[("range", "bytes=10-19"), ("if-range", validator)],
        )
        .await;
        assert_eq!(part.status, 206);
        assert_eq!(part.body, whole.body[10..20]);
        assert_eq!(
            header(&part.headers, "content-range"),
            Some("bytes 10-19/241")
        );
    }
    let changed = fetch(
        &app,
        uri,
        &[("range", "bytes=10-19"), ("if-range", "\"old\"")],
    )
    .await;
    assert_eq!((changed.status.as_u16(), changed.body.len()), (200, 241));

    std::os::unix::fs::symlink("/etc/passwd", workspace().join("fixtures/media/passwd")).unwrap();
    for path in [
        "media/passwd",
        "media/JAV",
        "..%2f..%2fetc%2fpasswd",
        "media/%FF.jpg",
        "%2fetc%2fpasswd",
    ] {
        let reply = app.get(&format!("/api/media/{path}")).await;
        assert_eq!(reply.status, 404, "{path}");
        assert_eq!(reply.json(), json!({ "detail": "Not Found" }) as Value);
    }
}

// DIFF-112
#[tokio::test]
async fn disabled_libraries_and_linked_folders_still_play() {
    let video = fs::read(workspace().join("fixtures/media/JAV/ABP123/ABP123.mp4")).unwrap();
    for world in linked_worlds(MODULE).await {
        provide_dependencies(&world);
        let app = mount(&world).await;
        let whole = app.get("/api/stream/17").await;
        assert_eq!(whole.status, 200);
        assert_eq!(whole.body, video);
        let transcoded = app.get("/api/stream/17?transcode=full").await;
        assert_eq!(transcoded.status, 200);
        assert_eq!(transcoded.body.get(4..8), Some(&b"ftyp"[..]));
    }
}
