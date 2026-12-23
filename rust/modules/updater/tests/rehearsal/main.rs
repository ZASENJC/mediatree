//! 真实进程的更新演练：安装、重启、失败退回、回滚和断电，GitHub 用录制代替。
//!
//! 默认不运行，因为要先编译其它包的程序：
//! `cargo build -p host -p storaged -p gateway -p catalog -p user-state -p scan -p backup
//! -p updater --bins`，然后 `cargo test -p updater --test rehearsal -- --ignored`。
//! 全部约二十分钟：host 确认一个新版本要一分钟，`a_version_that_hangs_is_left` 要等满它的五分钟时限。

#[path = "../support/mod.rs"]
mod support;

mod container;

use std::fs;
use std::time::{Duration, Instant};

use container::{release, runs, script, until, Container, BASE, SOON, TRIAL};
use serde_json::{json, Value};
use support::{text, Package};

const OLD: &str = "1.2.01";
const NEW: &str = "1.2.02";
const WITHIN_A_MINUTE: Duration = Duration::from_secs(60);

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

/// DIFF-135：新版本改过数据库才失败；同一个版本修好后能重新装上。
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

/// `ids` 里的模块一启动就退出，返回失败时给用户的说明。
fn message_when_broken(ids: &[&str]) -> String {
    let package = ids.iter().fold(release(NEW), |package, id| {
        package.with(script(&format!("modules/{id}/bin/mod-{id}"), "exit 1\n"))
    });
    let (mut home, library) = updated(package);
    let reason = "反复启动失败：进程退出，状态码 1";
    is_left(&mut home, &library, WITHIN_A_MINUTE, reason);
    text(&home.status().unwrap()["message"]).to_owned()
}

/// 核心都正常，只有普通模块坏了：页面打得开，但少了功能。原因里要写明是哪个模块。
#[test]
#[ignore = "needs the programs of the other packages"]
fn a_version_with_a_broken_module_is_left() {
    let message = message_when_broken(&["scan"]);
    assert!(message.contains("scan 反复启动失败"), "{message}");
    let others = ["catalog", "user-state", "backup", "updater"];
    assert!(!others.iter().any(|id| message.contains(id)), "{message}");
}

#[test]
#[ignore = "needs the programs of the other packages"]
fn a_version_with_every_module_broken_is_left() {
    let all = ["catalog", "user-state", "scan", "backup", "updater"];
    let message = message_when_broken(&all);
    // host 不等全部失败就会退回，所以不一定列全。
    assert!(all.iter().any(|id| message.contains(id)), "{message}");
}

#[test]
#[ignore = "needs the programs of the other packages, and more than five minutes"]
fn a_version_that_hangs_is_left() {
    let hangs = script("bin/mt-host", "exec /usr/bin/sleep 3600\n");
    let (mut home, library) = updated(release(NEW).with(hangs));
    let limit = Duration::from_secs(5 * 60) + SOON;
    is_left(&mut home, &library, limit, "5 分钟内没有启动成功");
}

/// 它先正常了一会儿，确认期内才崩溃。在那之前不能告诉用户更新已经完成。
#[test]
#[ignore = "needs the programs of the other packages"]
fn a_version_that_crashes_before_it_is_confirmed_is_left() {
    let real = runs("mt-host");
    let crashes = real.replacen("exec ", "exec /usr/bin/timeout -s KILL 15 ", 1);
    let (home, library) = updated(release(NEW).with(script("bin/mt-host", &crashes)));
    home.update(NEW);
    until(SOON, "the update is being confirmed", || {
        let status = home.status()?;
        text(&status["message"]).contains("正在确认").then_some(())
    });
    until(TRIAL, "the version is given up", || {
        assert_ne!(home.recorded_status(), "success");
        (!home.pointer("failed").is_empty()).then_some(())
    });
    let status = home.settles_on(OLD, SOON);
    assert_eq!(status["status"], "error", "{status}");
    // GNU 的 `timeout` 自己也被信号终止，Ubuntu 26.04 的返回 124。
    let message = text(&status["message"]);
    assert!(
        message.contains("被信号 9 终止") || message.contains("状态码 124"),
        "{status}"
    );
    home.assert_library(&library, "after the fallback");
}

