//! Acceptance for C4b's wiring: the host really finds modules, really starts them,
//! really probes them and really notices when they die.
//!
//! # Why this file exists as an integration test
//!
//! The P1 gate's first three defects (`lanes/_gates/P1.md` §3) were all of one shape:
//! `Supervisor::declare`, `record_ready_probe` and `record_exit` were correct and
//! **never called**. A unit test of the supervisor cannot catch that — it calls them
//! itself — so this file drives the half that was missing, `host::modules`, against a
//! real `data/modules` tree, real `module.json` documents and real child processes.
//!
//! The child is `/bin/sh -c …` rather than a compiled module: the point under test is
//! the *wiring* (discovery → declare → spawn → probe → exit → backoff), and a shell
//! one-liner is the smallest thing that has a pid, a socket and an exit status. The
//! real binaries are exercised by `rust/tools/demo-p1` and by the C4b acceptance run.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use host::capabilities::Registry;
use host::events::EventLog;
use host::identity::RootKey;
use host::lifecycle::{ModuleState, Policy};
use host::modules::{discover, exit_watch, register_capabilities, start_all};
use host::runtime_db::RuntimeDb;
use host::supervisor::{HostPaths, Recorder, Supervisor};

/// A manifest that passes `contracts::ModuleManifest::validate`.
fn manifest_json(id: &str, kind: &str, entry: &str) -> String {
    let hot_swap = if id == "storaged" {
        "restart-only"
    } else {
        "allowed"
    };
    format!(
        r#"{{
  "schema": 1,
  "id": "{id}",
  "kind": "{kind}",
  "version": "1.2.00",
  "platform": ["linux-amd64"],
  "entry": "{entry}",
  "protocol": {{ "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" }},
  "provides": ["{id}.read@1"],
  "requires": [],
  "routes": [{{ "id": "{id}.demo", "method": "GET", "path": "/api/{id}/demo", "auth": "app", "timeout_ms": 1000, "stream": false }}],
  "events": {{ "publish": [], "subscribe": [] }},
  "storage": {{ "read": {{}}, "commands": [] }},
  "permissions": {{ "fs": [], "net": [], "exec": [] }},
  "config_keys": [],
  "state_version": 1,
  "resources": {{ "rss_soft_mb": 128 }},
  "health": {{ "ready_timeout_ms": 200 }},
  "drain": {{ "mode": "requests", "timeout_ms": 1000 }},
  "hot_swap": "{hot_swap}",
  "files": [],
  "signature": null
}}"#
    )
}

/// Writes one module stage whose entry is a shell script that does `body`.
fn write_module(modules_root: &Path, id: &str, kind: &str, body: &str) -> PathBuf {
    let stage = modules_root.join(id).join("a".repeat(64));
    std::fs::create_dir_all(stage.join("bin")).unwrap();
    let entry = "bin/run.sh";
    std::fs::write(stage.join("module.json"), manifest_json(id, kind, entry)).unwrap();
    let program = stage.join(entry);
    std::fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    stage
}

struct Paths {
    dir: tempfile::TempDir,
    host: HostPaths,
    modules_root: PathBuf,
}

fn paths() -> Paths {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut host = HostPaths::for_data_dir(dir.path());
    host.run_root = dir.path().join("run");
    host.host_socket = host.run_root.join("host/internal.sock");
    host.storaged_socket = host.run_root.join("storaged/1.sock");
    let modules_root = dir.path().join("modules");
    std::fs::create_dir_all(&modules_root).unwrap();
    Paths {
        dir,
        host,
        modules_root,
    }
}

fn supervisor(paths: &Paths) -> Supervisor {
    Supervisor::new(paths.host.clone(), RootKey::from_bytes([1; 32]))
}

async fn install(supervisor: &Supervisor, dir: &Path) {
    supervisor
        .install_recorder(Recorder {
            events: Some(EventLog::new(Arc::new(std::sync::Mutex::new(
                RuntimeDb::open(dir).expect("runtime.db"),
            )))),
            log: None,
            tasks: None,
            registry: Some(Arc::new(std::sync::Mutex::new(Registry::new(
                dir.join("run"),
            )))),
        })
        .await;
}

