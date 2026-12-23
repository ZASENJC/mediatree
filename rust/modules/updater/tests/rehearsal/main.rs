//! 真实进程的更新演练：安装、重启、失败退回、回滚和断电，GitHub 用录制代替。
//!
//! 默认不运行，因为要先编译其它包的程序：
//! `cargo build -p host -p storaged -p gateway -p catalog -p user-state -p scan -p backup
//! -p updater --bins`，然后 `cargo test -p updater --test rehearsal -- --ignored`。
//! 全部约六分钟，其中五分钟是 `a_version_that_hangs_is_left` 在等 host 的时限。

#[path = "../support/mod.rs"]
mod support;

mod container;

use std::fs;
use std::time::Duration;

use container::{release, runs, script, until, Container, BASE, SOON};
use serde_json::{json, Value};
use support::{text, Package};

const OLD: &str = "1.2.01";
const NEW: &str = "1.2.02";
/// host 确认新版本可用要 60 秒，熔断和重试也在这个时间以内。
const TRIAL: Duration = Duration::from_secs(100);

/// 从镜像版本更新到 [`OLD`]，并留下一些数据。
fn updated(new: Package) -> (Container, Value) {
    let home = Container::new(&[release(OLD), new]);
    home.update(OLD);
    let status = home.settles_on(OLD, SOON);
    assert_eq!(status["status"], "success", "{status}");
    let library = home.change(1);
    (home, library)
}

fn rolls_back(home: &Container, target: &str) {
    home.post("/api/update/rollback", &json!({})).unwrap();
    let status = home.settles_on(target, SOON);
    assert_eq!(status["status"], "success", "{status}");
}

#[test]
#[ignore = "needs the programs of the other packages"]
fn an_update_takes_effect_and_can_be_taken_back() {
    let mut home = Container::new(&[release(OLD), release(NEW)]);
    let mut library = home.library();

    home.update(OLD);
    let status = home.settles_on(OLD, SOON);
    assert_eq!(status["status"], "success", "{status}");
    assert_eq!(status["rollback_version"], BASE);
    home.assert_library(&library, "after the update");

    library = home.change(1);
    home.update(NEW);
    home.settles_on(NEW, SOON);
    home.assert_library(&library, "after the second update");
    library = home.change(2);
    rolls_back(&home, OLD);
    home.assert_library(&library, "back in the package");

    let works = format!("{OLD} ok");
    until(TRIAL, "the version is confirmed", || {
        (home.pointer("starting") == works).then_some(())
    });
    assert!(home.is_running());
    home.stop();
    home.start();
    home.settles_on(OLD, SOON);
    home.cut_power();
    home.start();
    home.settles_on(OLD, SOON);
    home.assert_library(&library, "after a power cut");
    assert_eq!(home.pointer("failed"), "");
    home.assert_docker_untouched();
}

/// DIFF-127：回到镜像后，页面显示镜像版本，并且能换回刚离开的应用包。
#[test]
#[ignore = "needs the programs of the other packages"]
fn diff_127_a_rollback_to_the_image_works_and_can_be_undone() {
    let (mut home, library) = updated(release(NEW));
    rolls_back(&home, BASE);
    home.assert_library(&library, "back in the image");
    let version = home.get("/api/version").unwrap();
    let check = home.get("/api/update/check").unwrap();
    for shown in [&version, &check] {
        assert_eq!(shown["base_version"], BASE, "{shown}");
        assert_eq!(shown["effective_version"], BASE, "{shown}");
        assert_eq!(shown["current_source"], "base", "{shown}");
        assert_eq!(shown["overlay_active"], false, "{shown}");
    }
    assert_eq!(version["version"], BASE);
    assert_eq!(check["current_version"], BASE);
    // 页面在 `rollback_version` 那一项上显示换回的按钮。
    let status = home.status().unwrap();
    assert_eq!(status["can_rollback"], true, "{status}");
    assert_eq!(status["rollback_version"], OLD, "{status}");
    let mut offered = check["versions"].as_array().unwrap().iter();
    assert!(offered.any(|entry| entry["version"] == OLD), "{check}");

    // 镜像版本在重启和断电后仍然有效。
    home.stop();
    home.start();
    home.settles_on(BASE, SOON);
    home.cut_power();
    home.start();
    home.settles_on(BASE, SOON);

    let library = home.change(2);
    for (version, offered) in [(OLD, BASE), (BASE, OLD), (OLD, BASE)] {
        rolls_back(&home, version);
        home.assert_library(&library, version);
        assert_eq!(home.status().unwrap()["rollback_version"], offered);
    }
}

