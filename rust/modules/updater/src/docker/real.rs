//! 用真实的 Docker 重建一次性容器，再逐项比较 `docker inspect`。
//!
//! 只用本机已有的 `alpine:latest`，不拉取镜像；名字都以 `mt-replay-` 开头，结束时删除。
//! `cargo test -p updater --lib real -- --ignored --test-threads 1`

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use super::container::Container;
use super::networks::connects;
use super::options::{is_empty, Options};
use super::replay::{create_command, image, manual_command};
use super::script::swap;
use super::update::Docker;

const OLD: &str = "0.0.01-replay-old";
const NEW: &str = "0.0.01-replay-new";
/// 一直在运行，但没有网页。
const BROKEN: &str = "0.0.01-replay-broken";
const PROJECT: &str = "mt-replay-project";

fn run(program: &str, arguments: &[&str]) -> (bool, String) {
    let output = Command::new("timeout")
        .args(["90", program])
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    (
        output.status.success(),
        String::from_utf8_lossy(&text).trim().to_owned(),
    )
}

fn docker(arguments: &[&str]) -> String {
    let (succeeded, output) = run("docker", arguments);
    assert!(succeeded, "docker {arguments:?}: {output}");
    output
}

/// 镜像里的网页，每个连接执行一次。请求没有读完就结束的话，对方会收到连接重置。
const PAGE: &str = "#!/bin/sh\nwhile read -r line && [ ${#line} -gt 1 ]; do :; done\n\
    printf 'HTTP/1.0 200 OK\\r\\n\\r\\n{\"status\":\"ok\"}'\n";
/// `alpine` 里没有 `curl`。
const CURL: &str = "#!/bin/sh\nfor address; do :; done\n\
    wget -q -T 3 -O - \"$address\" && printf '200 text/html' || { printf '000 '; exit 7; }\n";

/// 三个镜像、两个网络和一个卷，默认设置各不相同。
struct Lab {
    directory: tempfile::TempDir,
    /// 名字是固定的，本机另一个工作树同时跑这些测试的话，会互相删掉容器。
    _turn: fs::File,
}

