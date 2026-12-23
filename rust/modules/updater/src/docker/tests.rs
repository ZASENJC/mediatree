//! 与 Python 录制结果逐条比较：读出容器配置，生成新容器的命令与脚本。

use std::path::Path;

use serde_json::{json, Value};

use super::container::Container;
use super::networks::connects;
use super::options::Options;
use super::replay::{create_command, image, manual_advice, manual_command};
use super::script::swap;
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

/// Python 写错的两处：UDP 端口丢了协议，IPv6 主机地址少了方括号（DIFF-137）。
fn corrected(name: &str, recorded: &str) -> String {
    let (wrong, right) = match name {
        "S14_ports_multi_binding" => ("9000:9000", "9000:9000/udp"),
        "S15_ipv6_host_ip" => ("::1:27580:80", "[::1]:27580:80"),
        _ => return recorded.to_owned(),
    };
    recorded.replace(wrong, right)
}

/// 从 `docker inspect` 的原始输出开始比较，因此也覆盖“有没有读漏一项”。
#[test]
fn rebuilt_containers_match_except_diff_137() {
    let scenarios = scenarios();
    assert_eq!(scenarios.len(), 21);
    let [commands, scripts] = ["docker.run_cmd.json", "docker.run_script.json"].map(results);
    for (index, Scenario { name, container }) in scenarios.iter().enumerate() {
        let expected = [&commands[index], &scripts[index]];
        assert!(expected.iter().all(|case| case["scenario"] == **name));
        assert_eq!(
            Options::of(container).unsupported,
            [""; 0],
            "{name} can be updated"
        );
        let image = image(text(&expected[0]["version_tag"]));
        // DIFF-138：先 `create` 再换，而不是停下旧容器之后才 `run -d`。
        let recorded = strings(&expected[0]["argv"]);
        let created: Vec<_> = ["docker", "create"]
            .into_iter()
            .map(str::to_owned)
            .chain(recorded[3..].iter().map(|part| corrected(name, part)))
            .collect();
        let command = create_command(container, &container.name, &image);
        assert_eq!(command, created, "{name}");
        let fixed = ["S14_", "S15_"].iter().any(|fixed| name.starts_with(fixed));
        assert_eq!(command[2..] != recorded[3..], fixed, "{name}");
        let shown = text(&expected[0]["log_line"]).replacen("docker run -d", "docker create", 1);
        let shown = corrected(name, &shown).replace("[::1]:27580:80", "'[::1]:27580:80'");
        assert_eq!(redact::command(&command), shown, "{name}");
        let quoted: Vec<_> = recorded.iter().map(|part| redact::quote(part)).collect();
        assert!(text(&expected[1]["text"]).contains(&quoted.join(" ")));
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
        // DIFF-138：换容器的脚本里不再有环境变量。
        let script = swap(&container, "next", "new");
        assert!(secrets
            .iter()
            .all(|secret| secret.len() < 4 || !script.contains(secret)));
        assert!(!script.contains("***"), "{name}");
        let logged = [
            redact::helper_command(&helper_command(None, script)),
            redact::log_tail(&[redact::command(&command)]).concat(),
        ];
        for secret in secrets.iter().filter(|secret| secret.len() > 3) {
            assert!(
                logged.iter().all(|line| !line.contains(secret.as_str())),
                "{name}"
            );
        }
        for secret in &secrets {
            assert!(
                command.iter().any(|part| part.ends_with(secret.as_str())),
                "{name}"
            );
        }
    }
}

/// DIFF-136：真实的值不经过 Compose 文件，经过 shell 之后仍然一字不差。
#[test]
fn diff_136_unusual_values_survive() {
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

/// DIFF-137：命令行写不出来的形式，用效果相同的写法。
#[test]
fn diff_137_settings_are_kept_in_another_form() {
    let network = |fixed: &str, address: &str, mac: &str| {
        json!({ "Aliases": ["tree"], "IPAddress": address, "MacAddress": mac,
                "IPAMConfig": { "IPv4Address": fixed } })
    };
    let inspected = json!([{
        "Name": "/tree",
        "Config": { "Healthcheck": { "Test": ["CMD", "curl", "-f", "http://a/?b&c"] } },
        "HostConfig": { "NetworkMode": "a" },
        "NetworkSettings": { "Networks": {
            // 由 IP 算出来的：IP 固定时照抄，否则由 Docker 重新分配。
            "a": network("10.0.0.9", "10.0.0.9", "02:42:0a:00:00:09"),
            "b": network("", "10.0.1.9", "02:42:0a:00:01:09"),
            "c": network("10.0.2.9", "10.0.2.9", "7e:c7:5a:5d:05:af"),
        } },
    }]);
    let container = Container::parse(inspected.to_string().as_bytes()).unwrap();
    assert_eq!(Options::of(&container).unsupported, [""; 0]);
    let created = [
        "docker create --name next --network a",
        "--health-cmd curl -f 'http://a/?b&c'",
        "--network-alias tree --ip 10.0.0.9 --mac-address 02:42:0a:00:00:09",
        r#"--network "name=c","mac-address=7e:c7:5a:5d:05:af","alias=tree","ip=10.0.2.9" i"#,
    ];
    assert_eq!(
        create_command(&container, "next", "i").join(" "),
        created.join(" ")
    );
    let connected: Vec<_> = connects(&container, "next").concat();
    assert_eq!(
        connected.join(" "),
        "docker network connect --alias tree b next"
    );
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
            json!({ "Healthcheck": { "Test": ["SOMETHING-NEW", "true"] } }),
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
        manual_advice(&managed, "image", ""),
        format!("请先把 Compose 文件里的镜像改成要更新的版本，再在宿主机执行：cd '/srv/my media' && {compose} pull tree && {compose} up -d")
    );
}
