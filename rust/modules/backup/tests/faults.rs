//! 在各个步骤中断：`kill -9`、客户端断开、磁盘写满。

mod support;

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::Request;
use http_body_util::BodyExt as _;
use sdk::testkit::{eventually, ModuleProcess, TestWorld};
use sdk::TaskState;
use serde_json::json;
use support::{count, detail, download, golden, sha256, upload, Rig};

const PROGRAM: &str = env!("CARGO_BIN_EXE_mod-backup");

async fn spawn(rig: &Rig, generation: u64) -> ModuleProcess {
    let mut process = rig.world.spawn(PROGRAM, generation);
    process.wait_ready().await;
    process
}

fn full_backup() -> Request<Body> {
    Request::get("/api/backup?backup_type=full")
        .header("x-mt-auth", "download")
        .body(Body::empty())
        .unwrap()
}

/// 压不小的内容，免得测的是压缩率。
fn noise(size: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut noise = Vec::with_capacity(size + 8);
    while noise.len() < size {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        noise.extend_from_slice(&state.to_le_bytes());
    }
    noise.truncate(size);
    noise
}

fn staging(rig: &Rig) -> Vec<PathBuf> {
    let entries = fs::read_dir(rig.data.join(".restore"));
    entries
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().path())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_killed_halfway_is_visibly_broken_and_cleaned_up() {
    let rig = Rig::new().await;
    fs::create_dir(rig.data.join("covers")).unwrap();
    fs::write(rig.data.join("covers/big.jpg"), noise(8 << 20)).unwrap();
    let mut first = spawn(&rig, 1).await;
    let response = first.client().send(full_backup()).await.unwrap();
    let mut body = response.into_body();
    assert!(body.frame().await.unwrap().is_ok());
    first.kill();
    let mut broken = false;
    while let Some(frame) = body.frame().await {
        broken = frame.is_err();
    }
    assert!(broken, "a truncated archive must not look complete");
    assert!(fs::read_dir(rig.backups()).unwrap().count() > 0);

    let second = spawn(&rig, 2).await;
    rig.assert_no_leftovers();
    assert_eq!(second.send(full_backup()).await.status, 200);
    assert_eq!(rig.movies(), 24);
}

