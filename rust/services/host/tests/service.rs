//! The real `mt-host` binary with stand-ins for the programs it starts.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use host::hotswap::process::internal_call;
use serde_json::json;

const STAND_IN: &str = "stand_in_for_a_module";

/// Not a test: the scripts written by [`program`] run this binary with only this case.
#[tokio::test(flavor = "multi_thread")]
async fn stand_in_for_a_module() {
    use axum::routing::{get, post};
    let Ok(socket) = std::env::var("MT_SOCKET") else {
        return;
    };
    let id = std::env::var("MT_MODULE_ID").expect("id");
    if matches!(&*id, "catalog" | "updater") {
        // One program that ends when asked to and one that does not, run like `ffmpeg` is.
        let data = std::env::var("MT_DATA_DIR").expect("data directory");
        for commands in ["exec sleep 300", "trap '' TERM; sleep 300; sleep 300"] {
            let record = format!("echo {id} $$ >> \"{data}/programs\"; {commands}");
            let program = mt_proc::Spec::new("/bin/sh", ["-c", &record]).with_timeout(None);
            tokio::spawn(async move { mt_proc::Pool::new(1).run(program).await });
        }
    }
    // With the checks of the real modules.
    let endpoint = mt_ipc::Endpoint::new(&socket).expect("address");
    let listener = mt_ipc::bind(&endpoint, false).expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let listener = tokio::net::UnixListener::from_std(listener).expect("listener");
    let app = axum::Router::new()
        .route("/internal/ready", get(|| async { "ok" }))
        .route("/cmd/admin.migrate", post(|| async { "{}" }));
    axum::serve(listener, app).await.expect("serve");
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write");
}

