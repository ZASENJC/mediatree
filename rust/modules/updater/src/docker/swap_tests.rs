//! 用 dash 执行换容器的脚本，`docker` 是假的，时间由它推进。

use std::path::Path;

use super::container::Container;
use super::outcome::Outcome;
use super::script::{swap, RECOVERY};
use crate::tests::{golden, list, text};

/// 假的 `docker`：每个容器是 `containers/` 下的一个文件，内容是版本和状态。
/// 每问一次容器的状态，时间过去 `step` 秒。`scenario` 里的函数决定容器怎样回答。
///
/// 第 `CUT` 次调用时连同脚本一起结束，等同于断电。
const STUB: &str = r#"#!/bin/sh
here=$(dirname "$0"); cd "$here/containers" || exit 1
case "$1 $3" in 'exec sh') echo "exec $2 $7" ;; *) echo "$@" ;; esac >> "$here/calls"
[ "$(wc -l < "$here/calls")" = "$CUT" ] && { kill -9 "$(cat "$here/script")"; exit 1; }
set_state() { [ -e "$1" ] && echo "$(cut -d' ' -f1 "$1") $2" > "$1"; }
time=$(cut -d. -f1 "$here/uptime")
version=$(cut -d' ' -f1 "$2" 2>/dev/null)
step=1
state() { echo 'true 0'; }
ready() { printf '\n\n'; }
page() { echo '{"status":"ok","checks":{"database":true,"data_dir_writable":true}}200 application/json'; }
front() { echo '<!doctype html>200 text/html; charset=utf-8'; }
. "$here/scenario"
case "$1" in
  container) [ -e "$3" ] ;;
  inspect)
    time=$((time + step)); echo "$time.00 0" > "$here/uptime"
    state ;;
  exec) case "$3" in mt-host) shift 4; ready "$@" ;; sh) case "$7" in /) front ;; *) page ;; esac ;; esac ;;
  image) cat "$here/latest" ;;
  tag) echo "$2" > "$here/latest" ;;
  rm) rm "$3" ;;
  stop) set_state "$2" exited ;;
  start)
    case "$CASE $version" in run_fails*new) exit 1 ;; esac
    set_state "$2" running ;;
  update) echo "$3" > "$here/restart.$(cut -d' ' -f1 "$4")" ;;
  rename)
    case "$CASE" in rename_fails*|*without_rollback*) [ "$2" != mediatree ] || exit 1 ;; esac
    [ -e "$2" ] && [ ! -e "$3" ] && mv "$2" "$3" ;;
esac
"#;

struct Stage {
    directory: tempfile::TempDir,
    container: Container,
}

struct Executed {
    calls: Vec<String>,
    output: String,
    log: String,
    outcome: Option<Outcome>,
    /// 用了多少秒，不算脚本之外的时间。
    seconds: u32,
}