/// DIFF-127：换回旧版本没有成功时一直报告失败，直到用户再次操作成功。
#[test]
#[ignore = "needs the programs of the other packages"]
fn diff_127_a_switch_without_effect_stays_a_failure() {
    let (mut home, library) = updated(release(NEW));
    let old = home.release_dir(OLD);
    let elsewhere = json!({ "version": OLD, "base_api": 2, "platform": "linux-riscv64" });
    let wrong_platform = support::file("manifest.json", elsewhere.to_string());
    let broken = script("bin/mt-host", "exit 7\n");
    for (fault, reason) in [
        (
            wrong_platform,
            format!("没有切换到 {OLD}，重启后运行的是 {NEW}。"),
        ),
        (broken, format!("新版本 {OLD} 启动失败，已自动退回 {NEW}。")),
    ] {
        home.update(NEW);
        home.settles_on(NEW, SOON);
        home.post("/api/update/rollback", &json!({})).unwrap();
        // 一秒后才重启，这时换掉目标版本。
        fs::remove_dir_all(&old).unwrap();
        release(OLD).with(fault).unpack(&old);
        for _ in 0..2 {
            let status = home.settles_on(NEW, SOON);
            assert_eq!(status["status"], "error", "{status}");
            assert!(text(&status["message"]).starts_with(&reason), "{status}");
            assert_eq!(home.status().unwrap(), status);
            home.stop();
            home.start();
        }
        home.settles_on(NEW, SOON);
        home.update(OLD);
        let status = home.settles_on(OLD, SOON);
        assert_eq!(status["status"], "success", "{status}");
        home.assert_library(&library, &reason);
    }
}

/// DIFF-127：从镜像直接装上的版本起不来，就回到镜像。
#[test]
#[ignore = "needs the programs of the other packages"]
fn diff_127_a_package_that_fails_after_the_image_leads_back_to_it() {
    let broken = release(NEW).with(script("bin/mt-host", "exit 7\n"));
    let home = Container::new(&[broken]);
    let library = home.change(1);
    home.update(NEW);
    let status = home.settles_on(BASE, SOON);
    let expected = format!("新版本 {NEW} 启动失败，已自动退回 {BASE}。");
    assert!(text(&status["message"]).starts_with(&expected), "{status}");
    home.assert_library(&library, "back in the image");
}

/// 装上有问题的 [`NEW`]，应当在 `within` 之内回到 [`OLD`]，并告诉用户 `reason`。
fn is_left(home: &mut Container, library: &Value, within: Duration, reason: &str) {
    home.update(NEW);
    until(within, "the version is given up", || {
        (!home.pointer("failed").is_empty()).then_some(())
    });
    let status = home.settles_on(OLD, SOON);
    assert_eq!(status["status"], "error", "{status}");
    let message = text(&status["message"]);
    let expected = format!("新版本 {NEW} 启动失败，已自动退回 {OLD}。原因：");
    assert!(message.starts_with(&expected), "{message}");
    assert!(message.contains(reason), "{message}");
    assert_eq!(home.pointer("current"), OLD);
    home.assert_library(library, "after the fallback");
    home.change(3);
    assert!(home.is_running());
    home.assert_docker_untouched();
}

/// 新版本改过数据库才失败；同一个版本修好后能重新装上。
#[test]
#[ignore = "needs the programs of the other packages"]
fn a_version_that_ends_at_once_is_left_and_can_be_installed_again() {
    let migrate = r#"/usr/bin/python3 -I - "$DATA_DIR/browser.db" <<'END'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
if "rehearsal" not in [column[1] for column in db.execute("PRAGMA table_info(movies)")]:
    db.execute("ALTER TABLE movies ADD COLUMN rehearsal TEXT DEFAULT 'x'")
    db.commit()
db.execute("SELECT rehearsal FROM movies").fetchone()
sys.exit(7)
END
"#;
    let (mut home, library) = updated(release(NEW).with(script("bin/mt-host", migrate)));
    let reason = "3 次都没有启动成功。程序异常退出，状态码 7。";
    is_left(&mut home, &library, SOON, reason);

    let library = home.library();
    home.publish(&[release(NEW)]);
    home.update(NEW);
    let status = home.settles_on(NEW, SOON);
    assert_eq!(status["status"], "success", "{status}");
    home.assert_library(&library, "after the update");
    assert_eq!(home.pointer("failed"), "");
}

#[test]
#[ignore = "needs the programs of the other packages"]
fn a_version_whose_gateway_fails_is_left() {
    let (mut home, library) = updated(release(NEW).with(script("bin/mt-gateway", "exit 1\n")));
    is_left(&mut home, &library, TRIAL, "gateway 反复启动失败");
}

#[test]
#[ignore = "needs the programs of the other packages"]
fn a_version_whose_storage_fails_is_left() {
    let (mut home, library) = updated(release(NEW).with(script("bin/mt-storaged", "exit 1\n")));
    is_left(&mut home, &library, TRIAL, "storaged 反复启动失败");
}

#[test]
#[ignore = "needs the programs of the other packages, and more than five minutes"]
fn a_version_that_hangs_is_left() {
    let hangs = script("bin/mt-host", "exec /usr/bin/sleep 3600\n");
    let (mut home, library) = updated(release(NEW).with(hangs));
    let limit = Duration::from_secs(5 * 60) + SOON;
    is_left(&mut home, &library, limit, "5 分钟内没有启动成功");
}