fn script(path: &Path, commands: &str) {
    write(path, &format!("#!/bin/sh\n{commands}"));
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// A program that records its environment, leaves an orphan behind and then serves.
fn program(path: &Path) {
    let stand_in = std::env::current_exe().expect("exe");
    let commands = format!(
        "env > \"$MT_DATA_DIR/env.$MT_MODULE_ID\"\n\
         (sleep 0.1 & echo $! >> \"$MT_DATA_DIR/orphans\")\n\
         echo \"$MT_MODULE_ID $$\" >> \"$MT_DATA_DIR/started\"\n\
         exec '{}' --exact {STAND_IN}\n",
        stand_in.display()
    );
    script(path, &commands);
}

/// With a broken module, which no other may suffer from.
fn application(root: &Path, version: &str) {
    write(&root.join("modules/broken/module.json"), "{");
    write(&root.join("VERSION"), version);
    write(&root.join("frontend/dist/index.html"), "");
    let host = root.join("bin/mt-host");
    std::fs::create_dir_all(host.parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mt-host"), host).expect("link");
    for name in ["mt-storaged", "mt-gateway", "mt-plugin-runner"] {
        program(&root.join("bin").join(name));
    }
    for id in ["catalog", "updater"] {
        let folder = root.join("modules").join(id);
        program(&folder.join(format!("bin/mod-{id}")));
        let modules = concat!(env!("CARGO_MANIFEST_DIR"), "/../../modules");
        let manifest = Path::new(modules).join(id).join("module.json");
        std::fs::copy(manifest, folder.join("module.json")).expect("manifest");
    }
    let plugin = json!({ "schema": 1, "id": "demo", "kind": "wasm-plugin",
                         "version": "1.2.00", "entry": "plugin_demo.wasm" });
    write(&root.join("plugins/demo/plugin.json"), &plugin.to_string());
    write(&root.join("plugins/demo/plugin_demo.wasm"), "");
}

struct Host {
    process: Child,
    data: PathBuf,
}

impl Host {
    /// With its sockets in a directory that is open to everybody.
    fn start(dir: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mt-host"));
        Self::spawn(dir, command.env("MT_RUN_ROOT", "/tmp"))
    }

    fn spawn(dir: &Path, command: &mut Command) -> Self {
        let data = dir.join("data");
        std::fs::create_dir_all(&data).expect("mkdir");
        let errors = std::fs::File::create(dir.join("stderr")).expect("stderr");
        let process = command
            .env("MEDIATREE_BASE_DIR", dir.join("app"))
            .env("DATA_DIR", &data)
            .env("MT_LISTEN", "127.0.0.1:39160")
            .env("TZ", "XXX-13:45")
            .env("TMDB_ACCESS_TOKEN", "do-not-pass-on")
            .stdin(Stdio::null())
            .stderr(errors)
            .spawn()
            .expect("mt-host");
        Self { process, data }
    }

    /// The modules started so far, in order, with their pids.
    fn started(&self) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(self.data.join("started")).unwrap_or_default();
        text.lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(id, pid)| (id.to_string(), pid.to_string()))
            .collect()
    }

    /// The pid of `id` once it has been started `times` times.
    fn wait_for(&self, id: &str, times: usize) -> String {
        wait(id, Duration::from_secs(20), || {
            let mut started = self.started();
            started.retain(|(started, _)| started == id);
            started.get(times - 1).map(|(_, pid)| pid.clone())
        })
    }

    /// Waits until the first process of every module has opened its socket. Returns the
    /// directory of the sockets.
    fn wait_until_ready(&self) -> PathBuf {
        for id in ["storaged", "catalog", "updater", "gateway"] {
            let ready = format!("{id}@1：starting → ready");
            wait(&ready, Duration::from_secs(20), || {
                let log = std::fs::read_to_string(self.data.join("logs/mediatree.log"));
                log.ok().filter(|log| log.contains(&ready))
            });
        }
        let socket = PathBuf::from(self.environment("gateway", "MT_SOCKET"));
        socket.ancestors().nth(2).expect("directory").to_path_buf()
    }

    /// What `id` was started with last.
    fn environment(&self, id: &str, name: &str) -> String {
        let file = self.data.join(format!("env.{id}"));
        let all = std::fs::read_to_string(file).expect("environment");
        let mut values = all.lines().filter_map(|line| line.split_once('='));
        let found = values.find(|(key, _)| *key == name);
        found
            .map(|(_, value)| value.to_string())
            .unwrap_or_default()
    }

    /// Asks for a restart in the name of `id`.
    fn restart(&self, id: &str) -> u16 {
        let name = format!("{id}@{}", self.environment(id, "MT_GEN"));
        let socket = self.environment(id, "MT_HOST_SOCKET");
        let token = self.environment(id, "MT_INTERNAL_TOKEN");
        let asked = internal_call(
            Path::new(&socket),
            "POST",
            "/internal/restart",
            Some(&name),
            &token,
            Some(r#"{"reason":"update"}"#),
            Duration::from_secs(5),
        );
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(asked).expect("answer").status
    }

    fn releases(&self, name: &str) -> PathBuf {
        self.data.join("releases").join(name)
    }

    fn release(&self, name: &str) -> String {
        std::fs::read_to_string(self.releases(name)).unwrap_or_default()
    }

    /// Installs a version the way the updater does. Its `mt-host` runs `commands`, or is
    /// the real one.
    fn install(&self, version: &str, commands: Option<&str>) {
        let dir = self.releases(version);
        application(&dir, version);
        std::fs::remove_dir_all(dir.join("modules/broken")).expect("remove");
        let platform = match std::env::consts::ARCH {
            "aarch64" => "linux-arm64",
            _ => "linux-amd64",
        };
        let manifest = json!({ "base_api": 2, "platform": platform });
        write(&dir.join("manifest.json"), &manifest.to_string());
        if let Some(commands) = commands {
            let program = dir.join("bin/mt-host");
            std::fs::remove_file(&program).expect("remove");
            script(&program, commands);
        }
        for record in ["starting", "failed"] {
            let _ = std::fs::remove_file(self.releases(record));
        }
        write(&self.releases("previous"), &self.release("current"));
        write(&self.releases("current"), version);
    }

    fn stop(&mut self) -> std::process::ExitStatus {
        let sent = Command::new("kill")
            .arg(self.process.id().to_string())
            .status();
        assert!(sent.expect("kill").success());
        wait("the host to exit", Duration::from_secs(10), || {
            self.process.try_wait().expect("wait")
        })
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // The supervisor notices, and ends what it started.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn wait<T>(what: &str, limit: Duration, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn runs(pid: &str) -> bool {
    Path::new("/proc").join(pid).exists()
}

#[test]
fn the_host_runs_an_application_from_start_to_stop() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    let started = wait("every process", Duration::from_secs(20), || {
        let started = host.started();
        (started.len() >= 5).then_some(started)
    });
    // Modules need the writer and the public server needs the modules. What does not need
    // each other starts at the same time.
    let ids: Vec<&str> = started.iter().map(|(id, _)| id.as_str()).collect();
    let mut modules = ids.clone();
    modules.retain(|id| *id != "plugin-demo");
    modules[1..3].sort_unstable();
    assert_eq!(modules, ["storaged", "catalog", "updater", "gateway"]);
    assert_eq!(ids[0], "storaged");
    let sockets = host.wait_until_ready();
    assert_eq!(sockets.parent(), Some(Path::new("/tmp")));
    assert!(sockets.is_dir());

    let environment = |id: &str| {
        std::fs::read_to_string(host.data.join(format!("env.{id}"))).expect("environment")
    };
    for id in ids {
        assert!(!environment(id).contains("do-not-pass-on"), "{id}");
        assert_eq!(
            environment(id).contains("MT_INTERNAL_ROOT="),
            matches!(id, "storaged" | "gateway"),
            "{id}"
        );
    }
    let app = dir.path().join("app");
    let gateway = environment("gateway");
    assert!(gateway.contains("MT_LISTEN=127.0.0.1:39160\n"));
    assert!(gateway.contains(&format!("MT_DIST_DIR={}/frontend/dist\n", app.display())));
    let plugin = environment("plugin-demo");
    let folder = app.join("plugins/demo");
    assert!(plugin.contains(&format!(
        "MT_PLUGIN_MANIFEST={}/plugin.json\n",
        folder.display()
    )));
    assert!(plugin.contains("MT_PLUGIN_ORIGIN=builtin\n"));

    let orphans = std::fs::read_to_string(host.data.join("orphans")).expect("orphans");
    for orphan in orphans.lines() {
        wait(
            "the orphan to be collected",
            Duration::from_secs(10),
            || (!runs(orphan)).then_some(()),
        );
    }

    assert!(host.stop().success());
    for (id, pid) in started {
        assert!(!runs(&pid), "{id} is still running");
    }
    let log = std::fs::read_to_string(host.data.join("logs/mediatree.log")).expect("log");
    assert!(log.contains("模块 broken 不启动"), "{log}");
    assert!(!sockets.exists());

    // In the user's time zone, and the same for `docker logs`.
    let zone = jiff::tz::TimeZone::posix("XXX-13:45").expect("zone");
    let printed = std::fs::read_to_string(dir.path().join("stderr")).expect("stderr");
    for line in log.lines() {
        let time = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M:%S", &line[..19]);
        let time = zone.to_timestamp(time.expect("time")).expect("time");
        let age = jiff::Timestamp::now().duration_since(time).as_secs();
        assert!((0..60).contains(&age), "{line}");
        assert!(printed.contains(line), "{line}");
    }
    let first = printed.lines().next().expect("the launcher's line");
    assert!(first.contains(" [INFO] host: 启动 "), "{first}");
}

#[test]
fn programs_of_a_module_do_not_outlive_it() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    host.wait_for("gateway", 1);
    let record = host.data.join("programs");
    let programs = |of: &str| {
        wait("the programs", Duration::from_secs(10), || {
            let text = std::fs::read_to_string(&record).unwrap_or_default();
            let found = text.lines().filter_map(|line| line.split_once(' '));
            let found = found.filter(|(id, _)| *id == of);
            let found: Vec<String> = found.map(|(_, pid)| pid.to_string()).collect();
            (found.len() >= 2).then_some(found)
        })
    };
    let (lost, kept) = (programs("catalog"), programs("updater"));
    let pid = host.wait_for("catalog", 1);
    let killed = Command::new("kill").args(["-9", &pid]).status();
    assert!(killed.expect("kill").success());
    for pid in &lost {
        wait("an orphan to be ended", Duration::from_secs(8), || {
            (!runs(pid)).then_some(())
        });
    }
    // Neither the module started in its place nor anything of the others was touched.
    let again = host.wait_for("catalog", 2);
    std::thread::sleep(Duration::from_secs(4));
    let untouched = kept.iter().chain([&again]);
    for pid in untouched.chain(&programs("catalog")[2..]) {
        assert!(runs(pid), "{pid} was ended");
    }
    let log = std::fs::read_to_string(host.data.join("logs/mediatree.log")).expect("log");
    let reported = log.lines().filter(|line| line.contains("结束遗留的进程"));
    let reported: Vec<&str> = reported.collect();
    assert_eq!(reported.len(), 2, "{reported:?}");
    assert!(!log.contains("sleep 300"));

    assert!(host.stop().success());
    for pid in kept.iter().chain(&programs("catalog")) {
        assert!(!runs(pid), "{pid} is still running");
    }
}

