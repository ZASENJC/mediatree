//! 独立进程：断开与 `kill -9` 后不留 ffmpeg，大文件并发播放时内存有上限。

#[path = "../../media-probe/tests/support/mod.rs"]
mod support;

use std::fs;
use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use futures_util::future::join_all;
use futures_util::StreamExt as _;
use sdk::testkit::{ModuleProcess, Reply, TestWorld};
use serde_json::json;
use support::{run, started, with_fake, workspace, world};

const MIB: u64 = 1024 * 1024;

async fn spawn(world: &TestWorld, generation: u64) -> ModuleProcess {
    let mut process = world.spawn(env!("CARGO_BIN_EXE_mod-playback"), generation);
    process.wait_ready().await;
    process
}

/// 只收响应头，响应体留给调用者慢慢读。
async fn open(process: &ModuleProcess, uri: &str, range: Option<&str>) -> Response {
    let mut request = Request::get(uri).header("x-mt-auth", "media");
    if let Some(range) = range {
        request = request.header("range", range);
    }
    let request = request.body(Body::empty()).unwrap();
    process.client().send(request).await.unwrap()
}

/// 命令行里含有 `path` 的 ffmpeg 进程数。程序名可能带目录。
fn ffmpeg_reading(path: &str) -> usize {
    let commands = fs::read_dir("/proc").unwrap().filter_map(|entry| {
        let command = fs::read(entry.ok()?.path().join("cmdline")).ok()?;
        String::from_utf8(command).ok()
    });
    commands
        .filter(|command| {
            let program = command.split('\0').next().unwrap_or_default();
            program.ends_with("ffmpeg") && command.contains(path)
        })
        .count()
}

async fn assert_gone_within(limit: Duration, path: &str) {
    let started = Instant::now();
    while ffmpeg_reading(path) > 0 {
        let waited = started.elapsed();
        assert!(waited < limit, "ffmpeg is still running");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 转码产物远大于管道和 socket 的缓冲，客户端不读时 ffmpeg 会一直停在写入上。
fn long_video() -> &'static str {
    let path = "fixtures/media/Anime/葬送的芙莉莲/Season 1/葬送的芙莉莲 S01E02.mkv";
    let target = workspace().join(path);
    run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:duration=60",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=60",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "ac3",
            target.to_str().unwrap(),
        ],
    );
    path
}

#[tokio::test]
async fn no_ffmpeg_survives_a_disconnect_or_kill_9() {
    let world = world("playback").await;
    let path = long_video();
    let mut process = spawn(&world, 1).await;
    for mode in ["audio", "full"] {
        let uri = format!("/api/stream/6?transcode={mode}");
        let mut body = open(&process, &uri, None)
            .await
            .into_body()
            .into_data_stream();
        let first = body.next().await.unwrap().unwrap();
        assert_eq!(&first[4..8], b"ftyp");
        assert_eq!(ffmpeg_reading(path), 1, "{mode}");
        // DIFF-010：转码进行时其他请求照常。
        assert_eq!(process.get("/api/stream/5").await.status, 200);
        drop(body);
        assert_gone_within(Duration::from_secs(2), path).await;
    }

    let mut body = open(&process, "/api/stream/6?transcode=full", None)
        .await
        .into_body()
        .into_data_stream();
    body.next().await.unwrap().unwrap();
    assert_eq!(ffmpeg_reading(path), 1);
    process.kill();
    // 这里没有 host 清理孤儿，ffmpeg 写管道出错后自行退出，收尾的快慢取决于机器负载。
    assert_gone_within(Duration::from_secs(30), path).await;

    let mut process = spawn(&world, 2).await;
    let reply = process.get("/api/stream/5").await;
    assert_eq!((reply.status.as_u16(), reply.body.len()), (200, 16124));
    assert!(process.terminate().await.success(), "{}", process.logs());
}

