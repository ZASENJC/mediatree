//! 与 Python 录制结果逐条比较：读出容器配置，生成新容器的命令与脚本。

use std::path::Path;

use serde_json::{json, Value};

use super::container::Container;
use super::options::Options;
use super::replay::{compose_file, create_command, image, manual_command};
use super::script::{compose, swap};
use super::update::{helper_command, log_mount};
use crate::redact;
use crate::tests::{golden, list, strings, text};

struct Scenario {
    name: String,
    container: Container,
}

fn scenarios() -> Vec<Scenario> {
    let recorded = golden("docker.inspect.json");
    let scenarios = list(&recorded["scenarios"]).iter().map(|case| {
        let mut payload = case["payload"].clone();
        // 录制文件的键按字母排序，录制时的输入正好相反，而输出保留了输入的顺序。
        if let Some(options) = payload["HostConfig"]["LogConfig"]["Config"].as_object_mut() {
            *options = std::mem::take(options).into_iter().rev().collect();
        }
        Scenario {
            name: text(&case["scenario"]).to_owned(),
            container: Container::parse(json!([payload]).to_string().as_bytes()).unwrap(),
        }
    });
    scenarios.collect()
}

fn results(file: &str) -> Vec<Value> {
    list(&golden(file)["results"]).clone()
}

/// Python 写错的三处：`$` 被 Compose 当作变量（DIFF-136）；UDP 端口丢了协议，
/// IPv6 主机地址少了方括号（DIFF-137）。
fn corrected(name: &str, recorded: &str) -> String {
    let (wrong, right) = match name {
        "S14_ports_multi_binding" => ("9000:9000", "9000:9000/udp"),
        "S15_ipv6_host_ip" => ("::1:27580:80", "[::1]:27580:80"),
        "S17_secrets_with_specials" if recorded.starts_with("services:") => ("a$b", "a$$b"),
        _ => return recorded.to_owned(),
    };
    recorded.replace(wrong, right)
}

/// 从 `docker inspect` 的原始输出开始比较，因此也覆盖“有没有读漏一项”。
#[test]
fn rebuilt_containers_match_except_diff_136_and_diff_137() {
    let scenarios = scenarios();
    assert_eq!(scenarios.len(), 21);
    let files = [
        "docker.compose_yaml.json",
        "docker.run_cmd.json",
        "docker.run_script.json",
    ];
    let [composed, commands, scripts] = files.map(results);
    for (index, Scenario { name, container }) in scenarios.iter().enumerate() {
        let expected = [&composed[index], &commands[index], &scripts[index]];
        assert!(expected.iter().all(|case| case["scenario"] == **name));
        assert_eq!(
            Options::of(container).unsupported,
            [""; 0],
            "{name} can be updated"
        );
        let image = image(text(&expected[0]["version_tag"]));
        assert_eq!(
            compose_file(container, &image),
            corrected(name, text(&expected[0]["text"])),
            "{name}"
        );
        // DIFF-138：先 `create` 再换，而不是停下旧容器之后才 `run -d`。
        let recorded = strings(&expected[1]["argv"]);
        let created: Vec<_> = ["docker", "create"]
            .into_iter()
            .map(str::to_owned)
            .chain(recorded[3..].iter().map(|part| corrected(name, part)))
            .collect();
        let command = create_command(container, &container.name, &image);
        assert_eq!(command, created, "{name}");
        let fixed = ["S14_", "S15_"].iter().any(|fixed| name.starts_with(fixed));
        assert_eq!(command[2..] != recorded[3..], fixed, "{name}");
        let shown = text(&expected[1]["log_line"]).replacen("docker run -d", "docker create", 1);
        let shown = corrected(name, &shown).replace("[::1]:27580:80", "'[::1]:27580:80'");
        assert_eq!(redact::command(&command), shown, "{name}");
        let quoted: Vec<_> = recorded.iter().map(|part| redact::quote(part)).collect();
        assert!(text(&expected[2]["text"]).contains(&quoted.join(" ")));
    }
}

#[test]
fn containers_that_cannot_be_read_are_refused() {
    for output in ["", "  \n", "not json", "[]", "{}"] {
        assert!(Container::parse(output.as_bytes()).is_err(), "{output:?}");
    }
    let empty = Container::parse(
        br#"[{"Name":"/x","Config":{"Env":null,"Labels":null},
        "HostConfig":{"PortBindings":null,"Init":null,"LogConfig":null,"GroupAdd":null}}]"#,
    );
    let empty = empty.unwrap();
    assert_eq!(empty.name, "x");
    assert_eq!(
        create_command(&empty, "x", "i"),
        ["docker", "create", "--name", "x", "i"]
    );
}

