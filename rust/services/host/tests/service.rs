//! The real `mt-host` binary with stand-ins for the programs it starts.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

const STAND_IN: &str = "stand_in_for_a_module";

/// Not a test: the scripts written by [`program`] run this binary with only this case.
#[tokio::test(flavor = "multi_thread")]
async fn stand_in_for_a_module() {
    use axum::routing::{get, post};
    let Ok(socket) = std::env::var("MT_SOCKET") else {
        return;
    };
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    let app = axum::Router::new()
        .route("/internal/ready", get(|| async { "ok" }))
        .route("/cmd/admin.migrate", post(|| async { "{}" }));
    axum::serve(listener, app).await.expect("serve");
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write");
}

/// A program that records its environment, leaves an orphan behind and then serves.
fn program(path: &Path) {
    let stand_in = std::env::current_exe().expect("exe");
    let script = format!(
        "#!/bin/sh\n\
         echo \"$MT_MODULE_ID $$\" >> \"$MT_DATA_DIR/started\"\n\
         env > \"$MT_DATA_DIR/env.$MT_MODULE_ID\"\n\
         (sleep 0.1 & echo $! >> \"$MT_DATA_DIR/orphans\")\n\
         exec '{}' --exact {STAND_IN}\n",
        stand_in.display()
    );
    write(path, &script);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn application(root: &Path) {
    write(&root.join("VERSION"), "1.2.00\n");
    for name in ["mt-storaged", "mt-gateway", "mt-plugin-runner"] {
        program(&root.join("bin").join(name));
    }
    program(&root.join("modules/catalog/bin/mod-catalog"));
    let source = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../modules/catalog/module.json"
    );
    let manifest = std::fs::read_to_string(source).expect("catalog manifest");
    write(&root.join("modules/catalog/module.json"), &manifest);
    write(&root.join("modules/broken/module.json"), "{");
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
    fn start(dir: &Path) -> Self {
        let data = dir.join("data");
        std::fs::create_dir_all(&data).expect("mkdir");
        let errors = std::fs::File::create(dir.join("stderr")).expect("stderr");
        let process = Command::new(env!("CARGO_BIN_EXE_mt-host"))
            .env("MEDIATREE_BASE_DIR", dir.join("app"))
            .env("DATA_DIR", &data)
            .env("MT_RUN_ROOT", dir.join("run"))
            .env("PORT", "39160")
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
        let _ = self.process.kill();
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
    application(&dir.path().join("app"));
    let mut host = Host::start(dir.path());
    let started = wait("every process", Duration::from_secs(20), || {
        let started = host.started();
        (started.len() >= 4).then_some(started)
    });
    // Modules need the writer and the public server needs the modules; plugins start
    // alongside, in no particular order.
    let ids: Vec<&str> = started.iter().map(|(id, _)| id.as_str()).collect();
    let mut modules = ids.clone();
    modules.retain(|id| *id != "plugin-demo");
    assert_eq!(modules, ["storaged", "catalog", "gateway"]);
    assert!(ids[1..].contains(&"plugin-demo"), "{ids:?}");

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
    assert!(gateway.contains("MT_LISTEN=0.0.0.0:39160\n"));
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
}

#[test]
fn a_foreign_socket_directory_is_reported() {
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir");
    std::fs::create_dir_all(dir.path().join("run")).expect("mkdir");
    std::os::unix::fs::symlink(elsewhere, dir.path().join("run/host")).expect("symlink");
    let mut host = Host::start(dir.path());
    let status = wait("the host to exit", Duration::from_secs(10), || {
        host.process.try_wait().expect("wait")
    });
    assert_eq!(status.code(), Some(1));
    let errors = std::fs::read_to_string(dir.path().join("stderr")).expect("stderr");
    assert!(errors.contains("已存在，但它不是当前用户"), "{errors}");
}
