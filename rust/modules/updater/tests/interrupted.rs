//! 在更新和回滚的各个时刻 `kill -9`：再次启动时总有一个完整的版本可用，更新可以重来。

mod support;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use sdk::testkit::ModuleProcess;
use serde_json::{json, Value};
use support::{file, listing, text, Package, Rig};

const PROGRAM: &str = env!("CARGO_BIN_EXE_mod-updater");
const OLD: &str = "1.1.01";
const NEW: &str = "1.1.02";
const KILLS: u32 = 24;

/// 解包要花些时间的应用包，`mark` 用来区分两份同版本的包。
fn slow(version: &str, mark: &str) -> Package {
    let mut package = Package::new(version);
    for index in 0..60 {
        let content = format!("{mark}{index}").repeat(100_000);
        package = package.with(file(&format!("modules/{index}/bin/mod"), content));
    }
    package
}

fn is_exactly(directory: &Path, package: &Package) -> bool {
    let same = |name: &str, content: &[u8]| {
        fs::read(directory.join(name)).is_ok_and(|found| found == content)
    };
    let mut members = package.members.iter();
    members.all(|member| same(&member.name, &member.content))
}

fn request(path: &str, body: &Value) -> Request<Body> {
    Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// 发出请求，过 `after` 之后强杀。返回时请求已经失败或完成。
async fn killed(process: &mut ModuleProcess, request: Request<Body>, after: Duration) {
    let client = process.client().clone();
    let mut request = request;
    let level = "app".parse().unwrap();
    request.headers_mut().insert("x-mt-auth", level);
    let sent = tokio::spawn(async move { client.send(request).await.is_ok() });
    tokio::time::sleep(after).await;
    process.kill();
    let _ = sent.await;
}

async fn started(rig: &Rig, generation: u64) -> ModuleProcess {
    let mut process = rig.world.spawn(PROGRAM, generation);
    process.wait_ready().await;
    process
}

/// 发出请求并等它做完。机器很忙时，解包可能超过测试客户端默认的 5 秒。
async fn completed(process: &ModuleProcess, mut request: Request<Body>) -> (u16, String) {
    let client = process.client().clone();
    let client = client.with_timeout(Duration::from_secs(60));
    let level = "app".parse().unwrap();
    request.headers_mut().insert("x-mt-auth", level);
    let answer = client.send(request).await.unwrap();
    let status = answer.status().as_u16();
    let body = Body::new(answer.into_body());
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// 不打断时请求要多久。
async fn duration(rig: Rig, request: Request<Body>) -> Duration {
    let rig = rig.for_processes();
    let process = started(&rig, 1).await;
    let start = Instant::now();
    let (status, body) = completed(&process, request).await;
    assert_eq!(status, 200, "{body}");
    start.elapsed()
}

/// 重新启动后没有半途的状态和残留，再更新一次能成功。
async fn assert_recovers(mut rig: Rig) {
    rig.boot();
    let rig = rig.for_processes();
    let process = started(&rig, 2).await;
    let status = process.get("/api/update/status").await.json();
    let settled = ["idle", "success", "error"].contains(&text(&status["status"]));
    assert!(settled, "{status}");
    let left = listing(&rig.releases());
    assert!(
        !left.iter().any(|name| name.ends_with(".staging")),
        "{left:?}"
    );
    let perform = request("/api/update/perform", &json!({ "version": NEW }));
    let (status, body) = completed(&process, perform).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(rig.pointer("current"), NEW);
}

async fn upgrading(package: &Package) -> Rig {
    let mut rig = Rig::new("1.0.00").await;
    rig.run_package(OLD);
    rig.site.publish(package);
    rig
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_killed_at_any_moment_leaves_a_complete_version() {
    let package = slow(NEW, "new");
    let perform = || request("/api/update/perform", &json!({ "version": NEW }));
    let total = duration(upgrading(&package).await, perform()).await;
    let mut stages = Vec::new();
    for index in 0..KILLS {
        let rig = upgrading(&package).await.for_processes();
        let mut process = started(&rig, 1).await;
        killed(&mut process, perform(), total * index / (KILLS - 2)).await;
        stages.push(text(&rig.status()["status"]).to_owned());

        let current = rig.pointer("current");
        assert!([OLD, NEW].contains(&current.as_str()), "{current}");
        assert!(is_exactly(&rig.releases().join(OLD), &Package::new(OLD)));
        if current == NEW {
            assert!(
                is_exactly(&rig.releases().join(NEW), &package),
                "{stages:?}"
            );
            assert_eq!(rig.pointer("previous"), OLD);
        }
        assert_recovers(rig).await;
    }
    assert!(
        stages.iter().any(|stage| stage == "installing"),
        "{stages:?}"
    );
}

/// 重装正在运行的版本时，它的目录不能有一刻是缺的。
#[tokio::test(flavor = "multi_thread")]
async fn reinstalling_the_running_version_never_leaves_it_incomplete() {
    let package = slow(NEW, "new");
    let previous = slow(NEW, "old");
    let perform = || request("/api/update/perform", &json!({ "version": NEW }));
    let rig = async || {
        let mut rig = Rig::new("1.0.00").await;
        rig.run_package(NEW);
        previous.unpack(&rig.releases().join(NEW));
        rig.site.publish(&package);
        rig
    };
    let total = duration(rig().await, perform()).await;
    for index in 0..KILLS {
        let rig = rig().await.for_processes();
        let mut process = started(&rig, 1).await;
        // 换目录在最后，多数落在后半段。
        let after = total / 2 + total * index / (2 * KILLS - 4);
        killed(&mut process, perform(), after).await;
        assert_eq!(rig.pointer("current"), NEW);
        let directory = rig.releases().join(NEW);
        assert!(is_exactly(&directory, &previous) || is_exactly(&directory, &package));
        assert_recovers(rig).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_killed_at_any_moment_leaves_a_complete_version() {
    let rollback = || request("/api/update/rollback", &json!({}));
    let rig = async || {
        let rig = upgrading(&Package::new(NEW)).await;
        Package::new("1.1.00").unpack(&rig.releases().join("1.1.00"));
        rig.point("previous", "1.1.00");
        rig
    };
    let total = duration(rig().await, rollback()).await;
    for index in 0..KILLS {
        let rig = rig().await.for_processes();
        let mut process = started(&rig, 1).await;
        killed(&mut process, rollback(), total * index / (KILLS - 2)).await;
        let current = rig.pointer("current");
        assert!([OLD, "1.1.00"].contains(&current.as_str()), "{current}");
        assert!([OLD, "1.1.00"].contains(&rig.pointer("previous").as_str()));
        rig.assert_startable();
        assert_recovers(rig).await;
    }
}
