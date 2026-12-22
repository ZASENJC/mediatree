//! 作为独立进程运行。

#[path = "../../media-probe/tests/support/mod.rs"]
mod support;

use std::fs;

use axum::body::Body;
use axum::http::{header, Request};
use axum::routing::get;
use axum::Router;
use sdk::testkit::ModuleProcess;
use serde_json::json;
use support::world;

const PROGRAM: &str = env!("CARGO_BIN_EXE_mod-subtitles");

async fn check(process: &ModuleProcess, fonts: usize) {
    let tracks = process.get("/api/subtitle-tracks/21").await.json();
    let indexes: Vec<_> = tracks
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["index"])
        .collect();
    assert_eq!(indexes, [&json!(2), &json!(1000)]);
    let embedded = process.get("/api/subtitle/21/2").await;
    assert!(embedded
        .text()
        .contains("[A4 fixture] embedded SRT subtitle"));
    let gbk = process.get("/api/subtitle/5/1000").await;
    assert!(gbk.text().contains("简体中文 GBK 外挂字幕"));
    let listed = process.get("/api/subtitle-fonts").await.json();
    let listed = listed["fonts"].as_array().unwrap().iter();
    let uploaded = listed.filter(|font| font["name"] == "a.ttf");
    assert_eq!(uploaded.count(), fonts);
}

#[tokio::test]
async fn works_again_after_kill_9_and_keeps_uploaded_fonts() {
    let world = world("subtitles").await;
    let probe = || async {
        let stream = |index: u32, kind: &str| json!({ "index": index, "codec_type": kind, "codec_name": "subrip" });
        let streams = [
            stream(0, "video"),
            stream(1, "audio"),
            stream(2, "subtitle"),
        ];
        sdk::web::json(&json!({ "duration": 2.0, "streams": streams }))
    };
    let router = Router::new().route("/internal/media-probe/movies/{id}", get(probe));
    world.host().provide("media.probe@1", router);

    let mut first = world.spawn(PROGRAM, 1);
    first.wait_ready().await;
    check(&first, 0).await;
    let font: &[u8] = include_bytes!("data/chinese.ttf");
    let head = b"--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.ttf\"\r\n\r\n";
    let upload = Request::post("/api/subtitle-fonts/upload")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=x")
        .body(Body::from([head, font, b"\r\n--x--\r\n"].concat()))
        .unwrap();
    assert_eq!(first.send(upload).await.status, 200);
    first.kill();
    assert_eq!(
        fs::read(world.dir().join("data/fonts/a.ttf")).unwrap(),
        font
    );

    let mut second = world.spawn(PROGRAM, 2);
    second.wait_ready().await;
    check(&second, 1).await;
    // 探测模块停用后，外挂字幕照常。
    world.host().withdraw("media.probe@1");
    let tracks = second.get("/api/subtitle-tracks/21").await.json();
    assert_eq!(tracks.as_array().unwrap().len(), 1);
    assert_eq!(second.get("/api/subtitle/21/1000").await.status, 200);
    assert!(second.terminate().await.success());
}