#[test]
fn the_helper_container_writes_its_log_into_the_data_directory() {
    let recorded = golden("docker.helper.json");
    let scenarios = scenarios();
    let find = |case: &Value| {
        let named = |scenario: &&Scenario| scenario.name == case["scenario"];
        &scenarios.iter().find(named).unwrap().container
    };
    for case in list(&recorded["helper_log_mount"]) {
        let found = log_mount(find(case), Path::new(text(&case["data_dir"])));
        let mount: Vec<_> = found
            .map(|mount| ["-v".to_owned(), mount])
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(mount, strings(&case["args"]), "{case}");
    }
    for case in list(&recorded["helper_invocations"]) {
        let mount = log_mount(find(case), Path::new("/app/data"));
        let mut command = helper_command(mount, "AUTH_PASS=s3cr3t".to_owned());
        // 与 Python 唯一的不同：`-d` 让助手容器不依附于本进程。
        assert_eq!(command.remove(2), "-d");
        assert_eq!(
            redact::helper_command(&command),
            text(&case["run_helper_log_line"])
        );
        command.pop();
        assert_eq!(command, strings(&case["run_helper_argv_without_script"]));
    }
}

/// 执行的脚本带真实的值，写进日志的任何一行都不带。
#[test]
fn real_values_reach_the_script_and_never_the_logs() {
    for (case, Scenario { name, container }) in
        results("docker.leak_scan.json").iter().zip(scenarios())
    {
        assert_eq!(case["scenario"], *name);
        let secrets: Vec<_> = container
            .environment()
            .filter_map(|variable| variable.split_once('='))
            .filter(|(key, _)| strings(&case["secret_keys"]).contains(&(*key).to_owned()))
            .map(|(_, value)| value.to_owned())
            .collect();
        assert_eq!(secrets.len() as u64, case["secret_count"]);
        let command = create_command(&container, "next", "i");
        let composed = compose(&container, "project", "i");
        // DIFF-138：换容器的脚本里不再有环境变量。
        let script = swap(&container, "next");
        assert!(secrets
            .iter()
            .all(|secret| secret.len() < 4 || !script.contains(secret)));
        for script in [&script, &composed] {
            assert!(!script.contains("***"), "{name}");
            let logged = [
                redact::helper_command(&helper_command(None, script.clone())),
                redact::log_tail(&[redact::command(&command)]).concat(),
            ];
            for secret in secrets.iter().filter(|secret| secret.len() > 3) {
                assert!(
                    logged.iter().all(|line| !line.contains(secret.as_str())),
                    "{name}"
                );
            }
        }
        for secret in &secrets {
            assert!(
                command.iter().any(|part| part.ends_with(secret.as_str())),
                "{name}"
            );
        }
    }
}

// ---- 用 dash 执行脚本 ----

/// 假的 `docker`：每个容器是 `containers/` 下的一个文件，内容是版本和状态。
///
/// 第 `CUT` 次调用时连同脚本一起结束，等同于断电。
const STUB: &str = r#"#!/bin/sh
here=$(dirname "$0"); cd "$here/containers" || exit 1
echo "$@" >> "$here/calls"
[ "$(wc -l < "$here/calls")" = "$CUT" ] && { kill -9 $PPID; exit 1; }
set_state() { [ -e "$1" ] && echo "$(cut -d' ' -f1 "$1") $2" > "$1"; }
case "$1" in
  inspect)
    [ "$2" = -f ] || { [ -e "$2" ]; exit; }
    polls=$(($(cat "$here/polls" 2>/dev/null || echo 0) + 1)); echo $polls > "$here/polls"
    case "$3" in
      *Running*) if [ "$CASE" = container_dies_after_start ] && [ $polls -ge 3 ]; then echo false; else echo true; fi ;;
      *) if [ "$CASE" = restart_loop_after_start ] && [ $polls -ge 3 ]; then echo 3; else echo 0; fi ;;
    esac ;;
  rm) rm "$3" ;;
  stop) set_state "$2" exited ;;
  start) case "$CASE $(cat "$2")" in run_fails*new*) exit 1 ;; esac; set_state "$2" running ;;
  rename)
    case "$CASE" in rename_fails*|*without_rollback*) [ "$2" != mediatree ] || exit 1 ;; esac
    [ -e "$2" ] && [ ! -e "$3" ] && mv "$2" "$3" ;;
esac
"#;