#[test]
fn a_socket_directory_that_cannot_be_used_is_reported() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut command = Command::new(env!("CARGO_BIN_EXE_mt-host"));
    let mut host = Host::spawn(dir.path(), command.env("MT_RUN_ROOT", "/proc"));
    let status = wait("the host to exit", Duration::from_secs(10), || {
        host.process.try_wait().expect("wait")
    });
    assert_eq!(status.code(), Some(1));
    let errors = std::fs::read_to_string(dir.path().join("stderr")).expect("stderr");
    assert!(errors.contains("无法准备套接字目录"), "{errors}");
}

/// DIFF-135.
#[test]
fn an_update_takes_over_and_one_that_fails_is_undone() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    let first = host.wait_for("gateway", 1);
    assert_eq!(host.environment("updater", "MEDIATREE_APP_SOURCE"), "base");

    host.install("1.3.00", None);
    assert_eq!(host.restart("catalog"), 403);
    assert_eq!(host.restart("updater"), 202);
    let second = host.wait_for("gateway", 2);
    assert!(!runs(&first));
    let base = dir.path().join("app");
    let package = host.releases("1.3.00");
    for (name, value) in [
        ("MEDIATREE_APP_DIR", package.to_str().expect("path")),
        ("MEDIATREE_APP_SOURCE", "app-package"),
        ("MEDIATREE_BASE_DIR", base.to_str().expect("path")),
    ] {
        assert_eq!(host.environment("updater", name), value, "{name}");
    }
    assert!(host.release("starting").starts_with("1.3.00 1"));

    // Its supervisor finds that it cannot work.
    host.install("1.4.00", Some("exit 3\n"));
    assert_eq!(host.restart("updater"), 202);
    host.wait_for("gateway", 3);
    assert!(!runs(&second));
    let used = host.environment("updater", "MEDIATREE_APP_DIR");
    assert_eq!(Path::new(&used), package);
    assert_eq!(host.release("current"), "1.3.00\n");
    let failed = host.release("failed");
    assert_eq!(failed.lines().next(), Some("1.4.00"), "{failed}");

    // Being stopped is not a failed attempt.
    assert!(host.stop().success());
    assert_eq!(host.release("starting"), "1.3.00 0\n");
}

