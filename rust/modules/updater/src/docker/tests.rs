//! 与 Python 录制结果逐条比较：读出容器配置，生成新容器的命令与脚本。

use std::path::Path;

use serde_json::{json, Value};

use super::container::Container;
use super::replay::{compose_file, image, run_command};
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

/// 从 `docker inspect` 的原始输出开始比较，因此也覆盖“有没有读漏一项”。
#[test]
fn rebuilt_containers_match_byte_for_byte() {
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
        let image = image(text(&expected[0]["version_tag"]));
        assert_eq!(
            compose_file(container, &image),
            text(&expected[0]["text"]),
            "{name}"
        );
        let command = run_command(container, &image);
        assert_eq!(command, strings(&expected[1]["argv"]), "{name}");
        assert_eq!(
            redact::command(&command),
            text(&expected[1]["log_line"]),
            "{name}"
        );
        assert_eq!(
            swap(container, &command),
            text(&expected[2]["text"]),
            "{name}"
        );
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
        run_command(&empty, "i"),
        ["docker", "run", "-d", "--name", "x", "i"]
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
        let command = run_command(&container, "i");
        let script = swap(&container, &command);
        let composed = compose(&container, "project", "i");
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

/// 假的 `docker`，行为与录制金标时用的相同：记下参数，按次数回答 `inspect`。
const STUB: &str = r#"#!/bin/sh
here=$(dirname "$0")
echo "$@" >> "$here/calls"
case "$1" in
  inspect)
    polls=$(($(cat "$here/polls" 2>/dev/null || echo 0) + 1)); echo $polls > "$here/polls"
    case "$3" in
      *Running*) if [ "$CASE" = container_dies_after_start ] && [ $polls -ge 3 ]; then echo false; else echo true; fi ;;
      *) if [ "$CASE" = restart_loop_after_start ] && [ $polls -ge 3 ]; then echo 3; else echo 0; fi ;;
    esac ;;
  run) case "$CASE" in run_fails*) exit 1 ;; esac ;;
  rename) case "$CASE" in rename_fails*|*without_rollback*) exit 1 ;; esac ;;
esac
"#;

struct Executed {
    calls: Vec<String>,
    output: String,
    log: String,
}

/// 执行 `script`，其中的 `/out` 换成临时目录，等待改成 `settle` 秒。
fn execute(case: &str, script: &str, settle: u64, log_is_writable: bool) -> Executed {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let docker = dir.path().join("docker");
    std::fs::write(&docker, STUB).unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = dir.path().join("blocked/out");
    if log_is_writable {
        std::fs::create_dir_all(&out).unwrap();
    } else {
        // 上级是文件，目录建不出来，对 root 也一样。
        std::fs::write(dir.path().join("blocked"), "").unwrap();
    }
    let script = script
        .replace("/out/updates", &format!("{}/updates", out.display()))
        .replace("-lt 15 ]", &format!("-lt {settle} ]"))
        .replace("for 15s", &format!("for {settle}s"))
        .replace("sleep 1;", "sleep 0.01;");
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    let result = std::process::Command::new("dash")
        .args(["-c", &script])
        .env("PATH", path)
        .env("CASE", case)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{case}");
    assert_eq!(String::from_utf8_lossy(&result.stderr), "", "{case}");
    let read = |path| std::fs::read_to_string(path).unwrap_or_default();
    Executed {
        calls: read(dir.path().join("calls"))
            .lines()
            .map(str::to_owned)
            .collect(),
        output: undated(&String::from_utf8_lossy(&result.stdout)),
        log: undated(&read(out.join("updates/docker-update.log"))),
    }
}

/// 把开头的时间换成金标里的占位符。
fn undated(text: &str) -> String {
    match text.split_once(']') {
        Some((_, rest)) => format!("[<UTC-TIMESTAMP>]{rest}"),
        None => text.to_owned(),
    }
}

/// 录制时所用容器的脚本。
fn swap_script() -> String {
    let recorded = golden("docker.shell_behaviour.json");
    let recorded = &recorded["log_redirection"][0]["calls"][3];
    let commands = scenarios().into_iter().map(|scenario| {
        let command = run_command(&scenario.container, &image("1.2.03"));
        (scenario.container, command)
    });
    let mut same = commands.filter(|(_, command)| command[1..].join(" ") == text(recorded));
    let (container, command) = same.next().unwrap();
    swap(&container, &command)
}

/// 旧容器只在新容器站稳之后才删除；其他任何情况都换回来。
#[test]
fn the_swap_behaves_like_the_recorded_runs() {
    let recorded = golden("docker.shell_behaviour.json");
    let script = swap_script();
    for case in list(&recorded["scenarios"]) {
        let name = text(&case["case"]);
        let settle = case["settle_seconds"].as_u64().unwrap();
        let run = execute(name, &script, settle, false);
        assert_eq!(run.calls, strings(&case["calls"]), "{name}");
        assert_eq!(run.output, text(&case["outcome"]["stdout"]), "{name}");
    }
}

/// 日志写不进去时照常换容器，不能因为重定向失败就退出。
#[test]
fn an_unwritable_log_does_not_stop_the_swap() {
    let recorded = golden("docker.shell_behaviour.json");
    let script = swap_script();
    for case in list(&recorded["log_redirection"]) {
        let name = text(&case["case"]);
        let writable = case["log_written"] == true;
        let run = execute(name, &script, 1, writable);
        assert_eq!(run.calls, strings(&case["calls"]), "{name}");
        assert_eq!(run.output, text(&case["outcome"]["stdout"]), "{name}");
        assert_eq!(run.log, text(&case["log_text"]), "{name}");
    }
}

/// 改名失败时旧容器还叫原来的名字，脚本绝不能删它。
#[test]
fn a_container_that_was_not_parked_is_never_removed() {
    for case in [
        "rename_fails_no_rollback_container",
        "run_fails_without_rollback_container",
    ] {
        let run = execute(case, &swap_script(), 1, true);
        assert!(
            !run.calls.contains(&"rm -f mediatree".to_owned()),
            "{:?}",
            run.calls
        );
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
    let mut command = run_command(&container, "image");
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