impl Stage {
    /// 旧容器正在运行，新容器已经建好。
    fn new(scenario: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            std::fs::write(directory.path().join(name), text).unwrap();
        };
        write("docker", STUB);
        let docker = directory.path().join("docker");
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir(directory.path().join("containers")).unwrap();
        write("containers/mediatree", "old running\n");
        write("containers/next", "new created\n");
        write("latest", "sha256:old\n");
        write("uptime", "1000.00 0\n");
        write("scenario", scenario);
        let container =
            Container::parse(br#"[{"Name":"/mediatree","Image":"sha256:old"}]"#).unwrap();
        Self {
            directory,
            container,
        }
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path().join(name)).unwrap_or_default()
    }

    fn shell(&self, script: &str, case: &str, cut: usize) -> std::process::Output {
        let path = std::env::var("PATH").unwrap();
        let script = format!("echo $$ >'{}/script'\n{script}", self.path().display());
        std::process::Command::new("dash")
            .args(["-c", &script])
            .env("PATH", format!("{}:{path}", self.path().display()))
            .env("CASE", case)
            .env("CUT", cut.to_string())
            .output()
            .unwrap()
    }

    /// 执行换容器的脚本，其中的 `/out` 换成临时目录，要连续正常的时间改成 `settle` 秒。
    fn swap(&self, case: &str, settle: u64, log_is_writable: bool, cut: usize) -> Executed {
        let out = self.path().join("blocked/out");
        if log_is_writable {
            std::fs::create_dir_all(&out).unwrap();
        } else {
            // 上级是文件，目录建不出来，对 root 也一样。
            std::fs::write(self.path().join("blocked"), "").unwrap();
        }
        let script = swap(&self.container, "next", "new")
            .replace("/out/updates", &format!("{}/updates", out.display()))
            .replace("/proc/uptime", &format!("{}/uptime", self.path().display()))
            .replace("settle=15\n", &format!("settle={settle}\n"))
            .replace("sleep 1\n", "\n");
        let result = self.shell(&script, case, cut);
        if cut == 0 {
            let errors = String::from_utf8_lossy(&result.stderr);
            assert_eq!((result.status.code(), &*errors), (Some(0), ""), "{case}");
        }
        let uptime = self.read("uptime");
        let uptime: u32 = uptime.split('.').next().unwrap().parse().unwrap();
        Executed {
            calls: self.read("calls").lines().map(str::to_owned).collect(),
            output: undated(&String::from_utf8_lossy(&result.stdout)),
            log: undated(&self.read("blocked/out/updates/docker-update.log")),
            outcome: Outcome::read(&out.join("updates")),
            seconds: uptime - 1000,
        }
    }

    /// 现有的容器：名字、版本、状态。
    fn containers(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.path().join("containers")).unwrap();
        let mut found: Vec<_> = entries
            .map(|entry| {
                let path = entry.unwrap().path();
                let state = std::fs::read_to_string(&path).unwrap();
                let name = path.file_name().unwrap().to_str().unwrap();
                format!("{name} {}", state.trim())
            })
            .collect();
        found.sort();
        found
    }
}

/// 把开头的时间换成金标里的占位符，去掉金标里没有的恢复说明。
fn undated(text: &str) -> String {
    let Some((_, rest)) = text.split_once(']') else {
        return text.to_owned();
    };
    let Some((before, after)) = rest.split_once(RECOVERY) else {
        return text.to_owned();
    };
    let after = after.split_once('\n').map_or("", |(_, after)| after);
    format!("[<UTC-TIMESTAMP>]{before}{after}")
}

/// 金标里各个情形的容器怎样变化。
fn recorded_scenario(case: &str) -> &'static str {
    match case {
        "container_dies_after_start" => {
            "state() { [ $time -ge 1002 ] && echo 'false 0' || echo 'true 0'; }"
        }
        "restart_loop_after_start" => {
            "state() { [ $time -ge 1002 ] && echo 'true 3' || echo 'true 0'; }"
        }
        _ => "",
    }
}

/// DIFF-138：步骤与 Python 不同，提示相同；旧容器改不了名时留着旧容器，而不是让服务停在那里。
#[test]
fn diff_138_the_swap_ends_like_the_recorded_runs() {
    let recorded = golden("docker.shell_behaviour.json");
    for case in list(&recorded["scenarios"]) {
        let name = text(&case["case"]);
        let settle = case["settle_seconds"].as_u64().unwrap();
        let stage = Stage::new(recorded_scenario(name));
        let run = stage.swap(name, settle, false, 0);
        let printed = text(&case["outcome"]["stdout"]);
        let healthy = name == "healthy_container_discards_rollback";
        let kept = if healthy { "new" } else { "old" };
        assert_eq!(
            stage.containers(),
            [format!("mediatree {kept} running")],
            "{name}"
        );
        if printed.contains("rename failed") {
            assert!(run
                .output
                .ends_with("rename failed; keeping the current container\n"));
        } else {
            assert_eq!(run.output, printed, "{name}");
        }
    }
}