impl Lab {
    fn new() -> Self {
        let turn = fs::File::create(std::env::temp_dir().join("mt-replay.lock")).unwrap();
        turn.lock().unwrap();
        let lab = Self {
            directory: tempfile::tempdir().unwrap(),
            _turn: turn,
        };
        lab.clear();
        for (name, text) in [("page", PAGE), ("curl", CURL)] {
            let path = lab.directory.path().join(name);
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        for (tag, value) in [(OLD, "old"), (NEW, "new"), (BROKEN, "new")] {
            let serve = match tag {
                BROKEN => "sleep 600",
                _ => "nc -lk -p $PORT -e page",
            };
            let file = format!(
                "FROM alpine:latest\nCOPY page curl /usr/local/bin/\n\
                 ENV BUILT_IN={value} PORT=80\nLABEL version={value}\nEXPOSE 80\n\
                 HEALTHCHECK --interval=9s CMD true\nCMD exec {serve}\n"
            );
            let path = lab.directory.path().join("Dockerfile");
            fs::write(&path, file).unwrap();
            let context = lab.directory.path().to_str().unwrap();
            docker(&["build", "-q", "--pull=false", "-t", &image(tag), context]);
        }
        docker(&[
            "network",
            "create",
            "--subnet",
            "172.31.251.0/28",
            "mt-replay-one",
        ]);
        docker(&[
            "network",
            "create",
            "--ipv6",
            "--subnet",
            "172.31.251.16/28",
            "--subnet",
            "fd00:251::/64",
            "mt-replay-two",
        ]);
        lab
    }

    fn clear(&self) {
        let names = [
            "mt-replay",
            "mt-replay_mediatree_prev",
            "mt-replay-next",
            "mt-replay-project-tree-1",
            "mt-replay-project-tree-1_mediatree_prev",
            "mt-replay-project-peer-1",
            "mt-replay-project-guest-1",
            "mt-replay_old",
        ];
        for name in names {
            // 换过容器之后，匿名卷不再随容器删除。
            let format =
                "{{range .Mounts}}{{if eq .Destination \"/anonymous\"}}{{.Name}}{{end}}{{end}}";
            let (found, volume) = run("docker", &["inspect", "-f", format, name]);
            run("docker", &["rm", "-f", "-v", name]);
            if found && !volume.is_empty() {
                run("docker", &["volume", "rm", &volume]);
            }
        }
        run("docker", &["volume", "rm", "mt-replay-data"]);
        run(
            "docker",
            &[
                "network",
                "rm",
                "mt-replay-one",
                "mt-replay-two",
                "mt-replay-project_default",
            ],
        );
        run(
            "docker",
            &["image", "rm", &image(OLD), &image(NEW), &image(BROKEN)],
        );
    }

    fn container(&self, name: &str) -> Container {
        let container = Container::parse(docker(&["inspect", name]).as_bytes()).unwrap();
        let defaults = docker(&["image", "inspect", &container.image]);
        container.with_defaults(defaults.as_bytes()).unwrap()
    }

    /// 在本机执行助手容器的脚本。
    fn helper(&self, script: &str) -> String {
        let here = self.directory.path().to_str().unwrap();
        let script = script
            .replace("/out/updates", &format!("{here}/updates"))
            .replace("settle=15\n", "settle=3\n")
            .replace("patience=300\n", "patience=5\n");
        run("dash", &["-c", &script]);
        fs::read_to_string(Path::new(here).join("updates/docker-update.log")).unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.clear();
    }
}

/// `docker inspect` 里属于设置的部分，去掉每个容器都不同的内容。
fn settings(name: &str) -> Value {
    let mut all: Value = serde_json::from_str(&docker(&["inspect", name])).unwrap();
    let mut one = all[0].take();
    let short = one["Id"].as_str().unwrap()[..12].to_owned();
    let config = one["Config"].as_object_mut().unwrap();
    // 没有指定的主机名就是短 ID；卷以 `Mounts` 为准。
    config.retain(|key, value| {
        let ignored = [
            "Image",
            "AttachStdin",
            "AttachStdout",
            "AttachStderr",
            "StdinOnce",
            "Volumes",
        ];
        !ignored.contains(&key.as_str()) && *value != json!(short)
    });
    sort(&mut config["Env"]);
    // 命令行只能写成 shell 命令。
    if let Some(words) = config["Healthcheck"]["Test"].as_array_mut() {
        if words[0] == "CMD" {
            words[0] = json!("CMD-SHELL");
        }
    }
    // 同一个挂载有几种写法，看实际结果。
    let ignored = ["Binds", "Mounts", "ConsoleSize", "ContainerIDFile"];
    let host = one["HostConfig"].as_object_mut().unwrap();
    let mounted = host.remove("Mounts").unwrap_or_default();
    for mount in mounted.as_array().into_iter().flatten() {
        if let Some(size) = mount["TmpfsOptions"]["SizeBytes"].as_u64() {
            host["Tmpfs"][mount["Target"].as_str().unwrap()] = json!(format!("size={size}"));
        }
    }
    for request in host["DeviceRequests"].as_array_mut().into_iter().flatten() {
        if is_empty(&request["Options"]) {
            request["Options"] = Value::Null;
        }
    }
    host.retain(|key, value| !ignored.contains(&key.as_str()) && !is_empty(value));

    let mut networks = one["NetworkSettings"]["Networks"].take();
    for endpoint in networks.as_object_mut().unwrap().values_mut() {
        sort(&mut endpoint["Aliases"]);
        endpoint.as_object_mut().unwrap().retain(|key, value| {
            let kept = ["Aliases", "IPAMConfig", "MacAddress"];
            kept.contains(&key.as_str()) && !is_empty(value)
        });
    }
    let mounts = one["Mounts"].as_array().unwrap().iter();
    let mut mounts: Vec<_> = mounts
        .filter(|mount| mount["Type"] != "tmpfs")
        .map(|mount| {
            let source = if mount["Type"] == "volume" {
                &mount["Name"]
            } else {
                &mount["Source"]
            };
            json!([
                mount["Destination"],
                mount["Type"],
                source,
                mount["RW"],
                mount["Propagation"]
            ])
        })
        .collect();
    mounts.sort_by_key(Value::to_string);
    json!({
        "Config": one["Config"], "HostConfig": one["HostConfig"],
        "Networks": networks, "Mounts": { "all": mounts },
    })
}

fn sort(list: &mut Value) {
    if let Some(list) = list.as_array_mut() {
        list.sort_by_key(Value::to_string);
        list.dedup();
    }
}

fn assert_same(before: &Value, after: &Value) {
    let mut changed = Vec::new();
    for section in ["Config", "HostConfig", "Networks", "Mounts"] {
        let (old, new) = (
            before[section].as_object().unwrap(),
            after[section].as_object().unwrap(),
        );
        let keys: BTreeSet<_> = old.keys().chain(new.keys()).collect();
        for key in keys
            .into_iter()
            .filter(|key| old.get(*key) != new.get(*key))
        {
            changed.push(format!(
                "{section}.{key}: {:?} → {:?}",
                old.get(key),
                new.get(key)
            ));
        }
    }
    assert!(changed.is_empty(), "{}", changed.join("\n"));
}

/// 镜像自带的环境变量和标签必须是新的；换回旧值以便与更新前比较。
fn with_old_defaults(mut after: Value) -> Value {
    let shown = after["Config"].to_string();
    assert!(
        shown.contains("BUILT_IN=new") && !shown.contains("BUILT_IN=old"),
        "{shown}"
    );
    assert_eq!(after["Config"]["Labels"]["version"], "new");
    after["Config"]["Labels"]["version"] = json!("old");
    let text = after["Config"]["Env"]
        .to_string()
        .replace("BUILT_IN=new", "BUILT_IN=old");
    after["Config"]["Env"] = serde_json::from_str(&text).unwrap();
    sort(&mut after["Config"]["Env"]);
    after
}

/// `|` 代表参数里的空格。
fn create(name: &str, options: &str) {
    let options: Vec<_> = options
        .split_whitespace()
        .map(|part| part.replace('|', " "))
        .collect();
    let image = image(OLD);
    let mut command = vec!["create", "--pull", "never", "--name", name];
    command.extend(options.iter().map(String::as_str));
    command.push(&image);
    docker(&command);
}

fn create_next(container: &Container, tag: &str) {
    let mut commands = vec![create_command(container, "mt-replay-next", &image(tag))];
    commands.extend(connects(container, "mt-replay-next"));
    for command in &commands {
        docker(&command[1..].iter().map(String::as_str).collect::<Vec<_>>());
    }
}

const EVERY_SETTING: &str = "--hostname tree --domainname lan --restart on-failure:5 \
    -p 127.0.0.1:27597:80 -p 127.0.0.1:27597:1900/udp -p [::1]::81 -p 82 --expose 99 \
    --mount type=bind,src=/usr,dst=/media/movies,readonly -v /usr:/media/tv:ro,rslave \
    --mount type=volume,src=mt-replay-data,dst=/app/data -v /anonymous \
    --tmpfs /t1:size=2m,mode=700 --tmpfs /t2 -e AUTH_PASS=pa$word${x -e PORT=81 \
    --memory 64m --memory-swap 96m --memory-reservation 32m --cpus 1.5 --cpu-shares 512 \
    --cpuset-cpus 0-1 --pids-limit 200 --cap-add SYS_NICE --cap-drop MKNOD --read-only \
    --shm-size 32m --dns 9.9.9.9 --dns-search lan --dns-option ndots:2 \
    --network mt-replay-one --network-alias media --ip 172.31.251.5 \
    --mac-address 02:42:ac:11:00:99 --health-interval 5s --health-retries 4 \
    --health-start-period 3s --health-start-interval 1s --health-timeout 2s \
    --ulimit nofile=1024:2048 --sysctl net.core.somaxconn=1024 --oom-score-adj 100 \
    --stop-signal SIGKILL --stop-timeout 12 --label owner=home --tty --interactive \
    --device-cgroup-rule c|1:3|mr --device /dev/null:/dev/nothing:r --add-host nas:10.0.0.2 \
    --group-add 992 --user 1000:1000 --security-opt no-new-privileges:true --init \
    --log-driver local --log-opt max-size=10m --cgroupns host";

/// DIFF-137：`docker run` 建的容器，每一项设置在更新后都还在，镜像自带的则换成新的。
#[test]
#[ignore = "needs a real Docker daemon"]
fn diff_137_a_real_container_keeps_every_setting() {
    let lab = Lab::new();
    create("mt-replay", EVERY_SETTING);
    let second = "network connect --alias tree.internal --ip 172.31.251.20 --ip6 fd00:251::9 mt-replay-two mt-replay";
    docker(&second.split(' ').collect::<Vec<_>>());
    docker(&["start", "mt-replay"]);
    let before = settings("mt-replay");
    let container = lab.container("mt-replay");
    assert_eq!(Options::of(&container).unsupported, [""; 0]);

    create_next(&container, NEW);
    let log = lab.helper(&swap(&container, "mt-replay-next", &image(NEW)));
    assert!(log.contains("new container stayed up"), "{log}");
    assert_eq!(
        docker(&["inspect", "-f", "{{.State.Status}}", "mt-replay"]),
        "running"
    );
    assert_same(&before, &with_old_defaults(settings("mt-replay")));
}

const COMPOSE: &str = r#"
services:
  tree:
    image: IMAGE
    pull_policy: never
    hostname: tree
    restart: on-failure:5
    ports: ["127.0.0.1:27597:80", "127.0.0.1:27597:1900/udp"]
    expose: ["99"]
    environment: { AUTH_PASS: 'pa$$word$${x', LINES: "a\nb" }
    labels: { traefik.rule: 'Host(`x`) && $$y' }
    volumes:
      - data:/app/data
      - { type: bind, source: /usr, target: /media/movies, read_only: true }
      - /usr:/media/tv:ro
      - { type: tmpfs, target: /t2, tmpfs: { size: 1048576 } }
    tmpfs: ["/t1:size=2m,mode=700"]
    mem_limit: 64m
    memswap_limit: 96m
    cpus: 1.5
    cpu_shares: 512
    pids_limit: 200
    cap_add: [SYS_NICE]
    cap_drop: [MKNOD]
    read_only: true
    shm_size: 32m
    dns: [9.9.9.9]
    dns_search: [lan]
    dns_opt: ["ndots:2"]
    healthcheck: { test: ["CMD", "true"], interval: 5s, retries: 4 }
    mac_address: 02:42:ac:11:00:99
    ulimits: { nofile: { soft: 1024, hard: 2048 }, core: 0 }
    sysctls: { net.core.somaxconn: 1024 }
    oom_score_adj: 100
    stop_signal: SIGKILL
    stop_grace_period: 12s
    tty: true
    stdin_open: true
    user: "1000:1000"
    group_add: ["992"]
    security_opt: ["no-new-privileges:true"]
    init: true
    devices: ["/dev/null:/dev/nothing:r"]
    device_cgroup_rules: ["c 1:3 mr"]
    extra_hosts: ["nas:10.0.0.2"]
    logging: { driver: local, options: { max-size: 10m } }
    networks:
      default:
      mt-replay-one: { aliases: [media], ipv4_address: 172.31.251.5 }
      mt-replay-two: { ipv6_address: "fd00:251::9", mac_address: "02:42:ac:11:00:98" }
  peer:
    image: IMAGE
    pull_policy: never
    depends_on: [tree]
    networks: [default, mt-replay-one]
networks:
  mt-replay-one: { external: true }
  mt-replay-two: { external: true }
volumes:
  data: { name: mt-replay-data }
"#;

const TREE: &str = "mt-replay-project-tree-1";

/// 用上面的文件启动的项目，另有一个依赖它的服务。
struct Project<'a> {
    lab: &'a Lab,
    file: String,
}

