//! 断网、磁盘写满、重启失败和并发请求：旧版本始终可用。

mod support;

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use mt_net::{Hop, NetError};
use sdk::testkit::{eventually, TestWorld};
use serde_json::json;
use support::{answer, detail, file, listing, perform, sha256, text, Package, Rig};

const OLD: &str = "1.1.01";
const NEW: &str = "1.1.02";

/// 压缩不动的内容，归档因此有 `bytes` 这么大。
fn noise(bytes: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let words = std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()
    });
    words.take(bytes / 8).flatten().collect()
}

fn large(bytes: usize) -> Package {
    Package::new(NEW).with(file("bin/mt-gateway", noise(bytes)))
}

fn is_archive(hop: &Hop) -> bool {
    hop.url.path().ends_with(".tar.gz")
}

fn range(hop: &Hop) -> String {
    let range = hop.headers.iter().find(|(name, _)| name == "range");
    range.map(|(_, range)| range.clone()).unwrap_or_default()
}

fn cut() -> NetError {
    NetError::Upstream("connection reset".to_owned())
}

/// 正在运行 [`OLD`]，可以更新到 `package`。
async fn upgrading(package: &Package) -> Rig {
    let mut rig = Rig::new("1.0.00").await;
    rig.run_package(OLD);
    rig.site.publish(package);
    rig
}