/// 日志写不进去时照常换容器，不能因为重定向失败就退出。
#[test]
fn an_unwritable_log_does_not_stop_the_swap() {
    let recorded = golden("docker.shell_behaviour.json");
    for case in list(&recorded["log_redirection"]) {
        let name = text(&case["case"]);
        let stage = Stage::new("");
        let run = stage.swap(name, 1, case["log_written"] == true, 0);
        assert_eq!(run.output, text(&case["outcome"]["stdout"]), "{name}");
        assert_eq!(run.log, text(&case["log_text"]), "{name}");
        assert_eq!(stage.containers(), ["mediatree new running"], "{name}");
    }
}

/// DIFF-138：在任何一步断电，照日志开头的命令执行一次，服务就恢复了。
#[test]
fn diff_138_a_power_cut_at_any_step_can_be_undone_from_the_log() {
    for case in ["healthy", "container_dies_after_start"] {
        for policy in ["unless-stopped", "always"] {
            let stage = || {
                let mut stage = Stage::new(recorded_scenario(case));
                stage.container.host.restart_policy.name = policy.to_owned();
                stage
            };
            let steps = stage().swap(case, 3, true, 0).calls.len();
            assert!(steps > 8);
            for cut in 1..=steps {
                let stage = stage();
                let run = stage.swap(case, 3, true, cut);
                assert_eq!(run.calls.len(), cut, "{case}");
                let log = stage.read("blocked/out/updates/docker-update.log");
                let command = log.split_once(RECOVERY).map(|(_, rest)| rest);
                let Some(command) = command.and_then(|rest| rest.lines().next()) else {
                    // 旧容器还没有动过。
                    assert_eq!(
                        (cut, &*stage.read("containers/mediatree")),
                        (1, "old running\n")
                    );
                    continue;
                };
                let printed = stage.shell(command, "", 0);
                assert!(printed.status.success(), "{case} {cut}: {printed:?}");
                let containers = stage.containers();
                let running: Vec<_> = containers
                    .iter()
                    .filter(|one| one.ends_with("running"))
                    .collect();
                assert_eq!(running.len(), 1, "{case} {cut}: {containers:?}");
                assert!(
                    running[0].starts_with("mediatree "),
                    "{case} {cut}: {containers:?}"
                );
                let old_runs = running[0].contains("old");
                assert!(!old_runs || stage.read("restart.old") != "no\n", "{cut}");
            }
        }
    }
}

/// 换上新容器，`scenario` 说明新旧容器怎样回答。
fn swapped(scenario: &str) -> (Executed, bool) {
    let stage = Stage::new(scenario);
    let run = stage.swap("", 15, true, 0);
    let containers = stage.containers();
    let new_runs = containers == ["mediatree new running"];
    assert!(
        new_runs || containers == ["mediatree old running"],
        "{containers:?}"
    );
    let done = matches!(run.outcome, Some(Outcome::Done(_)));
    assert_eq!(done, new_runs, "{:?}", run.outcome);
    let latest = if new_runs { "new\n" } else { "sha256:old\n" };
    assert_eq!(stage.read("latest"), latest);
    (run, new_runs)
}

fn reason(run: &Executed) -> &str {
    match &run.outcome {
        Some(Outcome::RolledBack(reason)) => reason,
        other => panic!("{other:?}"),
    }
}

