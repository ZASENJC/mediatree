//! 已批准的差异改后的行为，编号见 `docs/rust-refactor/09-diff-registry.md`。

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use mt_net::{NetError, Proxy, Unanswered};
use serde_json::json;
use support::{answer, cases, detail, file, golden, listing, perform, text, Member, Package, Rig};
use tar::EntryType;

fn cut() -> NetError {
    NetError::Upstream("connection reset".to_owned())
}

// DIFF-053：上游不可达是 502，没有可安装的版本是 409，只有内部错误才是 500。
#[tokio::test(flavor = "multi_thread")]
async fn each_kind_of_failure_has_its_own_status() {
    // 断网。
    let rig = Rig::new("1.0.00").await;
    let app = rig.app().await;
    let reply = perform(&app, "1.1.02").await;
    assert_eq!(reply.status, 502);
    assert!(
        detail(&reply).contains("请检查网络后重试"),
        "{}",
        detail(&reply)
    );
    // GitHub 限流或故障。
    for status in [403, 429, 500, 503] {
        rig.site.intercept(move |_| Some(answer(status, "{}")));
        assert_eq!(perform(&app, "1.1.02").await.status, 502, "{status}");
    }
    rig.site.restore();

    // 没有这个版本。
    rig.site.publish(&Package::new("1.1.02"));
    let reply = perform(&app, "9.9.99").await;
    assert_eq!(reply.status, 409);
    assert_eq!(detail(&reply), "未找到版本 9.9.99 的 release。");
    // 有版本但要换镜像。
    let image_only = Package::new("1.1.03").manifest(json!({ "requires_image_update": true }));
    rig.site.publish(&image_only);
    assert_eq!(perform(&app, "1.1.03").await.status, 409);

    // 清单或应用包下载不了。
    for broken in [".manifest.json", ".tar.gz", ".sig"] {
        rig.site
            .intercept(move |hop| hop.url.path().ends_with(broken).then(|| Err(cut())));
        let reply = perform(&app, "1.1.02").await;
        assert_eq!(reply.status, 502, "{broken}: {}", reply.text());
        assert!(!detail(&reply).is_empty());
    }
    rig.site.restore();

    // 下载到的内容不对属于内部错误。
    let sha256 = format!("archives/{}/sha256", support::PLATFORM);
    let rig = Rig::new("1.0.00").await;
    rig.site
        .publish(&Package::new("1.1.04").manifest(json!({ sha256: "0".repeat(64) })));
    let reply = perform(&rig.app().await, "1.1.04").await;
    assert_eq!(
        (reply.status.as_u16(), detail(&reply).as_str()),
        (500, "应用包 sha256 校验失败。")
    );
}

// DIFF-123：连不上上游时说明原因，否则空的版本列表看起来像“已是最新版本”。
#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_upstream_is_explained() {
    let rig = Rig::new("1.0.00").await;
    let app = rig.app().await;
    let check = "/api/update/check?include_registry_sync=1";
    let host = |why| NetError::Unanswered {
        host: "api.github.com".to_owned(),
        why,
        proxy: Proxy::Used,
    };
    for (failure, message) in [
        (Err(NetError::Timeout), "连接 GitHub 超时"),
        (Err(host(Unanswered::Late)), "连接 GitHub 超时"),
        (
            Err(host(Unanswered::Unconnected)),
            "连接不上 GitHub，请检查网络连接和代理设置",
        ),
        (
            answer(403, "{}"),
            "GitHub 返回 403，请求过于频繁，请稍后再试",
        ),
        (answer(500, "{}"), "GitHub 返回 500"),
        (answer(200, "<html>"), "GitHub 没有正常回答"),
        (Err(cut()), "GitHub 没有正常回答"),
    ] {
        rig.site.intercept(move |_| Some(failure.clone()));
        let reply = app.get(check).await;
        assert_eq!(reply.status, 200);
        let body = reply.json();
        assert_eq!(body["error"], message);
        assert_eq!(body["versions"], json!([]));
        assert_eq!(body["has_update"], false);
    }

    // 有版本列表，只有 DockerHub 连不上。
    rig.site.publish(&Package::new("1.1.02"));
    rig.site.intercept(|hop| {
        let is_docker = hop.url.as_str().contains("docker");
        is_docker.then(|| answer(429, "{}"))
    });
    let body = app.get(check).await.json();
    assert_eq!(
        body["error"],
        "DockerHub 返回 429，请求过于频繁，请稍后再试"
    );
    assert_eq!(body["versions"][0]["version"], "1.1.02");
    assert_eq!(body["dockerhub_latest"]["status"], "unknown");

    // 没有失败，也没有问 DockerHub 时，不出现这个字段。
    let body = app.get("/api/update/check").await.json();
    assert_eq!(body["has_update"], true);
    assert!(body.get("error").is_none(), "{body}");
}

