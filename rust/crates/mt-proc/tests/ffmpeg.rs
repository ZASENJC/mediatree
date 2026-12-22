//! 真实 ffmpeg 转码，客户端中途断开。需要 `PATH` 中有 ffmpeg。
#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use mt_proc::{Pool, Spec};

/// 命令行里带有 `marker` 的存活进程数。
fn processes(marker: &str) -> usize {
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read(entry.path().join("cmdline")).ok())
        .filter(|cmdline| String::from_utf8_lossy(cmdline).contains(marker))
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disconnected_transcode_leaves_no_process_behind() {
    let pool = Pool::transcode();
    let marker = format!("comment=mt-proc-{}", std::process::id());
    let spec = Spec::ffmpeg([
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x360:rate=30",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-metadata",
        &marker,
        "-movflags",
        "frag_keyframe+empty_moov",
        "-f",
        "mp4",
        "-",
    ]);

    let mut streams = Vec::new();
    for _ in 0..3 {
        let mut running = pool.stream(&spec).await.expect("ffmpeg must be on PATH");
        let first = running.next().await.unwrap().unwrap();
        assert_eq!(&first[4..8], b"ftyp");
        let mut received = first.len();
        while received < 200_000 {
            received += running.next().await.unwrap().unwrap().len();
        }
        streams.push(running);
    }
    assert_eq!(processes(&marker), 3);
    assert_eq!(pool.active(), 3);

    let disconnected = Instant::now();
    drop(streams);
    while processes(&marker) > 0 || pool.active() > 0 {
        assert!(disconnected.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!("reclaimed after {:?}", disconnected.elapsed());
}