fn assert_old_version_kept(rig: &Rig) {
    assert_eq!(rig.pointer("current"), OLD);
    assert_eq!(listing(&rig.releases()), [OLD, "current"]);
    assert_eq!(rig.restarts(), 0);
    rig.assert_startable();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shaky_connection_resumes_where_it_stopped() {
    let package = large(10 << 20);
    let rig = upgrading(&package).await;
    let mut attempts = HashMap::new();
    rig.site.intercept(move |hop| {
        if !is_archive(hop) {
            return None;
        }
        let range = range(hop);
        let attempt = attempts.entry(range.clone()).or_insert(0);
        *attempt += 1;
        assert!(
            *attempt <= 3,
            "a finished piece was requested again: {range}"
        );
        match *attempt {
            1 => Some(Err(cut())),
            // 连接提前结束，只收到一部分。
            2 => Some(answer(206, "partial")),
            _ => None,
        }
    });
    let reply = perform(&rig.app().await, NEW).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(rig.pointer("current"), NEW);
    let installed = fs::read(rig.releases().join(NEW).join("bin/mt-gateway")).unwrap();
    assert_eq!(sha256(&installed), sha256(&noise(10 << 20)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_keeps_the_old_version() {
    let rig = upgrading(&large(10 << 20)).await;
    rig.site
        .intercept(|hop| (is_archive(hop) && range(hop) != "bytes=0-4194303").then(|| Err(cut())));
    let app = rig.app().await;
    let reply = perform(&app, NEW).await;
    assert_eq!(reply.status, 502, "{}", reply.text());
    assert_old_version_kept(&rig);
    let status = app.get("/api/update/status").await.json();
    assert_eq!(status["status"], "error");
    assert_eq!(text(&status["message"]), detail(&reply));
    assert_eq!(
        listing(&rig.updates()),
        ["status.json"],
        "no partial archive"
    );

    rig.site.restore();
    assert_eq!(perform(&app, NEW).await.status, 200);
    assert_eq!(rig.pointer("current"), NEW);
}

/// 不支持分段的服务器返回 200 和整个文件；错位的分段不能拼进去。
#[tokio::test(flavor = "multi_thread")]
async fn pieces_are_checked_before_they_are_joined() {
    let package = large(5 << 20);
    let archive = package.archive();
    let rig = upgrading(&package).await;
    let whole = archive.clone();
    rig.site
        .intercept(move |hop| is_archive(hop).then(|| answer(200, whole.clone())));
    let app = rig.app().await;
    assert_eq!(perform(&app, NEW).await.status, 200);
    drop(app);

    let rig = upgrading(&package).await;
    rig.site.intercept(move |hop| {
        is_archive(hop).then(|| {
            let mut reply = answer(206, archive[..4 << 20].to_vec()).unwrap();
            let range = format!("bytes 1-{}/{}", 4 << 20, archive.len());
            reply.headers.push(("content-range".to_owned(), range));
            Ok(reply)
        })
    });
    assert_eq!(perform(&rig.app().await, NEW).await.status, 502);
    assert_old_version_kept(&rig);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_that_does_not_happen_is_reported() {
    let mut rig = upgrading(&Package::new(NEW)).await;
    rig.environment.host = None;
    let app = rig.app().await;
    assert_eq!(perform(&app, NEW).await.status, 200);
    eventually("the failure is reported", || {
        rig.status()["status"] == "error"
    })
    .await;
    assert!(text(&rig.status()["message"]).contains("请手动重启容器"));
    drop(app);

    // 用户照做之后就是成功。
    rig.boot();
    let app = rig.app().await;
    let status = app.get("/api/update/status").await.json();
    assert_eq!(status["status"], "success");
    assert_eq!(status["version"], NEW);
}

/// DIFF-126：Python 会让两次更新同时写同一个目录。
#[tokio::test(flavor = "multi_thread")]
async fn diff_126_only_one_update_runs_and_it_outlives_the_browser() {
    let rig = upgrading(&Package::new(NEW)).await;
    let app = rig.app().await;
    let held = rig.site.downloads.write().await;
    let status = || text(&rig.status()["status"]).to_owned();
    {
        let update = perform(&app, NEW);
        tokio::pin!(update);
        let downloading = eventually("the download starts", || status() == "downloading");
        tokio::select! {
            _ = &mut update => panic!("the download is held"),
            () = downloading => {}
        }
        let second = perform(&app, NEW).await;
        assert_eq!(second.status, 409);
        assert!(!detail(&second).is_ascii(), "{}", detail(&second));
        let rollback = app.post("/api/update/rollback", json!({})).await;
        assert_eq!(rollback.status, 409);
        // 离开这里时请求被丢弃，等同于浏览器断开。
    }
    drop(held);
    eventually("the update finishes anyway", || {
        rig.pointer("current") == NEW
    })
    .await;
    eventually("the host is asked to restart", || rig.restarts() == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_data_directory_that_cannot_be_written_is_reported() {
    use std::os::unix::fs::PermissionsExt as _;
    if rustix::process::geteuid().is_root() {
        return eprintln!("skipped: root ignores permissions");
    }
    let rig = upgrading(&Package::new(NEW)).await;
    let app = rig.app().await;
    let mode = |mode| fs::set_permissions(rig.releases(), fs::Permissions::from_mode(mode));
    mode(0o555).unwrap();
    let reply = perform(&app, NEW).await;
    mode(0o755).unwrap();
    assert_eq!(reply.status, 500);
    assert!(
        detail(&reply).contains("数据目录不可写"),
        "{}",
        detail(&reply)
    );
    assert_old_version_kept(&rig);
}

/// 在只有 `megabytes` 的临时文件系统上重新执行本测试程序里的 `inner`。
/// 需要用户命名空间；系统不允许时跳过。
fn on_a_small_disk(inner: &str, megabytes: u32) {
    let directory = tempfile::tempdir().unwrap();
    let script = r#"mount -t tmpfs -o size="$1"m,mode=0700 tmpfs "$2" || exit 77
        SMALL_DISK="$2" exec "$3" --exact "$4" --ignored --nocapture"#;
    let output = Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "sh",
            "-c",
            script,
            "sh",
        ])
        .arg(megabytes.to_string())
        .arg(directory.path())
        .arg(std::env::current_exe().unwrap())
        .arg(inner)
        .output();
    let Ok(output) = output else {
        return eprintln!("skipped: unshare is not installed");
    };
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(77) || text.contains("unshare failed") {
        return eprintln!("skipped: user namespaces are not available");
    }
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

/// 写到只剩 `free` 字节。
fn fill(directory: &Path, free: u64) -> PathBuf {
    let path = directory.join("filler");
    let mut filler = fs::File::create(&path).unwrap();
    while filler.write_all(&[1; 4096]).is_ok() {}
    let length = filler.metadata().unwrap().len();
    filler.set_len(length.saturating_sub(free)).unwrap();
    path
}

#[test]
fn a_disk_that_is_full_at_any_step() {
    on_a_small_disk("disk_full", 12);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "由 a_disk_that_is_full_at_any_step 在小磁盘上执行"]
async fn disk_full() {
    let disk = PathBuf::from(std::env::var_os("SMALL_DISK").expect("run by on_a_small_disk"));
    let package = large(1 << 20);
    let size = 2 * package.archive().len() as u64;
    // 粗略覆盖下载与解包，再逐块覆盖解包完成前后与改写指针。
    let coarse = (0..size).step_by(128 << 10);
    let fine = (size - (32 << 10)..size + (64 << 10)).step_by(4096);
    let (mut refused, mut installed) = (0, 0);
    for free in coarse.chain(fine) {
        let data = disk.join("data");
        let mut rig = Rig::with_data(TestWorld::new("updater").await, data.clone(), "1.0.00");
        rig.run_package(OLD);
        rig.site.publish(&package);
        let app = rig.app().await;
        let filler = fill(&disk, free);
        let reply = perform(&app, NEW).await;
        if reply.status == 200 {
            installed += 1;
            assert_eq!(rig.pointer("current"), NEW);
            rig.assert_startable();
        } else {
            refused += 1;
            assert_eq!(reply.status, 507, "{free}: {}", reply.text());
            assert!(detail(&reply).contains("磁盘空间不足"));
            assert_eq!(rig.pointer("current"), OLD, "{free}");
            rig.assert_startable();
            fs::remove_file(&filler).unwrap();
            assert_eq!(
                perform(&app, NEW).await.status,
                200,
                "{free}: works once there is room"
            );
            assert_eq!(rig.pointer("previous"), OLD);
        }
        drop(app);
        // 等请求重启的后台任务写完状态再清空磁盘。
        eventually("the restart is requested", || rig.restarts() == 1).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = fs::remove_file(filler);
        fs::remove_dir_all(&data).unwrap();
    }
    assert!(
        refused > 10 && installed > 5,
        "{refused} refused, {installed} installed"
    );
}