// DIFF-097：HEAD 与 GET 的状态和响应头相同，转码请求也不启动 ffmpeg。
#[tokio::test]
async fn head_answers_like_get_without_starting_ffmpeg() {
    let real = "PATH=\"$REAL_PATH\" exec ffmpeg \"$@\"";
    let world = with_fake(world("playback").await, "ffmpeg", real);
    let probe = || async { sdk::web::json(&json!({ "duration": 2.005, "streams": [] })) };
    let router = Router::new().route("/internal/media-probe/movies/{id}", get(probe));
    world.host().provide("media.probe@1", router);
    let process = spawn(&world, 1).await;
    let ask = |method: Method, uri: &'static str| {
        let request = Request::builder().method(method).uri(uri);
        process.send(request.body(Body::empty()).unwrap())
    };
    let missing = workspace().join("fixtures/media/JAV/SNIS-001/SNIS-001.mkv");
    fs::remove_file(missing).unwrap();
    for (uri, status) in [
        ("/api/stream/5?transcode=audio", 200),
        ("/api/stream/5?transcode=full&start=1.5", 200),
        ("/api/stream/5?transcode=full&start=abc", 200),
        ("/api/stream/18?transcode=full", 404),
        ("/api/stream/999999?transcode=full", 404),
        ("/api/stream/abc?transcode=full", 422),
        ("/api/stream/5", 200),
        ("/api/media/media/JAV/SNIS-001/poster.jpg", 200),
        ("/api/external-play/5.m3u", 200),
    ] {
        let before = started(&world).len();
        let head = ask(Method::HEAD, uri).await;
        assert_eq!(
            (head.status.as_u16(), head.body.len()),
            (status, 0),
            "{uri}"
        );
        assert_eq!(started(&world).len(), before, "{uri}");
        let whole = ask(Method::GET, uri).await;
        assert_eq!(whole.status, head.status, "{uri}");
        assert_eq!(fields(&head), fields(&whole), "{uri}");
    }
    assert_eq!(started(&world).len(), 3);
}

/// 除去每次都变的 `Date` 和只描述传输方式的 `Transfer-Encoding`。
fn fields(reply: &Reply) -> HeaderMap {
    let mut headers = reply.headers.clone();
    headers.remove("date");
    headers.remove("transfer-encoding");
    headers
}

fn memory_kib(process: &ModuleProcess, field: &str) -> u64 {
    let path = PathBuf::from(format!("/proc/{}/status", process.pid()));
    let status = fs::read_to_string(path).unwrap();
    let line = status.lines().find(|line| line.starts_with(field)).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn ten_large_streams_use_bounded_memory() {
    let world = world("playback").await;
    let video = workspace().join("fixtures/media/JAV/ABP123/ABP123.mp4");
    let file = fs::File::create(&video).unwrap();
    file.set_len(6 * 1024 * MIB).unwrap();
    let beyond_32_bits = 5 * 1024 * MIB;
    file.write_all_at(b"mark", beyond_32_bits).unwrap();
    let process = spawn(&world, 1).await;

    let range = format!("bytes={beyond_32_bits}-{}", beyond_32_bits + 3);
    let part = open(&process, "/api/stream/17", Some(&range)).await;
    let part = axum::body::to_bytes(part.into_body(), 100).await.unwrap();
    assert_eq!(&part[..], b"mark");

    let before = memory_kib(&process, "VmHWM");
    let downloads = (0..10_u64).map(|index| {
        let start = index * 100 * MIB;
        let range = format!("bytes={start}-{}", start + 64 * MIB - 1);
        let process = &process;
        async move {
            let response = open(process, "/api/stream/17", Some(&range)).await;
            assert_eq!(response.status(), 206);
            let mut body = response.into_body().into_data_stream();
            let mut received = body.next().await.unwrap().unwrap().len();
            // 先都停住：没有背压的实现会在这时把文件读进内存。
            tokio::time::sleep(Duration::from_millis(500)).await;
            while let Some(chunk) = body.next().await {
                received += chunk.unwrap().len();
            }
            received as u64
        }
    });
    assert_eq!(join_all(downloads).await, [64 * MIB; 10]);
    let grown = memory_kib(&process, "VmHWM") - before;
    println!("peak memory: {before} KiB + {grown} KiB");
    assert!(grown < 32 * 1024, "grew by {grown} KiB");
}