#[test]
fn a_version_that_keeps_crashing_gives_way_to_the_image() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    host.wait_for("gateway", 1);
    let crash = "echo x >> \"$DATA_DIR/attempts\"\nexit 7\n";
    host.install("1.3.00", Some(crash));
    assert_eq!(host.restart("updater"), 202);
    host.wait_for("gateway", 2);
    let attempts = std::fs::read_to_string(host.data.join("attempts")).expect("attempts");
    assert_eq!(attempts.lines().count(), 3);
    assert_eq!(host.environment("updater", "MEDIATREE_APP_SOURCE"), "base");
    let failed = host.release("failed");
    assert!(
        failed.starts_with("1.3.00\n") && failed.contains("状态码 7"),
        "{failed}"
    );
    assert!(host.stop().success());
}

/// DIFF-146. Whether a disk lost a file is certain, other reasons to crash are not: the next
/// start may well succeed, so the version stays.
#[test]
fn a_version_that_has_worked_is_left_only_when_its_files_are_damaged() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    host.wait_for("gateway", 1);
    let crash = "echo x >> \"$DATA_DIR/attempts\"\nexit 7\n";
    host.install("1.3.00", Some(crash));
    write(&host.releases("starting"), "1.3.00 ok\n");
    let manifest = host.releases("1.3.00/manifest.json");
    let intact = std::fs::read_to_string(&manifest).expect("manifest");
    assert_eq!(host.restart("updater"), 202);
    let errors = dir.path().join("stderr");
    wait("the hint", Duration::from_secs(20), || {
        let errors = std::fs::read_to_string(&errors).expect("stderr");
        errors
            .contains("删除数据目录里的 releases/current")
            .then_some(())
    });
    let attempts = std::fs::read_to_string(host.data.join("attempts")).expect("attempts");
    assert_eq!(attempts.lines().count(), 3);
    assert_eq!(
        [host.release("failed"), host.release("current")],
        ["", "1.3.00"]
    );

    let mut manifest_now: serde_json::Value = serde_json::from_str(&intact).expect("json");
    manifest_now["files"] = json!({ "bin/mt-host": "0".repeat(64) });
    write(&manifest, &manifest_now.to_string());
    host.wait_for("gateway", 2);
    assert_eq!(host.environment("updater", "MEDIATREE_APP_SOURCE"), "base");
    let failed = host.release("failed");
    assert_eq!(failed, "1.3.00\n程序文件已损坏：bin/mt-host\n");
    assert!(host.stop().success());
}