/// 新容器一直在运行，但不能用：旧容器回来，并说明原因。
#[test]
fn diff_138_a_container_that_runs_but_does_not_work_is_taken_back() {
    let waits_in_vain = "等了 5 分钟仍然不正常。";
    for (scenario, seconds, expected) in [
        // 网页打不开，镜像不能报告模块。
        (
            "step=10; ready() { return 127; }; page() { echo '000 '; }",
            300,
            "网页打不开",
        ),
        (
            "step=10; ready() { return 1; }; page() { :; }",
            300,
            "网页打不开",
        ),
        (
            r#"step=10; page() { [ $version = old ] && echo '200 ' || echo '{"checks":{"database":true,"data_dir_writable":false}}503 application/json'; }"#,
            300,
            r#"/api/health 报告不正常：{"checks":{"database":true,"data_dir_writable":false}}503 application/json"#,
        ),
        (
            r#"step=10; ready() { [ $version = old ] || { echo 'scan'; echo 'scan 没有就绪：还在启动'; return 3; }; }"#,
            300,
            "scan 没有就绪：还在启动",
        ),
        // 已经放弃的模块不会再好，不用等。
        (
            r#"ready() { [ $time -lt 1008 ] || { echo 'gateway scan'; echo 'gateway 反复启动失败：a'; return 4; }; }"#,
            8,
            "gateway 反复启动失败：a",
        ),
        // 网页文件没有打进镜像，而镜像又说不出缺了什么。
        (
            "step=10; front() { [ $version = old ] || echo '404 text/plain'; }",
            300,
            "首页打不开",
        ),
        // 正常了一会儿又坏了，不算连续正常。
        (
            "step=5; page() { [ $((time % 15)) = 5 ] && echo '000 ' || echo '200 '; }",
            0,
            "网页打不开",
        ),
    ] {
        let (run, new_runs) = swapped(scenario);
        assert!(!new_runs, "{scenario}");
        let waited = if seconds == 8 { "" } else { waits_in_vain };
        assert_eq!(reason(&run), format!("{waited}{expected}"));
        assert!(run.log.contains(expected), "{}", run.log);
        assert!(run.log.ends_with("rollback finished\n"), "{}", run.log);
        assert!(seconds == 0 || run.seconds == seconds, "{}", run.seconds);
        // 先停下，数据才存好。
        let stop = run.calls.iter().rposition(|call| call == "stop mediatree");
        let removed = run.calls.iter().rposition(|call| call == "rm -f next");
        // 旧容器确实回来了，才删新容器。
        let revived = run.calls.iter().rposition(|call| call == "start mediatree");
        assert!(stop < revived && revived < removed, "{:?}", run.calls);
    }
}

/// 慢、没有做完的恢复、更新前就有的问题，都不是新镜像的错。
#[test]
fn diff_138_a_container_is_not_blamed_for_what_it_cannot_help() {
    let damaged = r#"{"checks":{"database":false,"data_dir_writable":true},"code":"database_damaged"}503 application/json"#;
    let read_only = r#"{"checks":{"database":true,"data_dir_writable":false}}503 application/json"#;
    for (scenario, seconds) in [
        ("step=5; page() { [ $time -lt 1290 ] && echo '000 ' || echo '200 '; }", 305),
        // Docker 一时没有回答。
        ("state() { [ $time -lt 1009 ] || echo 'true 0'; }", 16),
        // 撤销没有完成的恢复用了二十分钟，之后还有完整的五分钟。
        (
            "step=10; ready() { [ $version = old ] || [ $time -ge 2200 ] && return; echo; echo 正在恢复数据; return 5; }
             page() { [ $time -lt 2490 ] && echo '000 ' || echo '200 '; }",
            1510,
        ),
        (&format!("page() {{ echo '{damaged}'; }}"), 16),
        // 旧的 Python 版不会报告损坏。
        (
            &format!("page() {{ [ $version = old ] && echo '200 ' || echo '{damaged}'; }}"),
            16,
        ),
        // 数据目录本来就写不进去，新旧版本的正文不完全相同。
        (
            &format!("page() {{ [ $version = old ] && echo '{read_only}' || echo '{read_only}' | sed 's/}}}}/}},\"detail\":\"x\"}}/'; }}"),
            16,
        ),
        // 机器太慢，问不出结果。
        ("step=5; ready() { [ $time -ge 1250 ] || return 143; }", 265),
        // 还没准备好时，正文和损坏的旧数据库一样，不能当成已经可用。
        (
            r#"step=5; page() {
              echo '{"checks":{"database":false,"data_dir_writable":true}'
              [ $version = old ] || [ $time -ge 1100 ] || echo ',"detail":"服务尚未就绪"'
              echo '503 application/json'
            }"#,
            115,
        ),
        // 换成不能报告模块的镜像。
        ("ready() { return 127; }", 16),
    ] {
        let (run, new_runs) = swapped(scenario);
        assert!(new_runs, "{scenario}\n{}", run.log);
        assert_eq!(run.seconds, seconds, "{scenario}");
        let told = run.log.contains("只确认了网页能打开");
        assert_eq!(told, scenario.contains("return 127"), "{}", run.log);
    }
}

