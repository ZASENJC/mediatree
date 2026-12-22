//! 逐条重放录制的 Python 请求。

#[path = "support/mod.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use artwork::{keys, Artwork};
use axum::body::Body;
use axum::http::{header, Request};
use sdk::context::ModulePaths;
use sdk::testkit::{Reply, TestApp, TestWorld};
use serde_json::Value;
use support::Upstream;

const MOVIE: &str = "fixtures/media/Anime/Movie [tmdbid=603]/Movie [tmdbid=603].mkv";
const POSTER: &str = "https://image.tmdb.org/t/p/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg";

#[tokio::test]
async fn every_recorded_request_gets_the_same_answer() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    std::env::set_current_dir(&repo).unwrap();
    let world = TestWorld::new("artwork").await;
    let data = world.dir().join("data");
    let tiny = std::fs::read("fixtures/http-corpus/assets/cover.jpg").unwrap();
    for shelf in ["covers", "stills/continue"] {
        std::fs::create_dir_all(data.join(shelf)).unwrap();
    }
    std::fs::write(data.join("covers/4bcf61ea241051a2.jpg"), &tiny).unwrap();
    let video = Path::new(MOVIE);
    let resolved = video.canonicalize().unwrap();
    let key = keys::continue_snapshot(&resolved, &video.metadata().unwrap());
    let snapshot = data.join(format!("stills/continue/{key}.jpg"));
    std::fs::write(snapshot, &tiny).unwrap();
    let database = data.join("browser.db");
    std::fs::copy("fixtures/db/golden.db", &database).unwrap();
    let world = world.with_paths(ModulePaths {
        data_dir: Some(data),
        db_path: Some(database),
        media_root: Some(PathBuf::from("fixtures")),
        ..ModulePaths::default()
    });
    let upstream = Arc::new(Upstream::default());
    upstream.image(POSTER, tiny.clone());
    let app = world
        .mount(|platform| Artwork::with_transport(platform, upstream).unwrap())
        .await;

    let mut count = 0;
    for case in cases() {
        let (request, expected) = (&case["request"], &case["response"]);
        let label = &case["case_id"];
        // 鉴权由网关负责。
        if expected["status"] == 401 {
            continue;
        }
        let reply = send(&app, request, &tiny).await;
        count += 1;
        // DIFF-049：Python 的 JSON 分支不可达，录到的是 400。
        if request["body"]["json"]["url"] == POSTER && case["route_id"] == "artwork.movie_cover" {
            assert_eq!(reply.status, 200, "{label}");
            continue;
        }
        assert_eq!(
            reply.status,
            expected["status"].as_u64().unwrap() as u16,
            "{label}"
        );
        for (name, value) in expected["headers"].as_object().unwrap() {
            // 重新编码的图片与 ffmpeg 的输出不要求逐字节相同。
            if name == "content-length" && is_volatile(&case) {
                continue;
            }
            let value = value.as_str().unwrap();
            assert_eq!(reply.headers[name.as_str()], value, "{label} {name}");
        }
        if let Some(text) = expected["body"]["text"].as_str() {
            assert_eq!(reply.text(), text, "{label}");
        } else if is_volatile(&case) && request["path"] == "/api/cover/22" {
            assert!(support::size(&reply.body).0 <= 480, "{label}");
        } else {
            assert_eq!(
                reply.body.len() as u64,
                expected["body"]["length"],
                "{label}"
            );
        }
    }
    assert_eq!(count, 27);
}

fn is_volatile(case: &Value) -> bool {
    !case["volatile"].as_array().unwrap().is_empty()
}

fn cases() -> Vec<Value> {
    let mut cases: Vec<Value> = ["normal", "boundary", "error"]
        .iter()
        .flat_map(|class| {
            let path = format!("fixtures/http-corpus/{class}.jsonl");
            let text = std::fs::read_to_string(path).unwrap();
            let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
            lines.collect::<Vec<Value>>()
        })
        .filter(|case| case["route_id"].as_str().unwrap().starts_with("artwork."))
        .collect();
    cases.sort_by_key(|case| case["seq"].as_i64());
    cases
}

async fn send(app: &TestApp<Artwork>, request: &Value, cover: &[u8]) -> Reply {
    let method: axum::http::Method = request["method"].as_str().unwrap().parse().unwrap();
    let uri = request["path"].as_str().unwrap();
    let uri = uri.replace(' ', "%20");
    if request["body"]["kind"] != "multipart" {
        let body = request["body"].get("json").cloned();
        return app.request(method, &uri, body).await;
    }
    let request = Request::builder().method(method).uri(uri);
    let (content_type, body) = support::form("file", Some("cover.jpg"), cover);
    let request = request.header(header::CONTENT_TYPE, content_type);
    app.send(request.body(Body::from(body)).unwrap()).await
}