/// The supervisor of a damaged version may well run, without anybody reaching the page.
#[test]
#[ignore = "takes more than half a minute"]
fn a_version_that_has_worked_is_left_when_one_of_its_modules_is_damaged() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    host.wait_for("gateway", 1);
    host.install("1.3.00", None);
    write(&host.releases("starting"), "1.3.00 ok\n");
    let manifest = host.releases("1.3.00/manifest.json");
    let text = std::fs::read_to_string(&manifest).expect("manifest");
    let mut content: serde_json::Value = serde_json::from_str(&text).expect("json");
    content["files"] = json!({ "bin/mt-gateway": "0".repeat(64) });
    write(&manifest, &content.to_string());
    assert_eq!(host.restart("updater"), 202);
    let failed = wait("the failure", Duration::from_secs(60), || {
        Some(host.release("failed")).filter(|failed| !failed.is_empty())
    });
    assert_eq!(failed, "1.3.00\n程序文件已损坏：bin/mt-gateway\n");
    host.wait_for("gateway", 3);
    assert_eq!(host.environment("updater", "MEDIATREE_APP_SOURCE"), "base");
    assert!(host.stop().success());
}

/// The user's machine loses its power several times while a good version is on trial.
#[test]
#[cfg(target_os = "linux")]
fn a_new_version_survives_power_cuts() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    host.wait_for("gateway", 1);
    host.install("1.3.00", None);
    assert!(host.stop().success());
    for start in 2..7 {
        host = Host::start(dir.path());
        host.wait_for("gateway", start);
        let used = host.environment("updater", "MEDIATREE_APP_SOURCE");
        assert_eq!(used, "app-package", "start {start}");
        let running = host.started();
        host.process.kill().expect("kill");
        host.process.wait().expect("wait");
        for (_, pid) in running {
            wait("everything to end", Duration::from_secs(10), || {
                (!runs(&pid)).then_some(())
            });
        }
        // The next start happens after the machine's.
        let record = host.release("starting");
        let mut words: Vec<&str> = record.split_whitespace().collect();
        assert_eq!(words.len(), 3, "{record}");
        words[2] = "earlier";
        write(&host.releases("starting"), &words.join(" "));
    }
    assert_eq!(host.release("failed"), "");
}

#[test]
fn a_supervisor_that_does_not_react_is_ended_within_the_time_docker_allows() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    host.wait_for("gateway", 1);
    let deaf = "trap '' TERM\nsleep 60 &\necho \"deaf $!\" >> \"$DATA_DIR/started\"\nwait\n";
    host.install("1.3.00", Some(deaf));
    assert_eq!(host.restart("updater"), 202);
    let child = host.wait_for("deaf", 1);
    assert!(host.stop().success());
    assert!(!runs(&child));
}

#[test]
fn nothing_outlives_a_supervisor_that_is_killed() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    host.wait_for("gateway", 1);
    let own = host.process.id().to_string();
    let supervisor = Command::new("pgrep").args(["-P", &own]).output();
    let supervisor = String::from_utf8(supervisor.expect("pgrep").stdout).expect("pid");
    let killed = Command::new("kill")
        .args(["-9", supervisor.trim()])
        .status();
    assert!(killed.expect("kill").success());
    let status = wait("the launcher to exit", Duration::from_secs(10), || {
        host.process.try_wait().expect("wait")
    });
    assert_eq!(status.code(), Some(1));
    for (id, pid) in host.started() {
        assert!(!runs(&pid), "{id} is still running");
    }
}