fn link(name: &str, kind: EntryType, target: &str) -> Member {
    Member {
        link: Some((kind, target.to_owned())),
        ..file(name, "")
    }
}

// DIFF-055：链接不能把内容带出解包目录。Python 会写到 `escape/escaped.txt`。
#[tokio::test(flavor = "multi_thread")]
async fn links_cannot_carry_files_out_of_the_package() {
    let recorded = golden("app_package.fs_flow.json");
    let escaped = |case: &&serde_json::Value| case["wrote_outside_target"] == true;
    let python: Vec<_> = cases(&recorded["safe_extract_tar"])
        .filter(escaped)
        .collect();
    assert_eq!(python.len(), 1);
    assert_eq!(python[0]["case"], "symlink_parent_escape");

    let victim = "../../escape";
    for (name, members) in [
        (
            "symlink_parent_escape",
            vec![
                link("link", EntryType::Symlink, victim),
                file("link/escaped.txt", "x"),
            ],
        ),
        (
            "absolute_symlink",
            vec![
                link("link", EntryType::Symlink, "/tmp"),
                file("link/escaped.txt", "x"),
            ],
        ),
        (
            "hard_link",
            vec![
                link("link", EntryType::Link, "../../escape/kept"),
                file("link", "x"),
            ],
        ),
        (
            "link_over_a_program",
            vec![link("bin/mt-gateway", EntryType::Symlink, "/bin/sh")],
        ),
        ("device", vec![link("null", EntryType::Char, "")]),
        ("parent_escape", vec![file("../../escape/escaped.txt", "x")]),
        ("absolute_path", vec![file("/abs.txt", "x")]),
    ] {
        let mut rig = Rig::new("1.0.00").await;
        rig.run_package("1.1.01");
        let outside = rig.environment.data.join("escape");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("kept"), "kept").unwrap();
        let mut package = Package::new("1.1.02");
        package.members.extend(members);
        rig.site.publish(&package);
        let reply = perform(&rig.app().await, "1.1.02").await;

        assert_eq!(reply.status, 500, "{name}");
        assert!(
            detail(&reply).starts_with("Archive member "),
            "{name}: {}",
            detail(&reply)
        );
        assert_eq!(listing(&outside), ["kept"], "{name}");
        assert_eq!(
            std::fs::read_to_string(outside.join("kept")).unwrap(),
            "kept"
        );
        assert_eq!(rig.pointer("current"), "1.1.01");
        assert_eq!(listing(&rig.releases()), ["1.1.01", "current"], "{name}");
    }
}

