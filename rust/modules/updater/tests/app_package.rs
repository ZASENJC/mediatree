//! 应用包的安装、回滚与重启后的核对，对照 `app_package.fs_flow.json` 与 `updater.status_contract.json`。

mod support;

use std::fs;

use sdk::testkit::eventually;
use serde_json::{json, Value};
use support::{cases, detail, file, golden, listing, perform, text, Package, Rig, Signer};

const TARGET: &str = "1.1.02";

/// 按金标里的 `current` / `previous` 摆好已安装的版本。
async fn prepared(case: &Value) -> Rig {
    let mut rig = Rig::new("1.0.00").await;
    for (name, version) in ["previous", "current"].map(|name| (name, text(&case[name]))) {
        if !version.is_empty() {
            Package::new(version).unpack(&rig.releases().join(version));
            rig.point(name, version);
        }
    }
    if case["current_source"] == "app-package" {
        rig.run_package(text(&case["current"]));
    }
    rig
}

#[tokio::test(flavor = "multi_thread")]
async fn installing_a_package_matches_python() {
    let recorded = golden("app_package.fs_flow.json");
    for case in cases(&recorded["install_flow"]) {
        let name = text(&case["case"]);
        let rig = prepared(case).await;
        let package = Package::new(TARGET);
        let (package, error) = match name {
            "sha256_mismatch" => (
                package.manifest(json!({ (format!("archives/{}/sha256", support::PLATFORM)): "0".repeat(64) })),
                text(&case["result"]["error"]),
            ),
            // 应用包的内容换了（05 §7），提示也跟着换。
            "invalid_structure" => (
                package.without("bin/mt-host"),
                "应用包结构无效，缺少 bin/mt-host、frontend/dist/index.html、VERSION 或适用的 manifest.json。",
            ),
            "version_mismatch" => (
                package.with(file("VERSION", "1.1.99\n")),
                text(&case["result"]["error"]),
            ),
            "extract_escapes" => (
                package.with(file("../evil", "x")),
                text(&case["result"]["error"]),
            ),
            _ => (package, ""),
        };
        rig.site.publish(&package);
        let app = rig.app().await;
        let reply = perform(&app, TARGET).await;

        let status = rig.status();
        if error.is_empty() {
            assert_eq!(reply.status, 200, "{name}: {}", reply.text());
            assert_eq!(reply.json(), case["result"], "{name}");
            assert_eq!(status["status"], "restarting");
            assert_eq!(status["message"], "更新成功，正在重启服务...");
            eventually("the host is asked to restart", || rig.restarts() == 1).await;
        } else {
            assert_eq!(
                (reply.status.as_u16(), detail(&reply).as_str()),
                (500, error),
                "{name}"
            );
            assert_eq!(status["status"], "error");
            assert_eq!(status["message"], error);
            for key in [
                "version",
                "downloaded",
                "total",
                "update_type",
                "can_rollback",
            ] {
                assert_eq!(status[key], case["status"][key], "{name} {key}");
            }
            assert_eq!(rig.restarts(), 0);
        }
        assert_eq!(
            rig.pointer("current"),
            text(&case["current_pointer"]),
            "{name}"
        );
        assert_eq!(
            rig.pointer("previous"),
            text(&case["previous_pointer"]),
            "{name}"
        );
        assert_eq!(
            json!(listing(&rig.releases())),
            case["release_dirs"],
            "{name}"
        );
        assert_eq!(json!(listing(&rig.updates())), case["archives"], "{name}");
        rig.assert_startable();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn programs_stay_executable() {
    use std::os::unix::fs::PermissionsExt as _;
    let rig = Rig::new("1.0.00").await;
    rig.site.publish(&Package::new(TARGET));
    assert_eq!(perform(&rig.app().await, TARGET).await.status, 200);
    let program = rig.releases().join(TARGET).join("bin/mt-host");
    let mode = fs::metadata(program).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
}

/// DIFF-126：Python 的说明相同，状态码是 500。
#[tokio::test(flavor = "multi_thread")]
async fn diff_126_an_invalid_version_is_a_bad_request() {
    let recorded = golden("app_package.fs_flow.json");
    let rig = Rig::new("1.0.00").await;
    let app = rig.app().await;
    for case in cases(&recorded["perform_forbidden_versions"]) {
        let version = text(&case["version"]);
        let reply = perform(&app, version).await;
        let expected = if version.is_empty() {
            "version required"
        } else {
            text(&case["message"])
        };
        assert_eq!(
            (reply.status.as_u16(), detail(&reply).as_str()),
            (400, expected)
        );
    }
    assert!(rig.site.requests.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn versions_that_cannot_be_installed_are_refused_before_downloading() {
    let recorded = golden("app_package.fs_flow.json");
    let needs_image = text(&recorded["perform_prechecks"][1]["result"]["error"]).to_owned();
    let base_api = text(&recorded["perform_prechecks"][2]["result"]["error"]).to_owned();
    for (version, manifest, reason) in [
        (
            "1.1.02",
            json!({ "requires_image_update": true }),
            needs_image,
        ),
        (
            "1.1.03",
            json!({ "requires_image_update": true, "reason": "换了系统库。" }),
            "换了系统库。".to_owned(),
        ),
        ("1.1.04", json!({ "base_api": 3 }), base_api),
        (
            "1.1.05",
            json!({ (format!("archives/{}/archive", support::PLATFORM)): "other.tar.gz" }),
            "release 中缺少应用包 tar.gz，请使用完整镜像更新。".to_owned(),
        ),
    ] {
        let rig = Rig::new("1.0.00").await;
        rig.site.publish(&Package::new(version).manifest(manifest));
        let reply = perform(&rig.app().await, version).await;
        assert_eq!(
            (reply.status.as_u16(), detail(&reply)),
            (409, reason),
            "{version}"
        );
        assert!(listing(&rig.releases()).is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rolling_back_matches_python() {
    let recorded = golden("app_package.fs_flow.json");
    let previous = [
        ("previous_package", "1.1.00"),
        ("previous_is_base", "__base__"),
        ("previous_missing", ""),
        ("previous_invalid_dir", "1.1.09"),
    ];
    // 其余的情形见 `diff_127_the_running_version_is_no_rollback_target`。
    for (case, (name, pointer)) in cases(&recorded["rollback_cases"]).zip(previous) {
        assert_eq!(case["case"], name);
        let mut rig = Rig::new("1.0.00").await;
        rig.run_package("1.1.01");
        if name == "previous_package" {
            Package::new(pointer).unpack(&rig.releases().join(pointer));
        }
        if !pointer.is_empty() {
            rig.point("previous", pointer);
        }
        let reply = rig
            .app()
            .await
            .post("/api/update/rollback", json!({}))
            .await;
        let result = &case["result"];
        if result["ok"] == true {
            assert_eq!(reply.json(), *result, "{name}");
            let requested = &case["restart_requested"][0];
            let status = rig.status();
            assert_eq!(status["status"], "restarting");
            for key in ["message", "version", "update_type"] {
                assert_eq!(status[key], requested[key], "{name}");
            }
            assert_eq!(status["rollback_version"], case["rollback_version"]);
            eventually("the host is asked to restart", || rig.restarts() == 1).await;
        } else {
            assert_eq!(reply.status, 400);
            assert_eq!(detail(&reply), text(&result["error"]));
            assert_eq!(rig.restarts(), 0);
        }
        assert_eq!(
            rig.pointer("current"),
            text(&case["current_pointer"]),
            "{name}"
        );
        assert_eq!(
            rig.pointer("previous"),
            text(&case["previous_pointer"]),
            "{name}"
        );
        rig.assert_startable();
    }
}

/// DIFF-127：离开镜像版本时 `previous` 记下镜像，因此能来回切换。Python 只在 `current` 为空时
/// 这样装新包，换回应用包时则不改 `previous`。金标没有从镜像版本出发的回滚。
#[tokio::test(flavor = "multi_thread")]
async fn diff_127_the_image_and_a_package_can_be_swapped_repeatedly() {
    let mut rig = Rig::new("1.0.00").await;
    rig.run_package("1.1.01");
    rig.point("previous", "__base__");
    for (current, previous, offered) in [
        ("", "1.1.01", "1.1.01"),
        ("1.1.01", "__base__", "1.0.00"),
        ("", "1.1.01", "1.1.01"),
        ("1.1.01", "__base__", "1.0.00"),
    ] {
        let app = rig.app().await;
        let reply = app.post("/api/update/rollback", json!({})).await;
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(rig.pointer("current"), current);
        assert_eq!(rig.pointer("previous"), previous);
        drop(app);
        rig.boot();
        let status = rig.app().await.get("/api/update/status").await.json();
        assert_eq!(status["status"], "success");
        assert_eq!(status["rollback_version"], offered);
    }
}

/// DIFF-127：换到正在运行的版本什么也不会变，Python 照样报告成功并重启。
#[tokio::test(flavor = "multi_thread")]
async fn diff_127_the_running_version_is_no_rollback_target() {
    // 金标 `previous_equals_current`；以及 host 放弃新版本、退回镜像之后留下的 `previous`。
    for (package, previous) in [("1.1.01", "1.1.01"), ("", "__base__")] {
        let mut rig = Rig::new("1.0.00").await;
        if !package.is_empty() {
            rig.run_package(package);
        }
        rig.point("previous", previous);
        let app = rig.app().await;
        let status = app.get("/api/update/status").await.json();
        assert_eq!(status["can_rollback"], false);
        assert_eq!(status["rollback_version"], "");
        let reply = app.post("/api/update/rollback", json!({})).await;
        assert_eq!(reply.status, 400);
        assert_eq!(detail(&reply), "没有可回滚的上一版本。");
        assert_eq!(rig.pointer("current"), package);
        assert_eq!(rig.restarts(), 0);
    }
}

/// DIFF-127：重启后运行的不是所选版本，就一直报告失败。Python 读状态时只看当前版本是否不低于
/// 所选版本，选的是旧版本时，失败一读就变成“更新已完成”。
#[tokio::test(flavor = "multi_thread")]
async fn diff_127_a_switch_without_effect_stays_a_failure() {
    for (previous, chosen) in [("1.1.01", "1.1.01"), ("__base__", "1.0.00")] {
        let mut rig = Rig::new("1.0.00").await;
        Package::new("1.1.01").unpack(&rig.releases().join("1.1.01"));
        rig.run_package(TARGET);
        rig.point("previous", previous);
        let reply = rig
            .app()
            .await
            .post("/api/update/rollback", json!({}))
            .await;
        assert_eq!(reply.status, 200);
        // 重启两次，运行的都还是原来的版本。
        for _ in 0..2 {
            let app = rig.app().await;
            for _ in 0..2 {
                let status = app.get("/api/update/status").await.json();
                assert_eq!(status["status"], "error", "{status}");
                assert_eq!(status["version"], chosen);
                let message = text(&status["message"]);
                assert!(message.contains(chosen) && message.contains(TARGET));
                assert_eq!(status.as_object().unwrap().len(), 10, "{status}");
            }
        }
        // 后来真的换过去了。
        rig.boot();
        let status = rig.app().await.get("/api/update/status").await.json();
        assert_eq!(status["status"], "success", "{status}");
        assert_eq!(status["version"], chosen);
    }
}

/// DIFF-127：同一条规则让“旧版本没有装成”也显示为成功。
#[tokio::test(flavor = "multi_thread")]
async fn diff_127_an_older_version_that_was_not_installed_stays_a_failure() {
    let mut rig = Rig::new("1.0.00").await;
    rig.run_package(TARGET);
    let hash = format!("archives/{}/sha256", support::PLATFORM);
    let damaged = Package::new("1.1.01").manifest(json!({ (hash): "0".repeat(64) }));
    rig.site.publish(&damaged);
    let app = rig.app().await;
    assert_eq!(perform(&app, "1.1.01").await.status, 500);
    let status = app.get("/api/update/status").await.json();
    assert_eq!(status["status"], "error", "{status}");
    assert_eq!(status["message"], "应用包 sha256 校验失败。");

    // 用户后来自己换了更新的镜像，这次失败就不用再提了。
    Package::new("1.2.00").unpack(&rig.environment.locations.base);
    let status = rig.app().await.get("/api/update/status").await.json();
    assert_eq!(status["status"], "success", "{status}");
    assert_eq!(status["version"], "1.2.00");
}

/// DIFF-127：Python 会记下留在 `current` 或 `previous` 里、并没有在运行的应用包。
#[tokio::test(flavor = "multi_thread")]
async fn diff_127_a_package_installed_from_the_image_leads_back_to_it() {
    for pointer in ["current", "previous"] {
        // 镜像比留下的应用包新，所以运行的是镜像。
        let rig = Rig::new("1.1.00").await;
        Package::new("1.0.09").unpack(&rig.releases().join("1.0.09"));
        rig.point(pointer, "1.0.09");
        rig.site.publish(&Package::new(TARGET));
        assert_eq!(perform(&rig.app().await, TARGET).await.status, 200);
        assert_eq!(rig.pointer("current"), TARGET);
        assert_eq!(rig.pointer("previous"), "__base__", "{pointer}");
        assert_eq!(rig.status()["rollback_version"], "1.1.00");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_is_confirmed_like_python() {
    let recorded = golden("updater.status_contract.json");
    for case in cases(&recorded["mark_update_success_after_restart"]) {
        let name = text(&case["case"]);
        let version = |key: &str| case[key].as_str().unwrap_or("1.1.01").to_owned();
        let (runtime, effective) = (version("runtime"), version("effective"));
        // 有效版本取镜像与应用包中较新的，所以镜像版本就是它。
        let mut rig = Rig::new(&effective).await;
        if runtime != effective {
            rig.run_package(&runtime);
        }
        let mut before = case["status"].clone();
        if let Some(target) = case["target"].as_str() {
            before["status"] = json!("restarting");
            before["version"] = json!(target);
        }
        fs::write(rig.updates().join("status.json"), before.to_string()).unwrap();
        let app = rig.app().await;
        let mut status = rig.status();
        if case["target"].is_string() {
            assert!(status["updated_at"].as_u64().unwrap() > 1_700_000_000);
            status["updated_at"] = case["status"]["updated_at"].clone();
        }
        // 金标没有摆放应用包，不涉及回滚。
        for key in ["can_rollback", "rollback_version"] {
            if case["status"][key].is_null() {
                continue;
            }
            assert_eq!(status[key], case["status"][key], "{name}");
        }
        assert_eq!(status, case["status"], "{name}");
        drop(app);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_is_read_like_python() {
    let recorded = golden("updater.status_contract.json");
    for case in cases(&recorded["get_update_status"]) {
        let name = text(&case["case"]);
        let rig = Rig::new("1.0.04").await;
        let app = rig.app().await;
        match &case["input"] {
            Value::Null => {}
            Value::String(_) => fs::write(rig.updates().join("status.json"), "{").unwrap(),
            input => fs::write(rig.updates().join("status.json"), input.to_string()).unwrap(),
        }
        let mut status = app.get("/api/update/status").await.json();
        if !case["status"]["updated_at"].is_null() {
            assert!(
                status["updated_at"].as_u64().unwrap() > 1_700_000_000,
                "{name}"
            );
            status["updated_at"] = case["status"]["updated_at"].clone();
        }
        assert_eq!(status, case["status"], "{name}");
    }
}

/// DIFF-146：早就装好的版本后来文件损坏，host 改用别的版本，不论上次更新的是什么都要说清楚。
#[tokio::test(flavor = "multi_thread")]
async fn diff_146_a_damaged_version_is_reported_and_can_be_installed_again() {
    let success = |version: &str, kind: &str| json!({ "status": "success", "version": version, "update_type": kind, "message": "更新已完成。" });
    for before in [
        success(TARGET, "app-package"),
        success("1.0.00", "docker-image"),
        // 后来想换成别的版本，没有成功。
        json!({ "status": "error", "version": "1.1.00", "update_type": "app-package", "message": "x" }),
        Value::Null,
    ] {
        let mut rig = Rig::new("1.0.00").await;
        rig.run_package("1.1.01");
        Package::new(TARGET).unpack(&rig.releases().join(TARGET));
        rig.point(
            "failed",
            &format!("{TARGET}\n程序文件已损坏：modules/scan/bin/mod-scan"),
        );
        rig.point("starting", &format!("{TARGET} 3"));
        if !before.is_null() {
            fs::write(rig.updates().join("status.json"), before.to_string()).unwrap();
        }
        for _ in 0..2 {
            let status = rig.app().await.get("/api/update/status").await.json();
            assert_eq!(status["status"], "error", "{before}");
            assert_eq!(status["version"], TARGET);
            assert_eq!(status["update_type"], "app-package");
            assert_eq!(
                status["message"],
                format!("版本 {TARGET} 的程序文件已损坏：modules/scan/bin/mod-scan。已改用 1.1.01，可以重新安装 {TARGET}。")
            );
        }
        rig.site.publish(&Package::new(TARGET));
        assert_eq!(perform(&rig.app().await, TARGET).await.status, 200);
        for name in ["failed", "starting"] {
            assert!(!rig.releases().join(name).exists(), "{name}");
        }
        rig.boot();
        let status = rig.app().await.get("/api/update/status").await.json();
        assert_eq!(status["status"], "success", "{status}");
        assert_eq!(status["version"], TARGET);
    }
}

/// 用户后来自己换了更新的镜像，以前退回过的版本就不用再提了。
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_image_settles_an_old_failure() {
    let rig = Rig::new("1.2.00").await;
    rig.point("failed", &format!("{TARGET}\n程序文件已损坏：a"));
    let status =
        json!({ "status": "restarting", "version": "1.2.00", "update_type": "docker-image" });
    fs::write(rig.updates().join("status.json"), status.to_string()).unwrap();
    for _ in 0..2 {
        let status = rig.app().await.get("/api/update/status").await.json();
        assert_eq!(status["status"], "success", "{status}");
        assert_eq!(status["version"], "1.2.00");
    }
}

/// 新版本启动后清理旧包；启动的不是新版本时不能报告成功，也不能清理。
#[tokio::test(flavor = "multi_thread")]
async fn old_packages_are_removed_only_after_the_new_one_runs() {
    let mut rig = Rig::new("1.0.00").await;
    Package::new("1.0.05").unpack(&rig.releases().join("1.0.05"));
    rig.run_package("1.1.01");
    rig.site.publish(&Package::new(TARGET));
    let app = rig.app().await;
    assert_eq!(perform(&app, TARGET).await.status, 200);
    drop(app);

    // 仍以旧版本启动。
    let app = rig.app().await;
    let status = rig.status();
    assert_eq!(status["status"], "error");
    assert!(
        text(&status["message"]).contains("运行的是 1.1.01"),
        "{status}"
    );
    assert!(rig.releases().join("1.0.05").exists());
    drop(app);

    assert_eq!(perform(&rig.app().await, TARGET).await.status, 200);
    rig.boot();
    let app = rig.app().await;
    let status = app.get("/api/update/status").await.json();
    assert_eq!(status["status"], "success");
    assert_eq!(status["rollback_version"], "1.1.01");
    let kept = ["1.1.01", TARGET, "current", "previous"];
    assert_eq!(listing(&rig.releases()), kept);
    let check = app.get("/api/update/check").await.json();
    assert_eq!(check["current_version"], TARGET);
    assert_eq!(check["current_source"], "app-package");
    assert_eq!(check["has_update"], false);
}

/// DIFF-138：host 确认新版本能正常工作之前不报告成功，也不清理旧包、不开始别的更新。
#[tokio::test(flavor = "multi_thread")]
async fn diff_138_success_is_reported_when_the_host_is_sure() {
    // 磁盘写满时 host 记不下它的结论。
    for is_recorded in [true, false] {
        is_confirmed(is_recorded).await;
    }
}

async fn is_confirmed(is_recorded: bool) {
    let mut rig = Rig::new("1.0.00").await;
    Package::new("1.0.05").unpack(&rig.releases().join("1.0.05"));
    rig.run_package("1.1.01");
    rig.site.publish(&Package::new(TARGET));
    assert_eq!(perform(&rig.app().await, TARGET).await.status, 200);
    rig.boot();
    // 确认期间可能又重启了一次。
    let mut last = None;
    for attempt in 1..=2 {
        rig.point("starting", &format!("{TARGET} {attempt} 6b0c"));
        let app = rig.app().await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let status = app.get("/api/update/status").await.json();
        assert_eq!(status["status"], "restarting");
        assert_eq!(status["version"], TARGET);
        assert!(text(&status["message"]).contains("正在确认"), "{status}");
        assert_eq!(perform(&app, "1.1.01").await.status, 409);
        assert!(rig.releases().join("1.0.05").exists());
        last = Some(app);
    }
    if is_recorded {
        rig.point("starting", &format!("{TARGET} ok"));
    } else {
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(400);
        let record = fs::File::options()
            .append(true)
            .open(rig.releases().join("starting"));
        record.unwrap().set_modified(long_ago).unwrap();
    }
    eventually("success", || rig.status()["status"] == "success").await;
    assert_eq!(rig.status()["message"], "更新已完成。");
    eventually("the old package is removed", || {
        !rig.releases().join("1.0.05").exists()
    })
    .await;
    drop(last);
}

/// 新版本起不来时 host 会写 `failed` 并改回 `current`，更新器负责告诉用户。
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_was_taken_back_is_reported() {
    let mut rig = Rig::new("1.0.00").await;
    rig.run_package("1.1.01");
    rig.site.publish(&Package::new(TARGET));
    // 第二轮里新版本先报告过成功，之后才被退回。
    for landed in [false, true] {
        let app = rig.app().await;
        assert_eq!(perform(&app, TARGET).await.status, 200);
        for name in ["failed", "starting"] {
            assert!(!rig.releases().join(name).exists(), "{name}");
        }
        assert_eq!(rig.status()["rollback_version"], "1.1.01");
        drop(app);
        if landed {
            rig.boot();
            drop(rig.app().await);
            assert_eq!(rig.status()["status"], "success");
        }
        // host 的格式：第一行是版本，第二行是原因。
        rig.point(
            "failed",
            &format!("{TARGET}\ngateway 反复启动失败：进程退出，状态码 1"),
        );
        rig.point("starting", &format!("{TARGET} 3"));
        rig.point("current", "1.1.01");
        rig.boot();
        let app = rig.app().await;
        let status = app.get("/api/update/status").await.json();
        assert_eq!(status["status"], "error");
        let message = text(&status["message"]);
        assert_eq!(
            message,
            format!("新版本 {TARGET} 启动失败，已自动退回 1.1.01。原因：gateway 反复启动失败：进程退出，状态码 1。可以稍后重试，或等待下一个版本。")
        );
        assert!(rig.releases().join(TARGET).exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_packages_signed_by_a_trusted_key_are_installed() {
    let forged = Signer::new("release-1", 2);
    let unknown = Signer::new("release-9", 1);
    for (signer, message) in [
        (None, "没有签名"),
        (Some(forged), "签名核对失败"),
        (Some(unknown), "未知的签名密钥"),
    ] {
        let rig = Rig::new("1.0.00").await;
        rig.site.publish(&Package::new(TARGET).signed(signer));
        let reply = perform(&rig.app().await, TARGET).await;
        assert_eq!(reply.status, 500);
        assert!(detail(&reply).contains(message), "{}", detail(&reply));
        let requests = rig.site.requests.lock().unwrap().join(" ");
        assert!(!requests.contains(".tar.gz"), "refused before downloading");
        assert_eq!(rig.pointer("current"), "");
    }

    // 签名对应的是另一份清单。
    let rig = Rig::new("1.0.00").await;
    let url = rig.site.publish(&Package::new(TARGET));
    let signature = rig.site.read(&format!("{url}.sig"));
    rig.site
        .publish(&Package::new(TARGET).manifest(json!({ "notes": "changed" })));
    rig.site.put(&format!("{url}.sig"), signature);
    let reply = perform(&rig.app().await, TARGET).await;
    assert!(detail(&reply).contains("签名核对失败"));

    // 旧版本的清单连同有效签名冒充新版本。
    let rig = Rig::new("1.0.00").await;
    rig.site
        .publish(&Package::new(TARGET).manifest(json!({ "version": "1.1.01" })));
    let reply = perform(&rig.app().await, TARGET).await;
    assert_eq!(detail(&reply), "应用包清单的版本不匹配: 1.1.01 != 1.1.02");

    // 镜像里没有公钥时照常安装；公钥损坏时必须拒绝。
    let rig = Rig::new("1.0.00").await;
    fs::remove_dir_all(&rig.environment.keys).unwrap();
    rig.site.publish(&Package::new(TARGET).signed(None));
    assert_eq!(perform(&rig.app().await, TARGET).await.status, 200);
    let rig = Rig::new("1.0.00").await;
    fs::write(rig.environment.keys.join("release-1.pub"), "zz").unwrap();
    rig.site.publish(&Package::new(TARGET));
    assert_eq!(perform(&rig.app().await, TARGET).await.status, 500);
}