#[test]
fn diff_138_a_module_that_was_broken_before_is_left_out() {
    let scenario = r#"
        ready() {
          case " $* " in *' scan plugin '*) return 0 ;; esac
          echo 'scan plugin'; echo 'scan 反复启动失败：a'; return 4
        }"#;
    let (run, new_runs) = swapped(scenario);
    assert!(new_runs, "{}", run.log);
    assert!(run
        .log
        .contains("更新前就不正常的，不影响这次更新：scan plugin"));
    let asked = run.calls.iter().filter(|call| call.contains("mt-host"));
    let asked: Vec<_> = asked.collect();
    assert_eq!(asked[0], "exec mediatree mt-host ready");
    assert!(asked[1..]
        .iter()
        .all(|call| *call == "exec mediatree mt-host ready scan plugin"));
}

fn labels(extra: &[(&str, &str)]) -> serde_json::Map<String, serde_json::Value> {
    let own = [("project", "it's"), ("service", "tree")];
    let labels = own.iter().chain(extra);
    let labels = labels.map(|(key, value)| (format!("com.docker.compose.{key}"), (*value).into()));
    labels.collect()
}

/// 等待时旧容器被别人删掉了：坏的新容器也比什么都没有好，并告诉用户怎样重建。
#[test]
fn diff_138_the_only_container_is_never_removed() {
    let known = [
        ("project.working_dir", "/srv/my tree"),
        (
            "project.config_files",
            "/srv/my tree/a.yaml,/srv/my tree/b.yaml",
        ),
    ];
    // Python 版更新过的容器。
    let lost = [
        ("project.working_dir", "/tmp"),
        ("project.config_files", "/tmp/c.yml"),
    ];
    let files = "-f '/srv/my tree/a.yaml' -f '/srv/my tree/b.yaml'";
    for (labels, expected) in [
        (labels(&known), format!("请在宿主机执行：cd '/srv/my tree' && docker rm -f mediatree && docker compose -p 'it'\"'\"'s' {files} up -d")),
        (labels(&lost), "请在宿主机进入放 Compose 文件的目录，执行：docker rm -f mediatree && docker compose -p 'it'\"'\"'s' up -d".to_owned()),
        (serde_json::Map::new(), "请在宿主机执行 docker rm -f mediatree，再用原来的 docker run 命令重建容器。".to_owned()),
    ] {
        let mut stage = Stage::new("page() { rm -f mediatree_mediatree_prev; echo '000 '; }; step=10");
        stage.container.settings.labels = labels;
        let run = stage.swap("", 15, true, 0);
        assert_eq!(stage.containers(), ["mediatree new running"]);
        assert_eq!(stage.read("latest"), "sha256:old\n");
        let outcome = format!("原因：等了 5 分钟仍然不正常。网页打不开。{expected}");
        assert_eq!(run.outcome, Some(Outcome::Stuck(outcome)));
        let last = format!("旧容器已经不在，只能留下新容器。{expected}\n");
        assert!(run.log.ends_with(&last), "{}", run.log);
    }
}

/// DIFF-138：`docker compose up` 也可能留下旧容器而删掉新容器，这时马上换回，不等到时限。
#[test]
fn diff_138_a_new_container_that_was_removed_is_not_waited_for() {
    let scenario = r#"[ "$1 $time" = "inspect 1004" ] && rm mediatree
        state() { [ ! -e mediatree ] || echo 'true 0'; }"#;
    let (run, new_runs) = swapped(scenario);
    assert!(!new_runs);
    assert_eq!(
        reason(&run),
        "新容器被删掉了，可能是更新时执行了 docker compose up"
    );
    assert_eq!(run.seconds, 5);
}