// DIFF-056：`08`、`09` 按十进制比较。入口脚本当成八进制，比较报错后会选错版本。
#[tokio::test(flavor = "multi_thread")]
async fn the_versions_08_and_09_are_ordinary_versions() {
    for (image, package, newer, effective) in [
        ("1.0.07", "1.0.08", "1.0.09", "1.0.08"),
        ("1.0.09", "1.0.08", "1.0.10", "1.0.09"),
        ("1.0.08", "1.0.10", "1.1.08", "1.0.10"),
    ] {
        let mut rig = Rig::new(image).await;
        rig.run_package(package);
        for version in [image, package, newer] {
            rig.site.publish(&Package::new(version));
        }
        let app = rig.app().await;
        let check = app.get("/api/update/check").await.json();
        assert_eq!(check["current_version"], effective);
        assert_eq!(
            check["overlay_is_outdated"],
            effective != package,
            "{image} {package}"
        );
        assert_eq!(check["has_update"], true);
        assert_eq!(check["versions"][0]["version"], newer);

        assert_eq!(perform(&app, newer).await.status, 200);
        drop(app);
        rig.boot();
        let app = rig.app().await;
        assert_eq!(
            app.get("/api/update/status").await.json()["status"],
            "success"
        );
        let check = app.get("/api/update/check").await.json();
        assert_eq!(check["current_version"], newer);
        assert_eq!(check["has_update"], false);
    }
}

// DIFF-057：B 档装应用包并重启，C 档换镜像。首个 Rust 版本不提供 A 档热替换（ROADMAP R-2）。
#[tokio::test(flavor = "multi_thread")]
async fn a_version_is_offered_in_the_tier_it_needs() {
    let rig = Rig::new("1.0.00").await;
    let restarts_only = Package::new("1.1.01");
    let needs_image = Package::new("1.2.00")
        .manifest(json!({ "requires_image_update": true, "reason": "换了系统库。" }));
    rig.site.publish(&restarts_only);
    rig.site.publish(&needs_image);
    // 之后的版本都要先跨过 1.2.00 的镜像。
    rig.site.publish(&Package::new("1.2.01"));
    let app = rig.app().await;
    let check = app.get("/api/update/check").await.json();
    let tiers: Vec<_> = cases(&check["versions"])
        .map(|entry| {
            let entry = |key: &str| text(&entry[key]).to_owned();
            (
                entry("version"),
                entry("update_type"),
                entry("required_image_version"),
            )
        })
        .collect();
    let tier = |version: &str, tier: &str, image: &str| {
        (version.to_owned(), tier.to_owned(), image.to_owned())
    };
    assert_eq!(
        tiers,
        [
            tier("1.2.01", "docker-image-required", "1.2.00"),
            tier("1.2.00", "docker-image-required", ""),
            tier("1.1.01", "app-package", ""),
        ]
    );

    for version in ["1.2.01", "1.2.00"] {
        let reply = perform(&app, version).await;
        assert_eq!(reply.status, 409, "{version}");
        assert!(detail(&reply).contains("换了系统库。"));
    }
    assert!(listing(&rig.releases()).is_empty());
    assert_eq!(rig.restarts(), 0);

    let reply = perform(&app, "1.1.01").await;
    assert_eq!(reply.json()["update_type"], "app-package");
    sdk::testkit::eventually("a restart", || rig.restarts() == 1).await;
}

/// 换了镜像内置版本之后，被它挡住的应用包就能装了。
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_image_unlocks_the_packages_behind_it() {
    let rig = Rig::new("1.2.00").await;
    rig.site
        .publish(&Package::new("1.2.00").manifest(json!({ "requires_image_update": true })));
    rig.site.publish(&Package::new("1.2.01"));
    assert_eq!(perform(&rig.app().await, "1.2.01").await.status, 200);
}

/// DockerHub 只在要求时才查询，查不到时照常返回版本列表。
#[tokio::test(flavor = "multi_thread")]
async fn the_registry_is_asked_only_on_request() {
    let rig = Rig::new("1.0.00").await;
    rig.site.publish(&Package::new("1.1.01"));
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    rig.site.intercept(move |hop| {
        let host = hop.url.host_str().unwrap_or_default();
        host.contains("docker").then(|| {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(cut())
        })
    });
    let app = rig.app().await;
    let check = app.get("/api/update/check").await.json();
    assert!(check["dockerhub_latest"].is_null());
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    let reply = app.get("/api/update/check?include_registry_sync=1").await;
    assert!(asked.load(Ordering::SeqCst) > 0);
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["versions"][0]["version"], "1.1.01");
}

