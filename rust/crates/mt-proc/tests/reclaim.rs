//! 进程组的回收。用 `/proc` 观察真实进程，所以只在 Linux 上运行。
#![cfg(target_os = "linux")]

use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use mt_proc::{run, Pool, Running, Spec, TERM_GRACE};

fn sh(script: &str) -> Spec {
    Spec::new("sh", ["-c", script]).with_timeout(Some(Duration::from_secs(5)))
}

/// 僵尸进程不算存活：它的 `exe` 链接已经读不出来。
fn alive(pid: &str) -> bool {
    std::fs::read_link(Path::new("/proc").join(pid).join("exe")).is_ok()
}

async fn gone_within(pid: &str, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while alive(pid) {
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

async fn idle(pool: &Pool) {
    let released = async {
        while pool.active() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_millis(500), released)
        .await
        .expect("the slot is returned once the group is reaped");
}

async fn first_line(running: &mut Running) -> Vec<String> {
    let chunk = running.next().await.unwrap().unwrap();
    let text = String::from_utf8(chunk.to_vec()).unwrap();
    text.split_whitespace().map(str::to_string).collect()
}

#[tokio::test]
async fn a_descendant_left_by_the_leader_is_reclaimed() {
    let started = Instant::now();
    let output = run(sh("sleep 4 & echo $!")).unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(gone_within(output.stdout_text().trim(), Duration::from_millis(200)).await);
}

#[tokio::test]
async fn dropping_a_stream_kills_a_group_that_ignores_sigterm() {
    let pool = Pool::transcode();
    let script = "trap '' TERM
        sh -c 'trap \"\" TERM; while :; do sleep 0.1; done' &
        echo $$ $!; while :; do sleep 0.1; done";
    let mut running = pool.stream(&sh(script)).await.unwrap();
    let pids = first_line(&mut running).await;
    assert_eq!(pids.len(), 2);
    assert!(pids.iter().all(|pid| alive(pid)));

    drop(running);
    tokio::time::sleep(TERM_GRACE / 2).await;
    // 名额跟着进程走，不跟着句柄走。
    assert_eq!(pool.active(), 1);
    for pid in &pids {
        assert!(gone_within(pid, Duration::from_millis(1200)).await, "{pid}");
    }
    idle(&pool).await;
}

#[tokio::test]
async fn cancelling_a_run_reclaims_the_process() {
    let pool = Pool::probe();
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("pid");
    let script = format!("echo $$ > {}; sleep 30", marker.display());
    let cancelled = tokio::time::timeout(Duration::from_millis(300), pool.run(sh(&script))).await;
    assert!(cancelled.is_err());
    let pid = std::fs::read_to_string(marker).unwrap();
    assert!(gone_within(pid.trim(), Duration::from_secs(1)).await);
    idle(&pool).await;
}

#[tokio::test]
async fn a_stream_reports_how_the_process_ended() {
    let mut running = Pool::transcode()
        .stream(&sh("echo data; echo broken >&2; exit 4"))
        .await
        .unwrap();
    let mut bytes = Vec::new();
    while let Some(chunk) = running.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    let exit = running.finish().await.unwrap();
    assert_eq!(bytes, b"data\n");
    assert_eq!(exit.code, Some(4));
    assert_eq!(exit.stderr.as_str(), "broken\n");
}

#[tokio::test]
async fn a_daemon_that_escaped_the_group_cannot_hold_the_result() {
    let started = Instant::now();
    let output = Pool::probe()
        .run(sh("setsid sleep 3 & echo done"))
        .await
        .unwrap();
    assert_eq!(output.stdout_text(), "done\n");
    assert!(started.elapsed() < Duration::from_secs(2));
}