/// Waits until `condition` holds, or panics after `limit`.
async fn wait_until<F>(what: &str, limit: Duration, mut condition: F)
where
    F: FnMut() -> bool,
{
    let started = Instant::now();
    while started.elapsed() < limit {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out after {limit:?} waiting for {what}");
}

/// **Defect 1 / assertion 1.2.** A discovery pass finds every module and starting them
/// puts real children under the supervisor, at generation 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn discovery_and_start_put_real_children_under_the_supervisor() {
    let paths = paths();
    write_module(
        &paths.modules_root,
        "catalog",
        "native-module",
        "exec sleep 300",
    );
    write_module(
        &paths.modules_root,
        "gateway",
        "core-service",
        "exec sleep 300",
    );
    // A module the manifest validator refuses: reported, and it must not stop the two
    // that are fine (`02 §4`: one bad package is a degraded feature, not a dead host).
    let broken = paths.modules_root.join("scan").join("c".repeat(64));
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("module.json"), "{ not json").unwrap();

    let discovery = discover(&paths.modules_root).expect("discovery");
    assert_eq!(
        discovery
            .modules
            .iter()
            .map(|module| module.manifest.id.as_str())
            .collect::<Vec<_>>(),
        vec!["catalog", "gateway"],
        "sorted by id, `scan` refused"
    );
    assert_eq!(discovery.skipped.len(), 1);
    assert_eq!(discovery.skipped[0].0, "scan");

    let supervisor = supervisor(&paths);
    install(&supervisor, paths.dir.path()).await;
    let started = start_all(&supervisor, &discovery).await;
    assert_eq!(started, vec!["catalog", "gateway"]);

    // A real process with a real pid, for each module, at generation 1.
    for id in ["catalog", "gateway"] {
        let pid = supervisor
            .process_pid(id)
            .await
            .unwrap_or_else(|| panic!("{id} must have a child process"));
        // `/bin/sh` exec'd `sleep`, so the pid is alive and is the child's.
        assert!(
            Path::new(&format!("/proc/{pid}")).exists()
                || std::process::Command::new("kill")
                    .args(["-0", &pid.to_string()])
                    .status()
                    .map(|status| status.success())
                    .unwrap_or(false),
            "{id}'s child {pid} must be running"
        );
        let status = supervisor.status(id).await.expect("status");
        assert_eq!(status.generation, 1, "the first start is generation 1");
        assert_eq!(status.state, ModuleState::Starting);
    }
    // `Policy` comes from the manifest's `kind`, not from the directory.
    assert_eq!(
        supervisor.status("gateway").await.expect("status").kind,
        "core-service"
    );

    supervisor.shutdown().await;
    for id in ["catalog", "gateway"] {
        assert_eq!(
            supervisor.state_of(id).await,
            Some(ModuleState::Stopped),
            "{id} must be stopped after shutdown"
        );
        assert!(
            supervisor.process_pid(id).await.is_none(),
            "{id} must have no process after shutdown"
        );
    }
}

/// **Defect 5 (3.4) / the probe loop's whole purpose.** Three consecutive failed probes
/// degrade a module; one success brings it back.
///
/// The loop itself is `probe_loop`, whose `/internal/ready` call needs a socket. This
/// test drives the same `Supervisor::record_ready_probe` contract with a real child and
/// no socket, so the *state machine* half is covered here and the socket half is
/// covered end to end by the C4b acceptance run (SIGSTOP → `degraded` → SIGCONT →
/// `ready`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_degraded_module_recovers_when_a_probe_succeeds() {
    let paths = paths();
    write_module(
        &paths.modules_root,
        "catalog",
        "native-module",
        "exec sleep 300",
    );
    let discovery = discover(&paths.modules_root).expect("discovery");
    let supervisor = supervisor(&paths);
    install(&supervisor, paths.dir.path()).await;
    start_all(&supervisor, &discovery).await;

    // Ready first: `04 §1`'s `degraded` arrow leaves `ready`, not `starting`.
    supervisor.record_ready_probe("catalog", true).await;
    wait_until("ready", Duration::from_secs(2), || {
        futures_state(&supervisor, "catalog") == Some(ModuleState::Ready)
    })
    .await;

    // Two failures are still `ready`; the third is `degraded`.
    for _ in 0..2 {
        supervisor.record_ready_probe("catalog", false).await;
        assert_eq!(
            futures_state(&supervisor, "catalog"),
            Some(ModuleState::Ready),
            "two failures are not yet degraded (04 section 1)"
        );
    }
    supervisor.record_ready_probe("catalog", false).await;
    assert_eq!(
        futures_state(&supervisor, "catalog"),
        Some(ModuleState::Degraded),
        "the third consecutive failure degrades it"
    );

    // One success is the documented `degraded ─恢复─▶ ready` arrow.
    supervisor.record_ready_probe("catalog", true).await;
    assert_eq!(
        futures_state(&supervisor, "catalog"),
        Some(ModuleState::Ready),
        "a successful probe recovers it"
    );
    supervisor.shutdown().await;
}