/// DIFF-142：镜像比应用包新时 host 只会运行镜像。Python 照样报告安装或回滚成功。
#[tokio::test(flavor = "multi_thread")]
async fn diff_142_a_package_older_than_the_image_is_refused() {
    let rig = Rig::new("1.3.00").await;
    rig.site.publish(&Package::new("1.2.00"));
    rig.site.publish(&Package::new("1.3.01"));
    for version in ["1.2.00", "1.3.00"] {
        Package::new(version).unpack(&rig.releases().join(version));
    }
    rig.point("previous", "1.2.00");
    let app = rig.app().await;
    let before = listing(&rig.releases());
    let explained = "1.2.00 比镜像内置的 1.3.00 旧，换过去之后运行的仍是 1.3.00。\
         要使用 1.2.00，请把 Docker 镜像换成 1.2.00 或更早的版本。";
    let refused = [
        perform(&app, "1.2.00").await,
        app.post("/api/update/rollback", json!({})).await,
    ];
    for reply in refused {
        assert_eq!(reply.status, 400);
        assert_eq!(detail(&reply), explained);
    }
    let status = app.get("/api/update/status").await.json();
    assert_eq!(status["can_rollback"], false);
    assert_eq!(status["rollback_version"], "");
    // 页面照着显示这两处的原因。
    assert_eq!(status["rollback_note"], explained);
    let check = app.get("/api/update/check").await.json();
    let entry = |version: &str| {
        let mut entries = check["versions"].as_array().unwrap().iter();
        entries.find(|it| it["version"] == version).unwrap().clone()
    };
    let (old, new) = (entry("1.2.00"), entry("1.3.01"));
    assert_eq!(old["reason"], explained);
    assert_eq!(old["requires_image_update"], true);
    assert_eq!(new["requires_image_update"], false);
    assert_eq!(rig.restarts(), 0);
    assert_eq!(rig.pointer("current"), "");
    assert_eq!(listing(&rig.releases()), before);

    // 比镜像新的不受影响。
    Package::new("1.3.02").unpack(&rig.releases().join("1.3.02"));
    rig.point("previous", "1.3.02");
    let status = app.get("/api/update/status").await.json();
    assert_eq!(status["rollback_version"], "1.3.02");
    assert_eq!(status.get("rollback_note"), None);
    assert_eq!(perform(&app, "1.3.01").await.status, 200);
    assert_eq!(rig.pointer("current"), "1.3.01");
}

/// DIFF-128：旧的 Python 应用包在这个镜像里启动不了，Python 会照样切换过去。
#[tokio::test(flavor = "multi_thread")]
async fn diff_128_a_python_package_is_no_rollback_target() {
    let python = || {
        let package = Package::new("1.1.01").without("bin/mt-host");
        package.with(file("app/main.py", "app = None\n"))
    };
    let bare = python().without("manifest.json");
    for previous in [python(), bare.with(file("manifest.json", "{}"))] {
        let mut rig = Rig::new("1.0.00").await;
        rig.run_package("1.1.02");
        previous.unpack(&rig.releases().join("1.1.01"));
        rig.point("previous", "1.1.01");
        let app = rig.app().await;
        let status = app.get("/api/update/status").await.json();
        assert_eq!(status["can_rollback"], false);
        assert_eq!(status["rollback_version"], "");
        let reply = app.post("/api/update/rollback", json!({})).await;
        assert_eq!(reply.status, 400);
        assert_eq!(detail(&reply), "没有可回滚的上一版本。");
        assert_eq!(rig.pointer("current"), "1.1.02");
        assert_eq!(rig.pointer("previous"), "1.1.01");
        assert_eq!(rig.restarts(), 0);
    }
}