struct Stage {
    directory: tempfile::TempDir,
}

struct Executed {
    calls: Vec<String>,
    output: String,
    log: String,
}

impl Stage {
    /// 旧容器正在运行，新容器已经建好。
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().unwrap();
        let docker = directory.path().join("docker");
        std::fs::write(&docker, STUB).unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let containers = directory.path().join("containers");
        std::fs::create_dir(&containers).unwrap();
        std::fs::write(containers.join("mediatree"), "old running\n").unwrap();
        std::fs::write(containers.join("next"), "new created\n").unwrap();
        Self { directory }
    }

    fn shell(&self, script: &str, case: &str, cut: usize) -> std::process::Output {
        let path = std::env::var("PATH").unwrap();
        std::process::Command::new("dash")
            .args(["-c", script])
            .env(
                "PATH",
                format!("{}:{path}", self.directory.path().display()),
            )
            .env("CASE", case)
            .env("CUT", cut.to_string())
            .output()
            .unwrap()
    }

    /// 执行换容器的脚本，其中的 `/out` 换成临时目录，等待改成 `settle` 秒。
    fn swap(&self, case: &str, settle: u64, log_is_writable: bool, cut: usize) -> Executed {
        let directory = self.directory.path();
        let out = directory.join("blocked/out");
        if log_is_writable {
            std::fs::create_dir_all(&out).unwrap();
        } else {
            // 上级是文件，目录建不出来，对 root 也一样。
            std::fs::write(directory.join("blocked"), "").unwrap();
        }
        let container = Container::parse(br#"[{"Name":"/mediatree"}]"#).unwrap();
        let script = swap(&container, "next")
            .replace("/out/updates", &format!("{}/updates", out.display()))
            .replace("-lt 15 ]", &format!("-lt {settle} ]"))
            .replace("for 15s", &format!("for {settle}s"))
            .replace("sleep 1;", "sleep 0.01;");
        let result = self.shell(&script, case, cut);
        if cut == 0 {
            assert_eq!(result.status.code(), Some(0), "{case}");
            assert_eq!(String::from_utf8_lossy(&result.stderr), "", "{case}");
        }
        let read = |path| std::fs::read_to_string(path).unwrap_or_default();
        let calls = read(directory.join("calls"));
        Executed {
            calls: calls.lines().map(str::to_owned).collect(),
            output: undated(&String::from_utf8_lossy(&result.stdout)),
            log: undated(&read(out.join("updates/docker-update.log"))),
        }
    }

    /// 现有的容器：名字、版本、状态。
    fn containers(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.directory.path().join("containers")).unwrap();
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

const RECOVERY: &str = "如果更新中断后服务没有恢复，请在宿主机执行：\n";

/// 把开头的时间换成金标里的占位符，去掉金标里没有的恢复说明。
fn undated(text: &str) -> String {
    let Some((_, rest)) = text.split_once(']') else {
        return text.to_owned();
    };
    let (before, after) = rest.split_once(RECOVERY).unwrap();
    let after = after.split_once('\n').unwrap().1;
    format!("[<UTC-TIMESTAMP>]{before}{after}")
}

/// DIFF-138：步骤与 Python 不同，提示相同；旧容器改不了名时留着旧容器，而不是让服务停在那里。
#[test]
fn diff_138_the_swap_ends_like_the_recorded_runs() {
    let recorded = golden("docker.shell_behaviour.json");
    for case in list(&recorded["scenarios"]) {
        let name = text(&case["case"]);
        let settle = case["settle_seconds"].as_u64().unwrap();
        let stage = Stage::new();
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
        let stage = Stage::new();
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
        let steps = Stage::new().swap(case, 3, true, 0).calls.len();
        assert!(steps > 8);
        for cut in 1..=steps {
            let stage = Stage::new();
            let run = stage.swap(case, 3, true, cut);
            assert_eq!(run.calls.len(), cut, "{case}");
            let log = stage
                .directory
                .path()
                .join("blocked/out/updates/docker-update.log");
            let log = std::fs::read_to_string(log).unwrap();
            let command = log.split_once(RECOVERY).unwrap().1.lines().next().unwrap();
            stage.shell(command, "", 0);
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
        }
    }
}

/// 真实的值经过两层 shell 之后仍然一字不差。
#[test]
fn unusual_values_survive_the_shell() {
    let values = [
        "AUTH_PASS=it's \"quoted\" $HOME `id` $(id) \\ ; rm -rf x",
        "NAME=两个 词\ttab",
        "EMPTY=",
        "LINES=a\nb",
    ];
    let inspected =
        json!([{ "Name": "/media tree", "Config": { "Env": values }, "HostConfig": {} }]);
    let container = Container::parse(inspected.to_string().as_bytes()).unwrap();
    let mut command = create_command(&container, "name", "image");
    command[0] = "print_arguments".to_owned();
    let line: Vec<_> = command.iter().map(|part| redact::quote(part)).collect();
    let script = format!(
        "print_arguments() {{ printf '%s\\0' \"$@\"; }}; {}",
        line.join(" ")
    );
    let output = std::process::Command::new("dash")
        .args(["-c", &script])
        .output()
        .unwrap();
    let printed = String::from_utf8(output.stdout).unwrap();
    let printed: Vec<_> = printed.trim_end_matches('\0').split('\0').collect();
    assert_eq!(printed, command[1..]);
}

/// DIFF-136：Compose 读回来的值与容器里的一字不差。
#[test]
fn diff_136_unusual_values_survive_compose() {
    let values = [
        "AUTH_PASS=pa$word",
        "A=a${b}c$(d)$$e",
        "B=it's \"quoted\" \\ 100% #x: y",
        "C=a\nb\tc",
    ];
    let inspected = json!([{
        "Name": "/tree", "Config": { "Env": values, "Labels": { "rule": "Host(`x`) && $y" } },
        "HostConfig": { "ExtraHosts": ["$h:1.1.1.1"] },
    }]);
    let container = Container::parse(inspected.to_string().as_bytes()).unwrap();
    let file = compose_file(&container, "i");
    // 每个 `$` 都成对出现，去掉一半就是原来的值。
    assert!(!file.replace("$$", "").contains('$'), "{file}");
    for value in values.into_iter().chain(["$h:1.1.1.1"]) {
        let line = format!("      - {}", json!(value));
        assert!(
            file.replace("$$", "$").contains(&line) || value.contains("$$"),
            "{file}"
        );
    }
    assert!(file.contains("A=a$${b}c$$(d)$$$$e"));
    assert!(file.contains(r#""rule": "Host(`x`) && $$y""#), "{file}");
}

/// DIFF-137：不认识的设置要拒绝，并给出能照抄的命令，命令里没有密码。
#[test]
fn diff_137_settings_that_cannot_be_kept_are_named() {
    let build = |config: Value, host: Value| {
        let mut inspected = json!([{ "Name": "/tree", "Config": config, "HostConfig": host }]);
        inspected[0]["Config"]["Env"] = json!(["AUTH_PASS=hunter2"]);
        Container::parse(inspected.to_string().as_bytes()).unwrap()
    };
    for (config, host, expected) in [
        (
            json!({}),
            json!({ "AutoRemove": true }),
            "HostConfig.AutoRemove",
        ),
        (
            json!({}),
            json!({ "StorageOpt": { "size": "1G" } }),
            "HostConfig.StorageOpt",
        ),
        (
            json!({}),
            json!({ "SomethingNew": 1 }),
            "HostConfig.SomethingNew",
        ),
        (
            json!({}),
            json!({ "MaskedPaths": [] }),
            "HostConfig.MaskedPaths",
        ),
        (json!({ "Cmd": ["sh"] }), json!({}), "Config.Cmd"),
        (
            json!({ "Healthcheck": { "Test": ["CMD", "true"] } }),
            json!({}),
            "Config.Healthcheck",
        ),
        (
            json!({}),
            json!({ "Mounts": [{ "Type": "volume", "Target": "/x", "VolumeOptions": { "Subpath": "a" } }] }),
            "VolumeOptions.Subpath /x",
        ),
    ] {
        let container = build(config, host);
        assert_eq!(Options::of(&container).unsupported, [expected]);
        let command = manual_command(&container, "image");
        assert!(!command.contains("hunter2") && command.contains("--env-file tree.env"));
    }
    let mut managed = build(json!({}), json!({}));
    managed.settings.labels = json!({
        "com.docker.compose.project": "media", "com.docker.compose.service": "tree",
        "com.docker.compose.project.working_dir": "/srv/my media",
        "com.docker.compose.project.config_files": "/srv/my media/a.yml,/srv/my media/b.yml",
    })
    .as_object()
    .unwrap()
    .clone();
    let compose = "docker compose -p media -f '/srv/my media/a.yml' -f '/srv/my media/b.yml'";
    assert_eq!(
        manual_command(&managed, "image"),
        format!("cd '/srv/my media' && {compose} pull tree && {compose} up -d tree")
    );
}