/// DIFF-138：换回的过程中，`docker compose up` 也可能刚好删掉旧容器，新容器要留着。
#[test]
fn diff_138_the_old_container_may_vanish_while_it_is_taken_back() {
    for vanishes in [
        r#"[ "$1 $time" = "stop 1300" ] && rm mediatree_mediatree_prev"#,
        r#"[ "$1 $2" = "rename mediatree_mediatree_prev" ] && rm "$2""#,
        r#"[ "$1 $version" = "start old" ] && rm "$2""#,
        r#"[ "$1" = container ] && [ "$(cat "$3")" = "old running" ] && rm "$3""#,
    ] {
        let stage = Stage::new(&format!("step=10; page() {{ echo '000 '; }}\n{vanishes}"));
        let run = stage.swap("", 15, true, 0);
        assert_eq!(stage.containers(), ["mediatree new running"], "{vanishes}");
        let expected = "原因：等了 5 分钟仍然不正常。网页打不开。请在宿主机执行 docker rm -f mediatree，再用原来的 docker run 命令重建容器。";
        assert_eq!(run.outcome, Some(Outcome::Stuck(expected.to_owned())));
        assert!(run.log.contains("只能留下新容器"), "{}", run.log);
    }
}

/// DIFF-125：以后重建容器会用文件里写的镜像。写的是 `latest` 时替用户换成新的，否则告诉用户。
#[test]
fn diff_125_rebuilding_later_does_not_bring_the_old_version_back() {
    let note = "请把 Compose 文件里 MediaTree 的镜像改成 new；如果写的是 latest，请先执行一次 docker compose pull。否则以后重建容器可能会换回旧版本。";
    // 固定版本和 `latest` 可能是同一个镜像。
    let unsure = "如果 Compose 文件里 MediaTree 的镜像写的是固定版本，请改成 new，否则以后重建容器可能会换回旧版本。";
    let repository = "zasenjc/mediatree";
    for (latest, compose, written, expected) in [
        ("sha256:old", true, ":latest", ("new\n", "")),
        ("sha256:old", true, "", ("new\n", "")),
        ("sha256:old", true, ":1.2.00", ("new\n", unsure)),
        ("sha256:old", false, ":1.2.00", ("new\n", "")),
        ("sha256:other", true, ":latest", ("sha256:other\n", note)),
        ("sha256:other", false, ":latest", ("sha256:other\n", "")),
        ("", true, ":1.2.00", ("\n", note)),
    ] {
        let mut stage = Stage::new("");
        std::fs::write(stage.path().join("latest"), format!("{latest}\n")).unwrap();
        let written = format!("{repository}{written}").into();
        let settings = &mut stage.container.settings;
        settings.rest.insert("Image".to_owned(), written);
        if compose {
            stage.container.settings.labels = labels(&[]);
        }
        let run = stage.swap("", 15, true, 0);
        assert_eq!(stage.read("latest"), expected.0);
        assert_eq!(run.outcome, Some(Outcome::Done(expected.1.to_owned())));
    }
}

/// 设为 `always` 的旧容器等待时不能自己启动，换回来之后又恢复原样。
#[test]
fn diff_138_two_containers_never_share_the_data_after_a_reboot() {
    for (scenario, always) in [("", true), ("page() { echo '000 '; }", true), ("", false)] {
        let mut stage = Stage::new(scenario);
        let policy = if always { "always" } else { "unless-stopped" };
        stage.container.host.restart_policy.name = policy.to_owned();
        let run = stage.swap("", 15, true, 0);
        let position = |text: &str| run.calls.iter().position(|call| call == text);
        let parked = position("update --restart no mediatree_mediatree_prev");
        assert_eq!(parked.is_some(), always);
        assert!(parked < position("start mediatree"));
        let taken_back = stage.containers() == ["mediatree old running"];
        assert_eq!(taken_back, !scenario.is_empty());
        if taken_back {
            assert_eq!(stage.read("restart.old"), "always\n");
        }
    }
}

#[test]
fn a_reason_with_unusual_characters_reaches_the_user() {
    let scenario = r#"ready() { [ $version = old ] || { echo scan; echo "scan 'a' \"b\" \$c %s \\ d"; return 4; }; }"#;
    let (run, _) = swapped(scenario);
    assert_eq!(reason(&run), r#"scan 'a' "b" $c %s \ d"#);
}
