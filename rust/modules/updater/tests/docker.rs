//! 完整镜像更新从请求到换容器的全过程，`docker` 是假的，脚本由 dash 真的执行。
//!
//! 逐条覆盖 `CLAUDE.md`“Full-image rebuild fidelity”，生成的命令与脚本另由 `src/docker/tests.rs` 对照金标。

mod support;

use std::fs;

use sdk::testkit::{eventually, Reply, TestApp};
use serde_json::{json, Value};
use support::{detail, text, FakeDocker, Package, Rig};
use updater::Updater;

const SECRET: &str = "s3cr3t with 'quotes'";
const IMAGE: &str = "zasenjc/mediatree:1.2.00";

/// 用到了每一项设置的容器。
fn container(rig: &Rig) -> Value {
    let mount = |kind: &str, name: &str, source: &str, destination: &str, mode: &str| {
        json!({ "Type": kind, "Name": name, "Source": source, "Destination": destination,
                "Mode": mode, "RW": mode != "ro" })
    };
    let data = rig.environment.data.to_str().unwrap();
    json!({
        "Name": "/mediatree", "Image": "sha256:0ld",
        "Config": {
            "User": "1000:1000", "StopTimeout": 30,
            "Env": ["BUILT_IN=1", "AUTH_USER=admin", format!("AUTH_PASS={SECRET}"), "COMPOSE_FILE=/compose.yml"],
            "Labels": { "version": "1.1.01", "owner": "home" },
        },
        "HostConfig": {
            "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "27580" }] },
            "RestartPolicy": { "Name": "unless-stopped" }, "NetworkMode": "media_net",
            "Privileged": true, "CapAdd": ["SYS_NICE"], "GroupAdd": ["video", 992],
            "SecurityOpt": ["no-new-privileges:true"], "Init": true,
            "LogConfig": { "Type": "local", "Config": { "max-size": "10m" } },
            "Devices": [{ "PathOnHost": "/dev/dri", "PathInContainer": "/dev/dri", "CgroupPermissions": "rwm" }],
            "ExtraHosts": ["nas:10.0.0.2"],
        },
        "Mounts": [
            mount("volume", "mediatree_data", "/var/lib/docker/volumes/x", data, "z"),
            mount("bind", "", "/host/movies", "/media/movies", "ro"),
            mount("volume", "", "/var/lib/docker/volumes/y", "/anonymous", ""),
            mount("bind", "", "/tmp/old.yml", "/compose.yml", ""),
            mount("bind", "", "/var/run/docker.sock", rig.environment.docker_socket.to_str().unwrap(), ""),
        ],
        "NetworkSettings": { "Networks": { "media_net": {}, "proxy": { "Aliases": ["tree"] } } },
    })
}

fn managed_by_compose(rig: &Rig) -> Value {
    let mut container = container(rig);
    container["Config"]["Labels"] = json!({
        "com.docker.compose.project": "media", "com.docker.compose.service": "tree",
    });
    container
}

async fn update(app: &TestApp<Updater>) -> Reply {
    let body = json!({ "version": "v1.2.00", "mode": "docker-image" });
    app.post("/api/update/perform", body).await
}