#[test]
fn a_version_that_lacks_a_module_is_undone_with_its_reason() {
    is_undone(
        "modules/updater/bin/mod-updater",
        None,
        "updater 无法启动：",
    );
}

#[test]
#[ignore = "takes more than half a minute"]
fn a_version_whose_public_server_keeps_failing_is_undone_with_its_reason() {
    is_undone("bin/mt-gateway", Some("exit 9\n"), "gateway 反复启动失败：");
}

#[test]
#[ignore = "takes more than half a minute"]
fn a_version_with_a_module_that_keeps_failing_is_undone_with_its_reason() {
    let module = "modules/catalog/bin/mod-catalog";
    is_undone(module, Some("exit 9\n"), "catalog 反复启动失败：");
}

#[test]
fn whether_everything_works_can_be_asked_from_outside() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    // A directory that others can write to is refused.
    let private = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(dir.path(), private).expect("chmod");
    let sockets = dir.path().join("run");
    let ready = |ignored: &[&str]| {
        let answer = Command::new(env!("CARGO_BIN_EXE_mt-host"))
            .arg("ready")
            .args(ignored)
            .env("MT_RUN_ROOT", &sockets)
            .output()
            .expect("mt-host");
        let text = String::from_utf8(answer.stdout).expect("text");
        (answer.status.code(), text)
    };
    // The sockets of another host on this machine must not answer.
    let mut command = Command::new(env!("CARGO_BIN_EXE_mt-host"));
    let host = Host::spawn(dir.path(), command.env("MT_RUN_ROOT", &sockets));
    host.wait_until_ready();
    let (status, text) = ready(&[]);
    assert_eq!(status, Some(4));
    assert!(text.starts_with("broken\nbroken 无法启动："), "{text}");
    assert_eq!(ready(&["broken"]), (Some(0), "\n\n".to_string()));

    // It cannot be started again.
    let program = dir.path().join("app/modules/catalog/bin/mod-catalog");
    script(&program, "exit 9\n");
    let killed = Command::new("kill")
        .arg(host.wait_for("catalog", 1))
        .status();
    assert!(killed.expect("kill").success());
    let text = wait("the module to be missed", Duration::from_secs(10), || {
        let (status, text) = ready(&["broken"]);
        (status == Some(3)).then_some(text)
    });
    assert!(text.starts_with("catalog\ncatalog 没有就绪："), "{text}");
}

/// Installs a version in which `program` is missing, or runs `commands`. The version before
/// comes back complete.
fn is_undone(program: &str, commands: Option<&str>, reason: &str) {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    host.wait_for("gateway", 1);
    host.install("1.3.00", None);
    let program = host.releases("1.3.00").join(program);
    match commands {
        Some(commands) => script(&program, commands),
        None => std::fs::remove_file(&program).expect("remove"),
    }
    assert_eq!(host.restart("updater"), 202);
    let failed = wait("the failure", Duration::from_secs(60), || {
        Some(host.release("failed")).filter(|failed| !failed.is_empty())
    });
    let expected = format!("1.3.00\n{reason}");
    assert!(failed.starts_with(&expected), "{failed}");
    let before = host.started().len();
    wait("the version before", Duration::from_secs(30), || {
        let started = host.started();
        let again = |id: &str| started[before..].iter().any(|(started, _)| started == id);
        let modules = ["storaged", "catalog", "updater", "gateway"];
        modules.into_iter().all(again).then_some(())
    });
    assert_eq!(host.environment("updater", "MEDIATREE_APP_SOURCE"), "base");
    assert!(host.stop().success());
}

#[test]
fn nothing_outlives_a_launcher_that_is_killed() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    application(&dir.path().join("app"), "1.2.00\n");
    let mut host = Host::start(dir.path());
    host.wait_for("gateway", 1);
    let programs = wait("the programs", Duration::from_secs(10), || {
        let text = std::fs::read_to_string(host.data.join("programs")).unwrap_or_default();
        (text.lines().count() >= 4).then_some(text)
    });
    host.process.kill().expect("kill");
    host.process.wait().expect("wait");
    let modules = host.started().into_iter().map(|(_, pid)| pid);
    let programs = programs.lines().filter_map(|line| line.split_once(' '));
    for pid in modules.chain(programs.map(|(_, pid)| pid.to_string())) {
        wait("everything to end", Duration::from_secs(10), || {
            (!runs(&pid)).then_some(())
        });
    }
}
