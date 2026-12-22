//! 作为独立进程运行。

#[path = "../../media-probe/tests/support/mod.rs"]
mod support;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, Request};
use axum::routing::get;
use axum::Router;
use futures_util::future::join_all;
use sdk::testkit::{eventually, ModuleProcess, TestWorld};
use serde_json::json;
use support::{started, with_fake, workspace, world};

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

fn provide_probe(world: &TestWorld) {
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
}

#[tokio::test]
async fn works_again_after_kill_9_and_keeps_uploaded_fonts() {
    let world = world("subtitles").await;
    provide_probe(&world);
    let mut first = world.spawn(PROGRAM, 1);
    first.wait_ready().await;
    check(&first, 0).await;
    let font: &[u8] = include_bytes!("fixtures/chinese.ttf");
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

/// DIFF-010：ffmpeg 卡住时最多占用两个进程，其他请求照常，客户端断开后进程随即结束。
#[tokio::test]
async fn stuck_conversions_are_limited_and_stop_with_the_client() {
    let world = with_fake(world("subtitles").await, "ffmpeg", "exec sleep 60");
    provide_probe(&world);
    let mut process = world.spawn(PROGRAM, 1);
    process.wait_ready().await;
    {
        let paths = [4, 5, 20, 21].map(|id| format!("/api/subtitle/{id}/2"));
        let stuck = join_all(paths.iter().map(|path| process.get(path)));
        let others = async {
            eventually("two conversions run", || started(&world).len() == 2).await;
            let answered =
                tokio::time::timeout(Duration::from_secs(1), process.get("/api/subtitle/5/1000"));
            assert_eq!(answered.await.unwrap().status, 200);
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(started(&world).len(), 2);
        };
        tokio::select! {
            _ = stuck => panic!("a stuck conversion finished"),
            () = others => {}
        }
    }
    let left = Instant::now();
    let running = |pid: &u32| Path::new(&format!("/proc/{pid}")).exists();
    while started(&world).iter().any(running) {
        assert!(left.elapsed() < Duration::from_secs(2), "ffmpeg survives");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn peak_memory(process: &ModuleProcess) -> u64 {
    let status = fs::read_to_string(format!("/proc/{}/status", process.pid())).unwrap();
    let line = status.lines().find(|line| line.starts_with("VmHWM"));
    let kib = line.unwrap().split_whitespace().nth(1).unwrap();
    kib.parse::<u64>().unwrap() / 1024
}

// DIFF-112
#[tokio::test]
async fn many_large_subtitles_at_once_use_bounded_memory() {
    let subtitle = workspace().join("fixtures/media/Edge Cases/单视频目录/单视频.chs.ass");
    let size = 60 * 1024 * 1024;
    fs::write(&subtitle, "字幕\n".repeat(size / 7)).unwrap();
    let world = world("subtitles").await;
    let mut process = world.spawn(PROGRAM, 1);
    process.wait_ready().await;
    let client = process.client().clone();
    let client = client.with_timeout(Duration::from_secs(60));
    let before = peak_memory(&process);
    let requests = (0..12).map(|_| async {
        let request = Request::get("/api/subtitle/11/1000").header("x-mt-auth", "app");
        let request = request.body(Body::empty()).unwrap();
        let response = client.send(request).await.unwrap();
        assert_eq!(response.status(), 200);
        // 先收下响应头不读内容，让尽可能多的字幕同时留在内存里。
        tokio::time::sleep(Duration::from_secs(1)).await;
        let body = axum::body::to_bytes(response.into_body(), size).await;
        body.unwrap().len()
    });
    assert_eq!(join_all(requests).await, [size / 7 * 7; 12]);
    let grown = peak_memory(&process) - before;
    println!("peak memory: {before} MiB + {grown} MiB");
    assert!(grown < 400, "grew by {grown} MiB");
}

// DIFF-112
#[tokio::test]
async fn an_embedded_subtitle_over_the_limit_says_so() {
    let too_much = "exec head -c 134217729 /dev/zero";
    let world = with_fake(world("subtitles").await, "ffmpeg", too_much);
    provide_probe(&world);
    let mut process = world.spawn(PROGRAM, 1);
    process.wait_ready().await;
    let refused = process.get("/api/subtitle/21/2").await;
    assert_eq!(refused.status, 413);
    assert!(refused.text().contains("字幕超过 128 MB"));
}