/// 下载读的是正在使用的封面，恢复把它们换掉之后，数据库和封面就不是一套了。
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_breaks_off_a_full_download() {
    let rig = Rig::new().await;
    let process = spawn(&rig, 1).await;
    fs::create_dir(rig.data.join("covers")).unwrap();
    for name in ["1.jpg", "2.jpg"] {
        fs::write(rig.data.join("covers").join(name), noise(8 << 20)).unwrap();
    }
    let client = process.client().clone();
    let client = client.with_timeout(Duration::from_secs(60));
    let rest = async |mut body: Body| {
        let mut whole = true;
        while let Some(frame) = body.frame().await {
            whole = frame.is_ok();
        }
        whole
    };
    let began = async || {
        let mut body = client.send(full_backup()).await.unwrap().into_body();
        assert!(body.frame().await.unwrap().is_ok());
        Body::new(body)
    };
    let restore = async |content: &[u8]| {
        let (mut parts, body) = upload("a.tar.gz", content).into_parts();
        parts.headers.insert("x-mt-auth", "app".parse().unwrap());
        let answer = client.send(Request::from_parts(parts, body)).await;
        answer.unwrap().status().as_u16()
    };
    let archive = support::archive(&[support::file("covers/2.jpg", "restored")]);

    let body = began().await;
    assert_eq!(restore(&archive).await, 200);
    assert!(!rest(body).await, "a mixed archive must not look complete");
    // 没有动过文件的恢复不影响下载，之后开始的下载也不受影响。
    let body = began().await;
    assert_eq!(restore(b"not a backup").await, 400);
    assert!(rest(body).await);
    eventually("nothing is left", || {
        staging(&rig).is_empty() && fs::read_dir(rig.backups()).unwrap().count() == 0
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_backup_does_not_grow_with_the_library() {
    let rig = Rig::new().await;
    fs::create_dir(rig.data.join("covers")).unwrap();
    let size = 48 << 20;
    let chunk = noise(size / 16);
    for index in 0..16 {
        fs::write(rig.data.join(format!("covers/{index}.jpg")), &chunk).unwrap();
    }
    let process = spawn(&rig, 1).await;
    let status = || fs::read_to_string(format!("/proc/{}/status", process.pid())).unwrap();
    let kilobytes = |name: &str| {
        let status = status();
        let line = status.lines().find(|line| line.starts_with(name)).unwrap();
        line.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<usize>()
            .unwrap()
    };
    let before = kilobytes("VmRSS:");
    let mut body = process
        .client()
        .send(full_backup())
        .await
        .unwrap()
        .into_body();
    let mut received = 0;
    while let Some(frame) = body.frame().await {
        received += frame.unwrap().into_data().unwrap().len();
    }
    assert!(received > size);
    let grown = (kilobytes("VmHWM:") - before) * 1024;
    // Python 要用掉数据量的好几倍。
    let recorded = golden("memory.json");
    let band = recorded["delta_over_data_band"].as_str().unwrap();
    let (python, _) = band.split_once('-').unwrap();
    assert!(python.parse::<f64>().unwrap() > 3.0);
    assert!(grown < size / 5, "{} KiB more memory", grown / 1024);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_or_killed_upload_changes_nothing() {
    let rig = Rig::new().await;
    let before = sha256(&rig.database());
    let mut process = spawn(&rig, 1).await;
    let send_half = || {
        let context = rig.world.context(1);
        let mut socket =
            std::os::unix::net::UnixStream::connect(context.socket_path().unwrap()).unwrap();
        let head = format!(
            "POST /api/restore/upload HTTP/1.1\r\nHost: mediatree\r\nX-MT-Auth: app\r\n\
             X-MT-Internal-Token: {}\r\nContent-Length: 9000000\r\n\
             Content-Type: multipart/form-data; boundary=mt\r\n\r\n--mt\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"a.db\"\r\n\r\n",
            context.internal_token.expose()
        );
        socket.write_all(head.as_bytes()).unwrap();
        socket.write_all(&noise(1 << 20)).unwrap();
        socket
    };
    let socket = send_half();
    eventually("the upload is being stored", || staging(&rig).len() == 1).await;
    drop(socket);
    eventually("a cancelled upload is removed", || staging(&rig).is_empty()).await;

    let _socket = send_half();
    eventually("the upload is being stored", || staging(&rig).len() == 1).await;
    process.kill();
    assert_eq!(staging(&rig).len(), 1);
    let _process = spawn(&rig, 2).await;
    eventually("the next generation removes it", || {
        staging(&rig).is_empty()
    })
    .await;
    assert_eq!(sha256(&rig.database()), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_task_interrupted_by_a_kill_is_done_again() {
    let rig = Rig::new().await;
    let mut process = spawn(&rig, 1).await;
    // storaged 不回答时把进程杀掉。
    let snapshot = rig.storaged.clone();
    let killed = Arc::new(AtomicBool::new(false));
    let released = Arc::clone(&killed);
    rig.world.storaged().on("admin.snapshot", move |_| {
        tokio::task::block_in_place(|| {
            while !released.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Err((500, "io".to_owned()))
    });
    let request = Request::post("/api/backups")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(process.send(request).await.status, 200);
    process.kill();
    rig.world.host().interrupt_tasks();
    killed.store(true, Ordering::SeqCst);
    rig.world.storaged().on("admin.snapshot", move |args| {
        let answer =
            tokio::task::block_in_place(|| snapshot.command("backup", "admin.snapshot", args));
        answer.map_err(|(status, _)| (status, "io".to_owned()))
    });
    let _process = spawn(&rig, 2).await;
    eventually("the task is completed", || {
        rig.world.host().tasks()[0].state == TaskState::Done
    })
    .await;
    rig.assert_no_leftovers();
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

async fn small_rig() -> Rig {
    let data = PathBuf::from(std::env::var_os("SMALL_DISK").expect("run by on_a_small_disk"));
    Rig::with_data(TestWorld::new("backup").await, data)
}

/// 写满磁盘。
fn fill(directory: &Path) -> PathBuf {
    let path = directory.join("filler");
    let mut file = fs::File::create(&path).unwrap();
    while file.write_all(&[1; 4096]).is_ok() {}
    path
}

#[test]
fn a_disk_that_fills_up_during_an_upload() {
    on_a_small_disk("disk_full_during_upload", 80);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "由 a_disk_that_fills_up_during_an_upload 在小磁盘上执行"]
async fn disk_full_during_upload() {
    let rig = small_rig().await;
    let app = rig.app().await;
    let before = sha256(&rig.database());

    // 声明的长度就放不下。
    let reply = app.send(upload("a.db", &noise(30 << 20))).await;
    assert_eq!(reply.status, 507);
    assert!(detail(&reply).contains("磁盘剩余空间不足"));

    // 接收途中写满。
    let (sender, receiver) = tokio::sync::mpsc::channel::<Bytes>(1);
    let body = futures_util::stream::unfold(receiver, |mut receiver| async {
        let chunk = receiver.recv().await?;
        Some((Ok::<_, std::io::Error>(chunk), receiver))
    });
    let request = Request::post("/api/restore/upload")
        .header("content-type", "multipart/form-data; boundary=mt")
        .body(Body::from_stream(body))
        .unwrap();
    let data = rig.data.clone();
    let feed = tokio::spawn(async move {
        let head =
            "--mt\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.db\"\r\n\r\n";
        sender.send(head.into()).await.unwrap();
        sender.send(noise(1 << 20).into()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let filler = tokio::task::spawn_blocking(move || fill(&data))
            .await
            .unwrap();
        for _ in 0..4 {
            sender.send(noise(1 << 20).into()).await.unwrap();
        }
        sender.send("\r\n--mt--\r\n".into()).await.unwrap();
        filler
    });
    let reply = app.send(request).await;
    let filler = feed.await.unwrap();
    assert_eq!(reply.status, 507, "{}", reply.text());
    assert_eq!(detail(&reply), "磁盘空间不足，恢复未完成");
    fs::remove_file(filler).unwrap();
    assert_eq!(sha256(&rig.database()), before);
    rig.assert_no_leftovers();

    // 腾出空间后一切照常。
    assert_eq!(download(&app, "/api/backup").await.status, 200);
}

#[test]
fn a_full_disk_refuses_backups_and_keeps_the_old_ones() {
    on_a_small_disk("disk_full_before_backup", 80);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "由 a_full_disk_refuses_backups_and_keeps_the_old_ones 在小磁盘上执行"]
async fn disk_full_before_backup() {
    let rig = small_rig().await;
    let app = rig
        .world
        .mount(|platform| {
            backup::Backup::new(platform)
                .unwrap()
                .with_tick(Duration::from_millis(20))
        })
        .await;
    let old = rig.backups().join("mediatree_auto_20200101_000000.db");
    let content = download(&app, "/api/backup").await.body;
    fs::write(&old, content).unwrap();
    let saved = app.post("/api/backup/schedule", json!({ "keep": 1 })).await;
    assert_eq!(saved.status, 200);
    let filler = fill(&rig.data);
    let refused = download(&app, "/api/backup").await;
    assert_eq!(refused.status, 507);
    assert!(detail(&refused).contains("磁盘剩余空间不足"));

    // 只够保存设置，不够备份。
    let length = fs::metadata(&filler).unwrap().len();
    let filler = fs::File::options().write(true).open(&filler).unwrap();
    filler.set_len(length - (4 << 20)).unwrap();
    let enabled = app
        .post("/api/backup/schedule", json!({ "enabled": true }))
        .await;
    assert_eq!(enabled.status, 200);
    let second = fill(&rig.backups());
    eventually("a scheduled backup is refused", || {
        let tasks = rig.world.host().tasks();
        tasks.iter().any(|task| task.state == TaskState::Failed)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        rig.world.host().tasks().len(),
        1,
        "it is not retried at once"
    );
    let schedule = app.get("/api/backup/schedule").await.json();
    assert!(schedule["last_error"].as_str().unwrap().contains("磁盘"));
    // 打开备份时 SQLite 要建临时文件。
    fs::remove_file(second).unwrap();
    assert_eq!(count(&old, "movies"), 24);
}

#[test]
fn a_disk_that_fills_up_during_a_restore() {
    on_a_small_disk("disk_full_during_restore", 90);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "由 a_disk_that_fills_up_during_a_restore 在小磁盘上执行"]
async fn disk_full_during_restore() {
    let rig = small_rig().await;
    let app = rig.app().await;
    fs::create_dir(rig.data.join("covers")).unwrap();
    fs::write(rig.data.join("covers/a.jpg"), "saved").unwrap();
    let full = download(&app, "/api/backup?backup_type=full").await.body;
    fs::write(rig.data.join("covers/a.jpg"), "current").unwrap();
    rig.add_category("later");

    // 检查过空间之后才写满：依次只剩 0、256 KiB……，停在恢复的不同步骤。
    let mut refused = 0;
    for free in 0.. {
        let (storaged, data) = (rig.storaged.clone(), rig.data.clone());
        rig.world.storaged().on("admin.restore", move |args| {
            tokio::task::block_in_place(|| {
                let filler = fill(&data);
                let file = fs::File::options().write(true).open(&filler).unwrap();
                let length = file.metadata().unwrap().len();
                file.set_len(length - (free * 256 * 1024)).unwrap();
                let answer = storaged.command("backup", "admin.restore", args);
                fs::remove_file(filler).unwrap();
                answer.map_err(|(status, answer)| {
                    (status, answer["code"].as_str().unwrap().to_owned())
                })
            })
        });
        let reply = app.send(upload("a.tar.gz", &full)).await;
        let cover = fs::read_to_string(rig.data.join("covers/a.jpg")).unwrap();
        let categories = count(&rig.database(), "categories");
        rig.assert_no_leftovers();
        assert_eq!(rig.movies(), 24);
        if reply.status == 200 {
            assert_eq!((cover.as_str(), categories), ("saved", 0));
            break;
        }
        assert_eq!(reply.status, 507, "{}", reply.text());
        // 替身只转发错误码，说明是它自己的一句；这里看的是说明原样返回。
        assert_eq!(detail(&reply), "preset by the test");
        assert_eq!((cover.as_str(), categories), ("current", 1), "{free}");
        refused += 1;
    }
    assert!(refused >= 3, "only {refused} attempts ran out of space");
}

#[test]
fn the_noise_does_not_compress() {
    let mut compressed = Vec::new();
    flate2::read::GzEncoder::new(&noise(1 << 16)[..], flate2::Compression::fast())
        .read_to_end(&mut compressed)
        .unwrap();
    assert!(compressed.len() > 1 << 16);
}
