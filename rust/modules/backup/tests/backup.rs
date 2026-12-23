//! `GET /api/backup` 与金标 `backup_matrix.json`。

mod support;

use std::fs;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt as _;
use sdk::testkit::eventually;
use serde_json::Value;
use support::{count, download, golden, members, Rig};

fn case(name: &str) -> Value {
    let cases = golden("backup_matrix.json");
    let found = cases
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["case"] == name);
    found.unwrap().clone()
}

/// 把文件名里的时间换成金标里的占位符。
fn normalised(disposition: &str) -> String {
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let mut parts: Vec<String> = disposition.split('_').map(str::to_owned).collect();
    let last = parts.len() - 1;
    let (time, rest) = parts[last].split_at(6);
    assert!(digits(time) && digits(&parts[last - 1]) && parts[last - 1].len() == 8);
    let rest = rest.to_owned();
    parts.truncate(last - 1);
    format!("{}_${{TS}}{rest}", parts.join("_"))
}

fn assert_headers(reply: &sdk::testkit::Reply, expected: &Value) {
    let header = |name: &str| reply.headers[name].to_str().unwrap().to_owned();
    assert_eq!(reply.status, expected["status"].as_u64().unwrap() as u16);
    assert_eq!(
        header("content-type"),
        expected["content_type"].as_str().unwrap()
    );
    assert_eq!(
        normalised(&header("content-disposition")),
        expected["content_disposition"].as_str().unwrap()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_core_backup_contains_uncheckpointed_writes() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    rig.add_category("b10wal");
    let reply = download(&app, "/api/backup").await;
    let expected = case("backup.core.with_uncheckpointed_wal");
    assert_headers(&reply, &expected["response"]);
    assert_eq!(
        reply.headers["content-length"].to_str().unwrap(),
        reply.body.len().to_string()
    );

    let copy = rig.world.dir().join("copy.db");
    fs::write(&copy, &reply.body).unwrap();
    assert_eq!(count(&copy, "movies"), 24);
    assert_eq!(count(&copy, "categories"), 1);
}

/// DIFF-139：Python 每次下载核心备份都在服务器上留一份，从不清理。
#[tokio::test(flavor = "multi_thread")]
async fn diff_139_a_downloaded_core_backup_leaves_nothing_on_the_server() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    for _ in 0..3 {
        assert_eq!(download(&app, "/api/backup").await.status, 200);
    }
    let files = || fs::read_dir(rig.backups()).unwrap().count();
    assert_eq!(files(), 0);

    // 只读了开头就断开。
    let mut process = rig.world.spawn(env!("CARGO_BIN_EXE_mod-backup"), 1);
    process.wait_ready().await;
    rig.add_category(&"x".repeat(8 << 20));
    let half = async || {
        let request = Request::get("/api/backup").header("x-mt-auth", "download");
        let request = request.body(Body::empty()).unwrap();
        let mut body = process.client().send(request).await.unwrap().into_body();
        assert!(body.frame().await.unwrap().is_ok());
        body
    };
    let body = half().await;
    assert_eq!(files(), 1);
    drop(body);
    eventually("the unfinished download is removed", || files() == 0).await;

    // 传到一半进程被杀，下次启动时清掉。
    let _body = half().await;
    process.kill();
    assert_eq!(files(), 1);
    let _app = rig.app().await;
    assert_eq!(files(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_backup_has_the_python_layout_and_the_latest_writes() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    fs::create_dir_all(rig.data.join("stills")).unwrap();
    rig.add_category("b10wal");
    let reply = download(&app, "/api/backup?backup_type=full").await;
    let expected = case("backup.full.with_uncheckpointed_wal");
    assert_headers(&reply, &expected["response"]);
    let names: Vec<_> = members(&reply.body)
        .into_iter()
        .map(|(name, directory, _)| (name, if directory { "dir" } else { "file" }.to_owned()))
        .collect();
    let golden: Vec<_> = expected["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| {
            let text = |key: &str| member[key].as_str().unwrap().to_owned();
            (text("name"), text("type"))
        })
        .collect();
    assert_eq!(names, golden);
    rig.assert_no_leftovers();

    // DIFF-002：Python 的完整备份丢掉了 `-wal` 里的这一行。
    let restored = rig.world.dir().join("unpacked");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(&reply.body[..]));
    archive.unpack(&restored).unwrap();
    assert_eq!(count(&restored.join("browser.db"), "categories"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_backup_packs_artwork_but_neither_links_nor_settings() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let long = format!("{}.jpg", "封".repeat(80));
    for (path, content) in [
        ("covers/ab/1.jpg", "one"),
        (&format!("covers/ab/{long}"), "long"),
        ("stills/continue/2.jpg", "two"),
        ("config.json", "secret"),
        ("fonts/a.ttf", "font"),
    ] {
        let path = rig.data.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    std::os::unix::fs::symlink("/etc/hostname", rig.data.join("covers/link.jpg")).unwrap();
    let reply = download(&app, "/api/backup?backup_type=full").await;
    let names: Vec<_> = members(&reply.body)
        .into_iter()
        .map(|member| member.0)
        .collect();
    assert_eq!(
        names,
        [
            "browser.db",
            "covers",
            "covers/ab",
            "covers/ab/1.jpg",
            &format!("covers/ab/{long}"),
            "stills",
            "stills/continue",
            "stills/continue/2.jpg",
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_database_is_404_before_anything_is_created() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    rig.storaged.kill();
    fs::remove_file(rig.database()).unwrap();
    let reply = download(&app, "/api/backup").await;
    assert_eq!(reply.status, 404);
    assert_eq!(reply.text(), r#"{"detail":"Database not found"}"#);
    assert!(!rig.backups().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unavailable_storage_service_leaves_no_partial_backup() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    rig.world.storaged().set_down(true);
    for uri in ["/api/backup", "/api/backup?backup_type=full"] {
        assert_eq!(download(&app, uri).await.status, 503);
    }
    rig.world.storaged().set_down(false);
    rig.world.storaged().reject("admin.snapshot", 500, "io");
    assert_eq!(download(&app, "/api/backup").await.status, 500);
    assert_eq!(fs::read_dir(rig.backups()).unwrap().count(), 0);
}