impl<'a> Project<'a> {
    fn start(lab: &'a Lab) -> Self {
        Self::start_with(lab, &COMPOSE.replace("IMAGE", &image(OLD)))
    }

    fn start_with(lab: &'a Lab, text: &str) -> Self {
        let file = lab.directory.path().join("compose.yaml");
        fs::write(&file, text).unwrap();
        let file = file.to_str().unwrap().to_owned();
        let project = Self { lab, file };
        project.compose("up -d");
        project
    }

    fn compose(&self, arguments: &str) -> String {
        let mut command = vec!["compose", "-p", PROJECT, "-f", &self.file];
        command.extend(arguments.split(' '));
        docker(&command)
    }

    fn update(&self, tag: &str) -> String {
        let container = self.lab.container(TREE);
        assert_eq!(Options::of(&container).unsupported, [""; 0]);
        create_next(&container, tag);
        self.lab
            .helper(&swap(&container, "mt-replay-next", &image(tag)))
    }

    /// 别的服务用服务名和别名打开网页，像反向代理那样。
    fn assert_reachable(&self) {
        let page = "sleep 1; curl http://tree/ && curl http://media/";
        let answer = docker(&["exec", "mt-replay-project-peer-1", "sh", "-c", page]);
        assert_eq!(answer, r#"{"status":"ok"}200 text/html"#.repeat(2));
    }
}

fn id(name: &str) -> String {
    docker(&["inspect", "-f", "{{.Id}}", name])
}

/// DIFF-125、DIFF-136、DIFF-137：Compose 建的容器更新后不丢设置，Compose 仍然认得它。
#[test]
#[ignore = "needs a real Docker daemon"]
fn diff_125_a_real_compose_project_keeps_every_setting() {
    let lab = Lab::new();
    let project = Project::start(&lab);
    project.assert_reachable();
    let (before, old) = (settings(TREE), id(TREE));
    let log = project.update(NEW);
    assert!(log.contains("new container stayed up"), "{log}");
    assert_same(&before, &with_old_defaults(settings(TREE)));
    let new = id(TREE);
    assert_ne!(new, old);
    project.assert_reachable();

    // 再更新一次也一样。
    project.update(NEW);
    assert_same(&before, &with_old_defaults(settings(TREE)));
    let new = id(TREE);
    assert_eq!(project.compose("ps -q --no-trunc tree"), new);
    // 用户日常执行的命令不会把它换回旧版本。
    project.compose("up -d");
    assert_eq!(id(TREE), new);
    assert_eq!(
        docker(&["ps", "-q", "--filter", "name=mt-replay"])
            .lines()
            .count(),
        2
    );
    // 改了文件才重建，这时以文件为准。
    let changed = fs::read_to_string(&project.file).unwrap();
    fs::write(
        &project.file,
        changed.replace("size: 1048576", "size: 2097152"),
    )
    .unwrap();
    project.compose("up -d");
    assert_ne!(id(TREE), new);
    project.assert_reachable();
    project.compose("down");
    assert_eq!(docker(&["ps", "-aq", "--filter", "name=mt-replay"]), "");
}

/// DIFF-125：等待期间有两个带同样标签的容器，用户这时执行 `up -d`，最后仍有一个能用的。
#[test]
#[ignore = "needs a real Docker daemon"]
fn diff_125_compose_may_run_during_an_update() {
    for tag in [NEW, BROKEN] {
        let lab = Lab::new();
        let project = Project::start(&lab);
        let waiting = TREE.to_owned() + "_mediatree_prev";
        let log = std::thread::scope(|threads| {
            let update = threads.spawn(|| project.update(tag));
            let started = std::time::Instant::now();
            while !run("docker", &["inspect", &waiting]).0 {
                assert!(started.elapsed().as_secs() < 60);
            }
            project.compose("up -d");
            update.join().unwrap()
        });
        let left = docker(&[
            "ps",
            "-a",
            "--filter",
            "name=mt-replay-project-tree",
            "--format",
            "{{.Names}} {{.Image}} {{.State}}",
        ]);
        println!("{tag}: {left}\n{log}");
        assert_eq!(left.lines().count(), 1, "{tag}: {left}\n{log}");
        assert!(
            left.starts_with(&format!("{TREE} ")) && left.ends_with(" running"),
            "{tag}: {left}\n{log}"
        );
        // Compose 先做完时旧容器已经不在，照日志最后写的做；助手容器先做完时旧容器已经换回来。
        if left.contains(&image(BROKEN)) {
            let (_, command) = log
                .trim()
                .rsplit_once("只能留下新容器。请在宿主机执行：")
                .unwrap_or_else(|| panic!("{left}\n{log}"));
            let (succeeded, output) = run("dash", &["-c", command]);
            assert!(succeeded, "{command}: {output}");
        }
        if tag == BROKEN {
            assert_eq!(settings(TREE)["Config"]["Labels"]["version"], "old");
        }
        project.assert_reachable();
        project.compose("down");
    }
}

/// 测试时本机的 `latest`，结束时删掉。
struct Latest;

impl Latest {
    fn new() -> Self {
        let (exists, _) = run("docker", &["image", "inspect", &image("latest")]);
        assert!(!exists, "this would change an image of yours");
        docker(&["tag", &image(OLD), &image("latest")]);
        Self
    }