/// DIFF-146：用了一阵的版本坏了一个文件，就改用上一个版本，重新安装后恢复。
#[test]
#[ignore = "needs the programs of the other packages"]
fn diff_146_a_version_damaged_later_is_left_and_can_be_installed_again() {
    let scan = "modules/scan/bin/mod-scan";
    let package = release(NEW);
    let content = package.members.iter().find(|member| member.name == scan);
    let manifest = json!({
        "version": NEW, "base_api": 2, "platform": support::PLATFORM,
        "files": { scan: support::sha256(&content.unwrap().content) },
    });
    let (mut home, library) =
        updated(package.with(support::file("manifest.json", manifest.to_string())));
    home.update(NEW);
    home.settles_on(NEW, SOON);
    home.stop();
    let file = home.release_dir(NEW).join(scan);
    let mut content = fs::read(&file).unwrap();
    content.extend(b"# damaged");
    fs::write(&file, content).unwrap();
    home.start();
    until(TRIAL, "the version is given up", || {
        (!home.pointer("failed").is_empty()).then_some(())
    });
    let status = home.settles_on(OLD, SOON);
    assert_eq!(status["status"], "error", "{status}");
    let expected =
        format!("版本 {NEW} 的程序文件已损坏：{scan}。已改用 {OLD}，可以重新安装 {NEW}。");
    assert_eq!(status["message"], expected);
    home.assert_library(&library, "after the fallback");

    home.update(NEW);
    let status = home.settles_on(NEW, SOON);
    assert_eq!(status["status"], "success", "{status}");
    assert_eq!(home.pointer("failed"), "");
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

/// 一次更新走到哪一步，从磁盘上看，与机器快慢无关。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Idle,
    Downloading,
    Installing,
    /// `current` 已经指向 [`NEW`]。
    Committed,
    /// host 已经在启动它。
    Starting,
    Running,
}

impl Stage {
    fn of(home: &Container) -> Self {
        if home.pointer("starting").starts_with(NEW) {
            return match home.version() {
                Some(version) if version == NEW => Self::Running,
                _ => Self::Starting,
            };
        }
        if home.pointer("current") == NEW {
            return Self::Committed;
        }
        match home.recorded_status().as_str() {
            "downloading" | "verifying" => Self::Downloading,
            "installing" => Self::Installing,
            _ => Self::Idle,
        }
    }
}

/// 更新到 [`NEW`]，走到 `stage` 之后再过 `delay` 断电，然后重新开机。返回断电时 `current` 的内容。
fn cut_at(home: &mut Container, stage: Stage, delay: Duration) -> String {
    std::thread::scope(|scope| {
        let update = scope.spawn(|| {
            let body = json!({ "version": NEW });
            home.post("/api/update/perform", &body)
        });
        let deadline = Instant::now() + SOON;
        while Stage::of(home) < stage {
            assert!(Instant::now() < deadline, "never got to {stage:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(delay);
        home.freeze("mod-updater");
        home.cut_power();
        let _ = update.join();
    });
    let current = home.pointer("current");
    home.start();
    current
}

/// 在更新的每一步断电：`current` 指向谁，重新开机后就运行谁。
#[test]
#[ignore = "needs the programs of the other packages"]
fn a_power_cut_during_an_update_leaves_one_working_version() {
    // 内容多一些，下载和解包才不会一闪而过。
    let bulk = support::file("modules/bulk", support::noise(4 << 20));
    let (mut home, library) = updated(release(NEW).with(bulk));
    let mut landed = Vec::new();
    for stage in [
        Stage::Downloading,
        Stage::Installing,
        Stage::Committed,
        Stage::Starting,
        Stage::Running,
    ] {
        for delay in [0, 0, 30, 200].map(Duration::from_millis) {
            let when = format!("{stage:?} + {delay:?}");
            let version = cut_at(&mut home, stage, delay);
            home.runs(&version, SOON);
            home.assert_library(&library, &when);
            let status = until(SOON, "the updater", || home.status());
            if version == NEW {
                assert!(
                    text(&status["message"]).contains("正在确认"),
                    "{when}: {status}"
                );
                home.put_back(OLD);
            } else {
                assert!(stage < Stage::Committed, "{when}");
                assert_eq!(version, OLD, "{when}");
                assert_eq!(status["status"], "error", "{when}: {status}");
            }
            landed.push((when, version));
        }
    }
    println!("{landed:?}");
    assert!(landed.iter().any(|(_, version)| version == OLD));
}

#[test]
#[ignore = "needs the programs of the other packages"]
fn a_power_cut_while_falling_back_does_not_stop_it() {
    let (mut home, library) = updated(release(NEW).with(script("bin/mt-host", "exit 7\n")));
    for round in 0..12 {
        let delay = Duration::from_millis(400 * round);
        cut_at(&mut home, Stage::Committed, delay);
        let status = home.settles_on(OLD, SOON);
        home.assert_library(&library, &format!("round {round}"));
        assert_eq!(status["status"], "error", "round {round}: {status}");
    }
}

/// 恢复备份与更新撞在一起时，数据要么全是恢复前的，要么全是备份里的。
#[test]
#[ignore = "needs the programs of the other packages"]
fn a_restore_during_an_update_is_done_or_undone() {
    let (mut home, saved) = updated(release(NEW));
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
        home.runs(NEW, SOON);
        let library = home.library();
        println!("round {round}: {:?}", restored.as_ref().map(|_| ()));
        assert!(library == saved || restored.is_err() && library == changed);
        home.put_back(OLD);
    }
}