/// 上次中断留下的容器删掉之前不接受新的更新，否则可能删掉刚建好的。
async fn update_when_clean(app: &TestApp<Updater>) -> Reply {
    loop {
        let reply = update(app).await;
        if reply.status != 409 {
            return reply;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

async fn prepared(container: impl FnOnce(&Rig) -> Value) -> (Rig, FakeDocker) {
    let mut rig = Rig::new("1.1.01").await;
    let inspected = container(&rig);
    let docker = FakeDocker::install(&mut rig, &inspected);
    (rig, docker)
}

/// 数据目录里的文件、响应和状态都不含密码。
fn assert_secret_is_hidden(rig: &Rig, reply: &Reply) {
    let mut shown = reply.text().to_owned();
    for entry in fs::read_dir(rig.updates()).unwrap() {
        shown += &fs::read_to_string(entry.unwrap().path()).unwrap();
    }
    assert!(
        !shown.contains("s3cr3t") && !shown.contains("hunter2"),
        "{shown}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_container_is_replaced_with_all_its_settings() {
    let (rig, docker) = prepared(container).await;
    let reply = update(&rig.app().await).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        reply.json(),
        json!({ "ok": true, "message": "已更新到 1.2.00，容器正在重启...",
                "version": "1.2.00", "update_type": "docker-image" })
    );
    let status = rig.status();
    assert_eq!(status["status"], "restarting");
    assert_eq!(
        status["message"],
        "正在执行 Docker 容器替换，服务将短暂重启..."
    );
    eventually("the helper finishes", || {
        !docker.read("finished").is_empty()
    })
    .await;

    let data = rig.environment.data.display();
    let socket = rig.environment.docker_socket.display();
    let create = [
        "create --name mediatree_mediatree_next --restart unless-stopped -p 127.0.0.1:27580:80",
        &format!("-v mediatree_data:{data}:z -v /host/movies:/media/movies:ro"),
        &format!("-v /var/run/docker.sock:{socket}"),
        &format!("-e AUTH_USER=admin -e AUTH_PASS={SECRET}"),
        "--network media_net --privileged --cap-add SYS_NICE --user 1000:1000",
        "--group-add video --group-add 992 --security-opt no-new-privileges:true --init",
        "--stop-timeout 30 --device /dev/dri:/dev/dri --add-host nas:10.0.0.2",
        &format!("--log-driver local --log-opt max-size=10m -l owner=home {IMAGE}"),
    ]
    .join(" ");
    let calls = docker.calls();
    let position = |call: &str| {
        let found = calls.iter().position(|made| made == call);
        found.unwrap_or_else(|| panic!("{call} is not in {calls:#?}"))
    };
    let order = [
        &format!("pull {IMAGE}"),
        &create,
        "network connect --alias tree proxy mediatree_mediatree_next",
        "helper",
        "stop mediatree",
        "rename mediatree mediatree_mediatree_prev",
        "rename mediatree_mediatree_next mediatree",
        "start mediatree",
        "inspect -f {{.State.Running}} {{.RestartCount}} mediatree",
    ]
    .map(position);
    assert!(order.is_sorted(), "{calls:#?}");
    assert_eq!(calls.last().unwrap(), "rm -f mediatree_mediatree_prev");

    // 数据卷也挂进了助手容器，日志写在用户能找到的地方。
    let helper = docker.read("helper");
    let mounts = [
        "/var/run/docker.sock:/var/run/docker.sock",
        "mediatree_data:/out",
        "docker:cli",
    ];
    assert_eq!(
        helper
            .lines()
            .filter(|line| *line != "-v")
            .collect::<Vec<_>>(),
        mounts
    );
    let log = docker.read("out/updates/docker-update.log");
    assert!(log.contains("new container stayed up"));
    // DIFF-138：换容器的脚本里没有密码，`docker inspect` 助手容器也看不到。
    assert!(!docker.read("script").contains("s3cr3t"));
    assert_secret_is_hidden(&rig, &reply);
    let logs = status["logs"].to_string();
    assert!(
        logs.contains("AUTH_PASS=***") && logs.contains("docker create"),
        "{logs}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_container_that_does_not_stay_up_is_rolled_back() {
    for (fault, value, reason) in [
        ("state", "false 0", "新容器启动后自己退出了"),
        ("state", "true 2", "新容器反复重启"),
        ("start_exit", "1", "新容器启动不了"),
        ("page", "000 ", "网页打不开"),
        ("front", "404 text/plain", "首页打不开"),
    ] {
        let (rig, docker) = prepared(container).await;
        docker.set(fault, value);
        assert_eq!(update(&rig.app().await).await.status, 200);
        eventually("the helper finishes", || {
            !docker.read("finished").is_empty()
        })
        .await;
        let calls = docker.calls();
        let last = [
            "rename mediatree mediatree_mediatree_next",
            "rename mediatree_mediatree_prev mediatree",
            "start mediatree",
            "container inspect mediatree",
            "rm -f mediatree_mediatree_next",
        ];
        assert_eq!(calls[calls.len() - last.len()..], last, "{fault}");

        // 旧容器重新启动后如实报告。
        let outcome = "updates/docker-update.result";
        fs::copy(
            docker.directory.join("out").join(outcome),
            rig.environment.data.join(outcome),
        )
        .unwrap();
        let app = rig.app().await;
        let status = app.get("/api/update/status").await.json();
        assert_eq!(status["status"], "error");
        let message = text(&status["message"]);
        let start = "完整镜像更新未生效，服务仍运行 1.1.01。容器已回滚到旧版本，原因：";
        assert!(message.starts_with(start), "{message}");
        assert!(message.contains(reason), "{message}");
        assert!(message.ends_with("。详情见 data/updates/docker-update.log。"));
    }
}

/// DIFF-125：Compose 建的容器也一样换，失败时原来的容器回来，标签让 Compose 仍然认得它。
#[tokio::test(flavor = "multi_thread")]
async fn diff_125_a_compose_project_gets_its_old_container_back() {
    for (page, last) in [
        (
            r#"{"status":"ok"}200 application/json"#,
            "rm -f mediatree_mediatree_prev",
        ),
        ("000 ", "rm -f mediatree_mediatree_next"),
    ] {
        let (rig, docker) = prepared(managed_by_compose).await;
        docker.set("page", page);
        let reply = update(&rig.app().await).await;
        assert_eq!(reply.status, 200, "{}", reply.text());
        eventually("the helper finishes", || {
            !docker.read("finished").is_empty()
        })
        .await;
        let calls = docker.calls();
        let create = calls
            .iter()
            .find(|call| call.starts_with("create "))
            .unwrap();
        for part in [
            "--name mediatree_mediatree_next ",
            "-l com.docker.compose.project=media ",
            "-l com.docker.compose.service=tree ",
        ] {
            assert!(create.contains(part), "{create}");
        }
        assert!(!calls.iter().any(|call| call.starts_with("compose")));
        assert_eq!(calls.last().unwrap(), last);
        assert_secret_is_hidden(&rig, &reply);
    }
}

/// DIFF-125：Python 等助手容器做完才回答，而助手容器会先停掉正在回答的容器。
#[tokio::test(flavor = "multi_thread")]
async fn diff_125_the_answer_does_not_wait_for_the_helper() {
    let (rig, docker) = prepared(container).await;
    let app = rig.app().await;
    assert_eq!(update(&app).await.status, 200);
    assert!(docker.calls().contains(&"helper".to_owned()));
    // 助手容器还要观察新容器一段时间。
    assert_eq!(docker.read("finished"), "");
    eventually("the helper finishes", || {
        !docker.read("finished").is_empty()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_replaced_when_a_step_before_fails() {
    for (fault, expected, message) in [
        ("pull_exit", 502, "镜像拉取失败"),
        ("create_exit", 500, "无法创建新版本容器，当前服务未受影响。"),
        ("helper_exit", 500, "无法启动更新助手容器"),
        ("inspect.json", 500, "Cannot inspect running container."),
    ] {
        let (rig, docker) = prepared(container).await;
        docker.set(fault, "1");
        let app = rig.app().await;
        let reply = update(&app).await;
        assert_eq!(reply.status, expected, "{}", reply.text());
        assert!(detail(&reply).contains(message), "{}", detail(&reply));
        let status = rig.status();
        assert_eq!(status["status"], "error");
        assert_eq!(status["message"], detail(&reply));
        let touched = |call: &String| {
            let harmless = [
                "inspect", "image", "ps", "pull", "create", "network", "helper",
            ];
            let unused = call == "rm -f mediatree_mediatree_next";
            !unused && !harmless.iter().any(|start| call.starts_with(start))
        };
        assert!(!docker.calls().iter().any(touched), "{fault}");
        assert_secret_is_hidden(&rig, &reply);
        // 失败之后可以重试。
        docker.set("pull_exit", "0");
        docker.set("helper_exit", "0");
        docker.set("create_exit", "0");
        docker.set("inspect.json", &json!([container(&rig)]).to_string());
        assert_eq!(update(&app).await.status, 200, "{fault}");
    }
}

/// DIFF-137：有保留不了的设置就不更新，镜像也不拉取，并告诉用户手动更新的命令。
#[tokio::test(flavor = "multi_thread")]
async fn diff_137_a_container_with_unknown_settings_is_left_alone() {
    for compose in [false, true] {
        let (rig, docker) = prepared(|rig| {
            let mut settings = if compose {
                managed_by_compose(rig)
            } else {
                container(rig)
            };
            settings["HostConfig"]["StorageOpt"] = json!({ "size": "1G" });
            settings
        })
        .await;
        let reply = update(&rig.app().await).await;
        assert_eq!(reply.status, 409, "{}", reply.text());
        let message = detail(&reply);
        assert!(
            message.contains("HostConfig.StorageOpt。为了不丢掉它们，没有开始更新"),
            "{message}"
        );
        let command = if compose {
            "docker compose -p media"
        } else {
            "docker pull zasenjc/mediatree:1.2.00"
        };
        assert!(message.contains(command), "{message}");
        assert_eq!(rig.status()["message"], message);
        let calls = docker.calls();
        assert!(
            calls.iter().all(|call| call.contains("inspect")),
            "{calls:#?}"
        );
        assert_secret_is_hidden(&rig, &reply);
    }
}

/// DIFF-137：别的容器共用 MediaTree 的网络时不更新，否则它们会断网。
#[tokio::test(flavor = "multi_thread")]
async fn diff_137_containers_sharing_the_network_are_not_cut_off() {
    for (compose, advice) in [
        (
            true,
            "docker compose -p media pull tree && docker compose -p media up -d",
        ),
        (
            false,
            "再重建这些容器：docker pull zasenjc/mediatree:1.2.00",
        ),
    ] {
        let (rig, docker) = prepared(|rig| {
            let mut own = if compose {
                managed_by_compose(rig)
            } else {
                container(rig)
            };
            own["Id"] = json!("0123");
            own
        })
        .await;
        docker.set(
            "network_modes",
            "bridge /a\ncontainer:0123 /vpn\ncontainer:012 /b\ncontainer:0123 /dns\n",
        );
        let reply = update(&rig.app().await).await;
        assert_eq!(reply.status, 409, "{}", reply.text());
        let message = detail(&reply);
        assert!(
            message.contains("会断网：vpn、dns。所以没有开始更新"),
            "{message}"
        );
        assert!(message.contains(advice), "{message}");
        assert!(!docker.calls().iter().any(|call| call.starts_with("pull")));
    }
}

/// DIFF-137：共用别的容器的网络时，主机名会指向那个容器，不能把它换成 MediaTree。
#[tokio::test(flavor = "multi_thread")]
async fn diff_137_another_container_is_never_replaced() {
    let (rig, docker) = prepared(|rig| {
        let mut other = container(rig);
        other["Mounts"] = json!([]);
        other
    })
    .await;
    let reply = update(&rig.app().await).await;
    assert_eq!(reply.status, 500, "{}", reply.text());
    assert!(docker
        .calls()
        .iter()
        .all(|call| call.starts_with("inspect")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_docker_is_explained() {
    let (mut rig, _docker) = prepared(container).await;
    rig.environment.docker = "/nonexistent/docker".to_owned();
    let reply = update(&rig.app().await).await;
    assert_eq!(reply.status, 500);
    assert!(detail(&reply).contains("当前镜像未包含 Docker CLI"));

    fs::remove_file(&rig.environment.docker_socket).unwrap();
    let reply = update_when_clean(&rig.app().await).await;
    assert_eq!(reply.status, 500);
    assert!(detail(&reply).contains("当前容器未挂载 Docker socket"));
}

/// 镜像更新后旧的应用包不再被选用，有效版本是镜像的。
#[tokio::test(flavor = "multi_thread")]
async fn success_is_reported_by_the_new_container() {
    let (rig, docker) = prepared(container).await;
    assert_eq!(update(&rig.app().await).await.status, 200);
    eventually("the helper finishes", || {
        !docker.read("finished").is_empty()
    })
    .await;
    Package::new("1.2.00").unpack(&rig.environment.locations.base);
    let app = rig.app().await;
    let status = app.get("/api/update/status").await.json();
    assert_eq!(status["status"], "success");
    assert_eq!(status["version"], "1.2.00");
}

/// 换容器之后的 `status.json` 和助手容器留下的结果。
fn after_the_swap(rig: &Rig, status: &str, outcome: &str) {
    let status = json!({ "status": status, "version": "1.2.00", "update_type": "docker-image" });
    fs::write(rig.updates().join("status.json"), status.to_string()).unwrap();
    fs::write(rig.updates().join("docker-update.result"), outcome).unwrap();
}

/// DIFF-138：助手容器确认之前，新容器只说正在确认，也不开始别的更新。
#[tokio::test(flavor = "multi_thread")]
async fn diff_138_success_is_reported_when_the_helper_is_done() {
    // 新容器在等待期间重启过时，状态已经是 `verifying`。
    for before in ["restarting", "verifying"] {
        let rig = Rig::new("1.2.00").await;
        after_the_swap(&rig, before, "watching\n");
        let outcome = rig.updates().join("docker-update.result");
        let helper = tokio::spawn(async move {
            loop {
                let file = fs::File::options().append(true).open(&outcome).unwrap();
                file.set_modified(std::time::SystemTime::now()).unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });
        let app = rig.app().await;
        for _ in 0..2 {
            let status = app.get("/api/update/status").await.json();
            assert_eq!(
                (&status["status"], &status["version"]),
                (&json!("verifying"), &json!("1.2.00"))
            );
            assert!(text(&status["message"]).contains("会自动换回旧版本"));
            assert_eq!(update(&app).await.status, 409);
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        helper.abort();
        let _ = helper.await;
        fs::write(rig.updates().join("docker-update.result"), "done\n").unwrap();
        eventually("the result", || rig.status()["status"] == "success").await;
        assert_eq!(rig.status()["message"], "更新已完成。");
        assert_ne!(update(&app).await.status, 409);
    }
}

/// DIFF-138：助手容器在等待时断电，不会再有结果，也不会再换回去。
#[tokio::test(flavor = "multi_thread")]
async fn diff_138_a_helper_that_is_gone_is_not_waited_for() {
    let rig = Rig::new("1.2.00").await;
    after_the_swap(&rig, "restarting", "watching\n");
    let _app = rig.app().await;
    eventually("the end of the wait", || {
        rig.status()["status"] == "success"
    })
    .await;
}

/// DIFF-138：等待确认时断电，新版本又有模块坏了，不能说更新已完成。
#[tokio::test(flavor = "multi_thread")]
async fn diff_138_an_interrupted_update_that_does_not_work_says_how_to_go_back() {
    let mut rig = Rig::new("1.2.00").await;
    let program = rig.environment.locations.app.join("bin/mt-host");
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    let answers = |commands: &str| {
        fs::write(&program, format!("#!/bin/sh\n{commands}\n")).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        fs::set_permissions(&program, mode).unwrap();
    };
    after_the_swap(&rig, "restarting", "watching\n");
    let log = "如果更新中断后服务没有恢复，请在宿主机执行：\n旧的命令\nx\n\
               如果更新中断后服务没有恢复，请在宿主机执行：\n换回的命令\nnew container created\n";
    fs::write(rig.updates().join("docker-update.log"), log).unwrap();
    // 先还在启动，然后坏了。
    let seen = rig.updates().join("seen");
    answers(&format!(
        "[ -e {0} ] && {{ echo catalog; echo 'catalog 反复启动失败：a'; exit 4; }}; touch {0}; exit 3",
        seen.display()
    ));
    let app = rig.app().await;
    eventually("the verdict", || rig.status()["status"] == "error").await;
    let message = "更新过程被打断，没能自动换回旧版本。新版本不正常：catalog 反复启动失败：a。要换回旧版本，请在宿主机执行：换回的命令";
    assert_eq!(rig.status()["message"], message);
    drop(app);

    // 重启后仍然不正常。
    let status = rig.app().await.get("/api/update/status").await.json();
    assert_eq!(status["message"], message);

    // 重启后好了。
    answers("exit 0");
    let app = rig.app().await;
    eventually("the recovery", || rig.status()["status"] == "success").await;
    drop(app);

    // 用户照着命令换回了旧容器。
    after_the_swap(&rig, "error", "stuck\n");
    rig.environment.locations.base = rig.environment.data.join("older");
    Package::new("1.1.01").unpack(&rig.environment.locations.base);
    rig.environment.locations.app = rig.environment.locations.base.clone();
    let status = rig.app().await.get("/api/update/status").await.json();
    assert!(text(&status["message"]).contains("服务仍运行 1.1.01"));
}

/// 更新成功之后，用户又用旧镜像重建了容器。
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_no_longer_runs_is_not_called_done() {
    for (running, shown) in [
        ("1.2.00", "success"),
        ("1.1.01", "idle"),
        ("1.3.00", "idle"),
    ] {
        let rig = Rig::new(running).await;
        let done = json!({ "status": "success", "version": "1.2.00", "message": "更新已完成。",
                           "update_type": "docker-image" });
        fs::write(rig.updates().join("status.json"), done.to_string()).unwrap();
        let status = rig.app().await.get("/api/update/status").await.json();
        assert_eq!(status["status"], shown, "{running}");
        assert_eq!(status["message"] == "", shown == "idle");
    }
}

/// DIFF-125、DIFF-138：还要用户做的事说到下次启动为止，那时可能已经做完了。
#[tokio::test(flavor = "multi_thread")]
async fn diff_138_what_is_left_to_the_user_is_said_once() {
    let rig = Rig::new("1.2.00").await;
    after_the_swap(&rig, "verifying", "done\n请改 Compose 文件。\n");
    for expected in ["更新已完成。请改 Compose 文件。", "更新已完成。"] {
        let status = rig.app().await.get("/api/update/status").await.json();
        assert_eq!(status["status"], "success");
        assert_eq!(status["version"], "1.2.00");
        assert_eq!(status["message"], expected);
    }

    let mut rig = Rig::new("1.2.00").await;
    after_the_swap(&rig, "verifying", "stuck\n原因：a。请执行 b\n");
    for _ in 0..2 {
        let status = rig.app().await.get("/api/update/status").await.json();
        assert_eq!(status["status"], "error", "{status}");
        let message = text(&status["message"]);
        assert!(
            message.ends_with("没法自动换回。原因：a。请执行 b"),
            "{message}"
        );
    }
    // 用户照着做了，文件里写的是旧版本。
    rig.environment.locations.base = rig.environment.data.join("older");
    Package::new("1.1.01").unpack(&rig.environment.locations.base);
    rig.environment.locations.app = rig.environment.locations.base.clone();
    let status = rig.app().await.get("/api/update/status").await.json();
    assert_eq!(status["status"], "error");
    assert!(text(&status["message"]).contains("服务仍运行 1.1.01"));
    assert!(!rig.updates().join("docker-update.result").exists());
}

/// DIFF-138：新容器可能已经报告过成功，然后才被换回来。原因里可能有任何内容。
#[tokio::test(flavor = "multi_thread")]
async fn diff_138_the_old_container_tells_why_it_is_back() {
    // 更新到同一个版本号的镜像时，版本号说明不了换没换成。
    for running in ["1.1.01", "1.2.00"] {
        for before in ["restarting", "verifying", "success"] {
            let rig = Rig::new(running).await;
            after_the_swap(&rig, before, "rolled back\nscan 无法启动：a\n  b。\n");
            for _ in 0..2 {
                let status = rig.app().await.get("/api/update/status").await.json();
                assert_eq!(status["status"], "error", "{status}");
                assert_eq!(
                    status["message"],
                    format!("完整镜像更新未生效，服务仍运行 {running}。容器已回滚到旧版本，原因：scan 无法启动：a b。详情见 data/updates/docker-update.log。")
                );
            }
            // 以后的应用包更新与它无关。
            assert!(!rig.updates().join("docker-update.result").exists());
        }
    }
}

/// DIFF-127：换成旧镜像没有成功，或应用包比要换的镜像新时，Python 会报告成功。
#[tokio::test(flavor = "multi_thread")]
async fn diff_127_an_image_that_was_not_replaced_is_a_failure() {
    for (image, package, chosen) in [("1.2.00", "", "1.1.09"), ("1.1.00", "1.1.12", "1.1.10")] {
        let mut rig = Rig::new(image).await;
        if !package.is_empty() {
            rig.run_package(package);
        }
        let restarting = json!({
            "status": "restarting", "version": chosen, "update_type": "docker-image",
        });
        fs::write(rig.updates().join("status.json"), restarting.to_string()).unwrap();
        for _ in 0..2 {
            let app = rig.app().await;
            let status = app.get("/api/update/status").await.json();
            assert_eq!(status["status"], "error", "{status}");
            assert_eq!(status["version"], chosen);
            assert!(text(&status["message"]).starts_with("完整镜像更新未生效"));
        }
    }
}

/// DIFF-138：断电留下的新容器与旧容器标签相同，`docker compose up` 可能留下它而删掉旧容器。
#[tokio::test(flavor = "multi_thread")]
async fn diff_138_a_container_left_by_a_power_cut_is_removed() {
    let labels = json!({
        "com.docker.compose.project": "media", "com.docker.compose.service": "tree",
        "version": "1.2.00",
    });
    let mut foreign = labels.clone();
    foreign["com.docker.compose.project"] = json!("other");
    for (before, state, labels, removed) in [
        ("restarting", "created", &labels, true),
        ("installing", "created", &labels, true),
        ("error", "created", &labels, true),
        ("success", "created", &labels, false),
        ("restarting", "exited", &labels, false),
        ("restarting", "created", &foreign, false),
    ] {
        let (rig, docker) = prepared(managed_by_compose).await;
        let left = json!([{
            "Name": "/mediatree_mediatree_next", "State": { "Status": state },
            "Config": { "Labels": labels },
        }]);
        docker.set("next.json", &left.to_string());
        let status =
            json!({ "status": before, "version": "1.2.00", "update_type": "docker-image" });
        fs::write(rig.updates().join("status.json"), status.to_string()).unwrap();
        assert_eq!(update_when_clean(&rig.app().await).await.status, 200);
        let calls = docker.calls();
        let pulled = calls.iter().position(|call| call.starts_with("pull"));
        let found = calls[..pulled.unwrap()].contains(&"rm mediatree_mediatree_next".to_owned());
        assert_eq!(found, removed, "{before} {state} {labels}: {calls:#?}");
    }
}

/// 拉取镜像时进程被杀，容器还没有动过，重启后可以重来。
#[tokio::test(flavor = "multi_thread")]
async fn an_update_interrupted_while_pulling_can_be_repeated() {
    let (rig, _docker) = prepared(container).await;
    let before =
        json!({ "status": "downloading", "version": "1.2.00", "update_type": "docker-image" });
    fs::write(rig.updates().join("status.json"), before.to_string()).unwrap();
    let app = rig.app().await;
    let status = app.get("/api/update/status").await.json();
    assert_eq!(status["status"], "error");
    assert!(text(&status["message"]).contains("更新在完成前中断"));
    assert_eq!(update_when_clean(&app).await.status, 200);
}