    fn id() -> String {
        docker(&["image", "inspect", "-f", "{{.Id}}", &image("latest")])
    }
}

impl Drop for Latest {
    fn drop(&mut self) {
        run("docker", &["image", "rm", &image("latest")]);
    }
}

/// DIFF-125：文件里写的是 `latest` 时，以后重建容器用的是更新后的镜像。
#[test]
#[ignore = "needs a real Docker daemon"]
fn diff_125_latest_follows_a_successful_update() {
    let lab = Lab::new();
    let _latest = Latest::new();
    let project = Project::start_with(&lab, &COMPOSE.replace("IMAGE", &image("latest")));
    let old = Latest::id();
    project.update(BROKEN);
    assert_eq!(Latest::id(), old);
    // 换过一次之后，容器的镜像名已经不是 `latest`。
    for _ in 0..2 {
        project.update(NEW);
        assert_ne!(Latest::id(), old);
        docker(&["tag", &image(NEW), &image(OLD)]);
    }
    let updated = id(TREE);
    project.compose("up -d");
    let rebuilt = id(TREE);
    assert_ne!(rebuilt, updated);
    assert_eq!(settings(TREE)["Config"]["Labels"]["version"], "new");
    project.assert_reachable();
    project.compose("up -d");
    assert_eq!(id(TREE), rebuilt);
    project.compose("down");
}

/// DIFF-137：别的服务共用 MediaTree 的网络时不更新，照给出的命令做，它也不会断网。
#[test]
#[ignore = "needs a real Docker daemon"]
fn diff_137_a_service_sharing_the_network_is_not_cut_off() {
    let lab = Lab::new();
    let guest = "  guest: { image: IMAGE, pull_policy: never, network_mode: service:tree, environment: { PORT: 81 } }\nnetworks:\n";
    let text = COMPOSE.replacen("networks:\n  mt", &format!("{guest}  mt"), 1);
    let project = Project::start_with(&lab, &text.replace("IMAGE", &image(OLD)));
    let own = Docker {
        program: "docker".to_owned(),
        socket: "/var/run/docker.sock".into(),
        processes: mt_proc::Pool::new(1),
        data: "/app/data".into(),
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (container, new) = (lab.container(TREE), image(NEW));
    let checked = own.refuse_shared_network(&container, &new);
    let message = runtime.block_on(checked).unwrap_err().message;
    assert!(
        message.contains("会断网：mt-replay-project-guest-1。"),
        "{message}"
    );
    fs::write(&project.file, text.replace("IMAGE", &image(NEW))).unwrap();
    let (_, command) = message.rsplit_once("在宿主机执行：").unwrap();
    // 测试用的镜像只在本机，不拉取。
    let command = command.replace("pull tree", "config -q");
    let (succeeded, output) = run("dash", &["-c", &command]);
    assert!(succeeded, "{command}: {output}");
    assert_eq!(settings(TREE)["Config"]["Labels"]["version"], "new");
    let page = "sleep 1; curl http://127.0.0.1/";
    let answer = docker(&["exec", "mt-replay-project-guest-1", "sh", "-c", page]);
    assert_eq!(answer, r#"{"status":"ok"}200 text/html"#);
    project.compose("down");
}

/// DIFF-138：新镜像能运行、网页打不开时，旧容器回来，设置不变，日志写明原因。
#[test]
#[ignore = "needs a real Docker daemon"]
fn diff_138_a_real_image_without_a_web_page_is_taken_back() {
    let lab = Lab::new();
    create("mt-replay", EVERY_SETTING);
    docker(&["start", "mt-replay"]);
    let (before, old) = (settings("mt-replay"), id("mt-replay"));
    let container = lab.container("mt-replay");
    create_next(&container, BROKEN);
    let log = lab.helper(&swap(&container, "mt-replay-next", &image(BROKEN)));
    assert!(log.contains("仍然不正常。网页打不开"), "{log}");
    assert!(log.ends_with("rollback finished\n"), "{log}");
    assert_eq!(id("mt-replay"), old);
    assert_same(&before, &settings("mt-replay"));
    let left = docker(&[
        "ps",
        "-a",
        "--filter",
        "name=mt-replay",
        "--format",
        "{{.Names}} {{.State}}",
    ]);
    assert_eq!(left, "mt-replay running");
}

fn without_mac(mut settings: Value) -> Value {
    for endpoint in settings["Networks"].as_object_mut().unwrap().values_mut() {
        endpoint.as_object_mut().unwrap().remove("MacAddress");
    }
    settings
}

/// DIFF-137：本机没有显卡，只创建、不启动，比较建出来的设置。
#[test]
#[ignore = "needs a real Docker daemon"]
fn diff_137_graphics_and_shared_namespaces_are_kept() {
    let lab = Lab::new();
    create("mt-replay_old", "--network mt-replay-one");
    for options in [
        "--gpus all --network host --pid host --ipc host --userns host",
        "--gpus \"device=0,1\",capabilities=compute,driver=nvidia --network none",
        "--gpus 2 --privileged --no-healthcheck --memory-swap -1 --memory 64m --cpu-quota 5000",
        "--security-opt seccomp=unconfined -p [::1]:27597:80",
        // `network_mode: service:…` 也是这样。
        "--network container:mt-replay_old",
    ] {
        create("mt-replay", options);
        let before = settings("mt-replay");
        let container = lab.container("mt-replay");
        assert_eq!(Options::of(&container).unsupported, [""; 0], "{options}");
        create_next(&container, NEW);
        assert_same(&before, &with_old_defaults(settings("mt-replay-next")));
        docker(&["rm", "-f", "-v", "mt-replay", "mt-replay-next"]);
    }
}

/// DIFF-137：拒绝更新时给出的命令真的可以照抄。
#[test]
#[ignore = "needs a real Docker daemon"]
fn diff_137_the_manual_command_works() {
    let lab = Lab::new();
    create("mt-replay", "--network mt-replay-one -e AUTH_PASS=pa$word${x -p 127.0.0.1:27597:80 --storage-opt size=1G");
    docker(&[
        "network",
        "connect",
        "--alias",
        "two",
        "mt-replay-two",
        "mt-replay",
    ]);
    let before = without_mac(settings("mt-replay"));
    let container = lab.container("mt-replay");
    assert_eq!(
        Options::of(&container).unsupported,
        ["HostConfig.StorageOpt"]
    );
    let command = manual_command(&container, &image(NEW));
    assert!(!command.contains("pa$word"), "{command}");
    // 测试用的镜像只在本机，不拉取。
    let here = lab.directory.path().display();
    let script = format!(
        "cd {here} && {}",
        command.replacen("docker pull", "true", 1)
    );
    let (succeeded, output) = run("dash", &["-c", &script]);
    assert!(succeeded, "{output}");
    let mut after = without_mac(settings("mt-replay"));
    // `--env-file` 带上了全部环境变量，包括旧镜像自带的。
    after["Config"]["Labels"]["version"] = json!("old");
    after["HostConfig"]["StorageOpt"] = before["HostConfig"]["StorageOpt"].clone();
    assert_same(&before, &after);
}