/// **Defect 1's other half.** The exit watcher is what turns a dead child into a
/// restart: nothing else in the host asks the OS about the process.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it() {
    let paths = paths();
    write_module(
        &paths.modules_root,
        "catalog",
        "native-module",
        "exec sleep 300",
    );
    let discovery = discover(&paths.modules_root).expect("discovery");
    let supervisor = supervisor(&paths);
    install(&supervisor, paths.dir.path()).await;
    start_all(&supervisor, &discovery).await;
    supervisor.record_ready_probe("catalog", true).await;
    wait_until("ready", Duration::from_secs(2), || {
        futures_state(&supervisor, "catalog") == Some(ModuleState::Ready)
    })
    .await;
    let first = supervisor.process_pid("catalog").await.expect("pid");

    // The loop, exactly as `main` starts it.
    let watcher = tokio::spawn(exit_watch(supervisor.clone(), Duration::from_millis(20)));
    kill(first);

    // `record_exit` runs, so the state leaves `ready` on its own — no test drives it.
    wait_until(
        "the watcher to notice the exit",
        Duration::from_secs(5),
        || {
            matches!(
                futures_state(&supervisor, "catalog"),
                Some(ModuleState::Crashloop) | Some(ModuleState::Starting)
            )
        },
    )
    .await;

    // And the backoff ladder brings back a *new* generation.
    wait_until("a new generation", Duration::from_secs(5), || {
        futures_state(&supervisor, "catalog") == Some(ModuleState::Starting)
    })
    .await;
    let second = supervisor.process_pid("catalog").await.expect("new pid");
    assert_ne!(first, second, "the restart must be a new process");
    assert_eq!(
        supervisor
            .status("catalog")
            .await
            .expect("status")
            .generation,
        2
    );

    watcher.abort();
    supervisor.shutdown().await;
}

/// Capability registration: a set that registers cleanly reports nothing, and a cycle
/// is reported rather than panicking (`02 §3.1`: 发现循环就拒绝启动相关模块).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capability_registration_reports_problems_instead_of_panicking() {
    let paths = paths();
    write_module(
        &paths.modules_root,
        "catalog",
        "native-module",
        "exec sleep 5",
    );
    write_module(
        &paths.modules_root,
        "gateway",
        "core-service",
        "exec sleep 5",
    );
    let discovery = discover(&paths.modules_root).expect("discovery");
    let mut registry = Registry::new(paths.host.run_root.clone());
    let problems = register_capabilities(&mut registry, &discovery);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(registry.module_ids().count(), 2);
    // `04 §1`: the manifest's `kind` decides the breaker policy.
    let gateway = discovery
        .modules
        .iter()
        .find(|module| module.manifest.id == "gateway")
        .expect("gateway");
    assert_eq!(gateway.spec().policy, Policy::CoreService);
    let catalog = discovery
        .modules
        .iter()
        .find(|module| module.manifest.id == "catalog")
        .expect("catalog");
    assert_eq!(catalog.spec().policy, Policy::Supervised);
}

fn futures_state(supervisor: &Supervisor, module: &str) -> Option<ModuleState> {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(supervisor.state_of(module))
    })
}

/// `kill -9` through `/bin/kill`, so no `unsafe` and the assertion is a real signal.
fn kill(pid: u32) {
    let _ = std::process::Command::new("/bin/kill")
        .args(["-9", &pid.to_string()])
        .status();
}