/// 它先报告过更新成功，确认期内才崩溃。
#[test]
#[ignore = "needs the programs of the other packages"]
fn a_version_that_crashes_after_its_success_is_left() {
    let real = runs("mt-host");
    let crashes = real.replacen("exec ", "exec /usr/bin/timeout -s KILL 15 ", 1);
    let (home, library) = updated(release(NEW).with(script("bin/mt-host", &crashes)));
    home.update(NEW);
    until(SOON, "the update succeeds at first", || {
        let status = home.status()?;
        (status["status"] == "success" && status["version"] == NEW).then_some(())
    });
    until(TRIAL, "the version is given up", || {
        (!home.pointer("failed").is_empty()).then_some(())
    });
    let status = home.settles_on(OLD, SOON);
    assert_eq!(status["status"], "error", "{status}");
    assert!(
        text(&status["message"]).contains("被信号 9 终止"),
        "{status}"
    );
    home.assert_library(&library, "after the fallback");
}

/// 退回的版本也坏了，就用镜像里的，告诉用户的仍是当初要装的版本。
#[test]
#[ignore = "needs the programs of the other packages"]
fn the_image_is_what_remains_when_every_package_fails() {
    let broken = |version: &str| release(version).with(script("bin/mt-host", "exit 7\n"));
    let (mut home, library) = updated(broken(NEW));
    let old = home.release_dir(OLD);
    fs::remove_dir_all(&old).unwrap();
    broken(OLD).unpack(&old);
    home.update(NEW);
    let status = home.settles_on(BASE, SOON);
    let expected = format!("新版本 {NEW} 启动失败，已自动退回 {BASE}。");
    assert!(text(&status["message"]).starts_with(&expected), "{status}");
    home.assert_library(&library, "after the update");
    assert!(home.is_running());
    home.cut_power();
    home.start();
    home.settles_on(BASE, SOON);
}

/// 从点下更新到启动完成，每隔一小段断一次电。
#[test]
#[ignore = "needs the programs of the other packages"]
fn a_power_cut_during_an_update_leaves_one_working_version() {
    let (mut home, library) = updated(release(NEW));
    let mut landed = Vec::new();
    for round in 0..18 {
        // 提交前的步骤很快，所以开头隔得密。
        cut_after(&mut home, Duration::from_millis(10 * round * round));
        let version = until(SOON, "a version", || home.version());
        let status = home.settles_on(&version, SOON);
        home.assert_library(&library, &format!("round {round}"));
        if version == NEW {
            assert_eq!(status["status"], "success", "round {round}: {status}");
            rolls_back(&home, OLD);
        } else {
            assert_eq!(version, OLD, "round {round}");
        }
        landed.push(version);
    }
    println!("{landed:?}");
    assert!(landed.contains(&OLD.to_owned()) && landed.contains(&NEW.to_owned()));
}

#[test]
#[ignore = "needs the programs of the other packages"]
fn a_power_cut_while_falling_back_does_not_stop_it() {
    let (mut home, library) = updated(release(NEW).with(script("bin/mt-host", "exit 7\n")));
    for round in 0..12 {
        cut_after(&mut home, Duration::from_millis(1200 + 400 * round));
        let status = home.settles_on(OLD, SOON);
        home.assert_library(&library, &format!("round {round}"));
        assert_eq!(status["status"], "error", "round {round}: {status}");
    }
}

fn cut_after(home: &mut Container, delay: Duration) {
    std::thread::scope(|scope| {
        let update = scope.spawn(|| {
            let body = json!({ "version": NEW });
            home.post("/api/update/perform", &body)
        });
        std::thread::sleep(delay);
        home.cut_power();
        let _ = update.join();
    });
    home.start();
}

/// 恢复备份与更新撞在一起时，数据要么全是恢复前的，要么全是备份里的。
#[test]
#[ignore = "needs the programs of the other packages"]
fn a_restore_during_an_update_is_done_or_undone() {
    let (home, saved) = updated(release(NEW));
    let backup = home.backup("full");
    let changed = home.change(2);

    home.update(NEW);
    home.settles_on(NEW, SOON);
    home.assert_library(&changed, "after the update");
    home.restore(&backup).unwrap();
    home.assert_library(&saved, "after the restore");
    rolls_back(&home, OLD);
    home.assert_library(&saved, "after the rollback");

    // 更新装好后一秒才重启，恢复要分别落在它之前、当中和之后。
    for round in 0..12 {
        let changed = home.change(3 + round);
        let restored = std::thread::scope(|scope| {
            let restore = scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(250 * round as u64));
                home.restore(&backup)
            });
            home.update(NEW);
            restore.join().unwrap()
        });
        home.settles_on(NEW, SOON);
        let library = home.library();
        println!("round {round}: {:?}", restored.as_ref().map(|_| ()));
        assert!(library == saved || restored.is_err() && library == changed);
        rolls_back(&home, OLD);
    }
}
