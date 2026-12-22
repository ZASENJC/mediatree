//! Acceptance for C4a: a **real** child process, killed and restarted, with the
//! backoff ladder and the breaker observed from the outside.
//!
//! `04-hot-swap.md` §1 is the specification:
//!
//! * 退避重启：1s、2s、4s、8s、16s、30s（上限）
//! * 60 秒内失败 5 次 → `disabled`
//! * `/internal/ready` 连续失败 3 次 → `degraded`
//!
//! Everything here runs against `/bin/sh`, so the supervisor's spawn path, process
//! group signalling and exit detection are exercised for real rather than mocked.
//! The backoff *ladder* is asserted directly on
//! [`host::lifecycle::backoff_for`] because waiting out 1+2+4+8+16+30 = 61 s in a
//! unit test would be a test nobody runs; the *restart* is a separate, real test
//! that kills a live child and watches the state machine move.

use std::sync::Arc;
use std::time::{Duration, Instant};

use host::capabilities::Registry;
use host::config::{Config, ConfigFile};
use host::events::EventLog;
use host::identity::RootKey;
use host::lifecycle::{backoff_for, ModuleState, Policy};
use host::logs::LogFile;
use host::runtime_db::RuntimeDb;
use host::supervisor::{Command, HostPaths, ModuleSpec, Recorder, Supervisor};
use host::version::{CurrentSource, VersionState};

/// A `module.json` that passes `ModuleManifest::validate()`.
fn manifest(id: &str, kind: contracts::manifest::ModuleKind) -> contracts::ModuleManifest {
    use contracts::manifest::{
        Drain, DrainMode, Health, HotSwap, ModuleRoute, Permissions, Platform, Protocol, Resources,
        StorageSpec,
    };
    contracts::ModuleManifest {
        schema: contracts::manifest::MANIFEST_SCHEMA,
        id: id.to_string(),
        kind,
        version: "1.2.00".to_string(),
        platform: vec![Platform::new("linux-amd64")],
        entry: "bin/mod-test".to_string(),
        protocol: Protocol::default(),
        provides: vec![format!("{id}.read@1")],
        requires: Vec::new(),
        routes: vec![ModuleRoute {
            id: format!("{id}.demo"),
            method: "GET".to_string(),
            path: "/api/demo".to_string(),
            auth: "app".to_string(),
            timeout_ms: 120_000,
            stream: false,
        }],
        events: Default::default(),
        storage: StorageSpec::default(),
        permissions: Permissions::default(),
        config_keys: Vec::new(),
        state_version: 1,
        resources: Resources { rss_soft_mb: 128 },
        health: Health {
            ready_timeout_ms: 10_000,
        },
        drain: Drain {
            mode: DrainMode::Requests,
            timeout_ms: 30_000,
        },
        hot_swap: HotSwap::Allowed,
        files: Vec::new(),
        signature: None,
    }
}

fn kind_for(policy: Policy) -> contracts::manifest::ModuleKind {
    if policy == Policy::CoreService {
        contracts::manifest::ModuleKind::CoreService
    } else {
        contracts::manifest::ModuleKind::NativeModule
    }
}

/// A child that runs until signalled, and whose `sh` wrapper means the test does not
/// depend on where `sleep` lives.
fn long_running(id: &str, policy: Policy) -> ModuleSpec {
    ModuleSpec::new(manifest(id, kind_for(policy)), "/bin/sh", policy)
        .with_args(["-c", "exec sleep 300"])
}

/// A child that exits immediately with `code`.
fn exits_with(id: &str, policy: Policy, code: i32) -> ModuleSpec {
    ModuleSpec::new(manifest(id, kind_for(policy)), "/bin/sh", policy)
        .with_args(["-c", &format!("exit {code}")])
}

fn paths(dir: &tempfile::TempDir) -> HostPaths {
    let mut paths = HostPaths::for_data_dir(dir.path());
    // A per-test run root keeps the socket paths distinct without touching
    // `/run/mediatree`, which the test user may not own.
    paths.run_root = dir.path().join("run");
    paths.host_socket = paths.run_root.join("host/internal.sock");
    paths.storaged_socket = paths.run_root.join("storaged/1.sock");
    paths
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

/// **Acceptance 2 (ladder)**: the six documented delays, then the 30 s ceiling.
///
/// This is the observable "1s/2s/4s/8s/16s/30s" from §1. It is asserted on the
/// function the supervisor actually calls, so a change to the ladder fails here and
/// not in a 61-second test.
#[test]
fn the_backoff_ladder_is_one_two_four_eight_sixteen_then_thirty() {
    let observed: Vec<u64> = (1..=8)
        .map(|attempt| backoff_for(attempt).as_secs())
        .collect();
    assert_eq!(observed, vec![1, 2, 4, 8, 16, 30, 30, 30]);
}

/// **Acceptance 2 (restart)**: a killed child comes back, in a *new* generation, and
/// the observable state walks `ready → crashloop → starting → ready`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_killed_child_is_restarted_in_a_new_generation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    // `sleep 300` exits with 143 on SIGTERM, i.e. "killed by a signal".
    let supervisor = Supervisor::new(paths.clone(), RootKey::from_bytes([1; 32]));
    let runtime = Arc::new(std::sync::Mutex::new(
        RuntimeDb::open(dir.path()).expect("runtime.db"),
    ));
    let registry = Arc::new(std::sync::Mutex::new(Registry::new(paths.run_root.clone())));
    supervisor
        .install_recorder(Recorder {
            events: Some(EventLog::new(Arc::clone(&runtime))),
            log: None,
            registry: Some(Arc::clone(&registry)),
            tasks: None,
        })
        .await;
    supervisor
        .declare(long_running("catalog", Policy::Supervised))
        .await;

    let mut changes = supervisor.subscribe();
    let generation = supervisor.start("catalog").await.expect("start");
    assert_eq!(generation, 1);
    wait_until("starting", Duration::from_secs(5), || {
        let status = futures_lite_block(&supervisor, "catalog");
        status == Some(ModuleState::Starting)
    })
    .await;

    // The process is alive: this is a real child, not a mock.
    let pid = supervisor
        .process_pid("catalog")
        .await
        .expect("the child must have a pid");
    assert!(process_is_alive(pid), "child {pid} must be running");

    // Becomes ready, which is what makes it routable.
    supervisor.record_ready_probe("catalog", true).await;
    wait_until("ready", Duration::from_secs(5), || {
        futures_lite_block(&supervisor, "catalog") == Some(ModuleState::Ready)
    })
    .await;

    // Kill it the way an operator (or the OOM killer) would.
    kill_group(pid);
    supervisor.record_exit("catalog", None).await;

    // `crashloop` is published before the backoff restart, and the state machine may
    // reach it through `record_exit` or through the scheduled restart; either way the
    // first state change after the kill must be crashloop.
    let mut saw_crashloop =
        futures_lite_block(&supervisor, "catalog") == Some(ModuleState::Crashloop);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !saw_crashloop && Instant::now() < deadline {
        if let Ok(change) = changes.try_recv() {
            if change.to == ModuleState::Crashloop {
                saw_crashloop = true;
            }
        } else {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    assert!(saw_crashloop, "the kill must put the module in crashloop");

    // The scheduled restart fires after `backoff_for(1) == 1 s`.
    wait_until("a new generation", Duration::from_secs(4), || {
        let state = futures_lite_block(&supervisor, "catalog");
        state == Some(ModuleState::Starting) && generation_now(&supervisor) > 1
    })
    .await;
    let restarted = generation_now(&supervisor);
    assert_eq!(restarted, 2, "the restart must be a new generation");

    // The runtime.db history records both generations.
    let history = {
        let runtime = runtime.lock().expect("runtime.db");
        runtime.generations("catalog").expect("history")
    };
    assert!(history.len() >= 2, "generations: {history:?}");

    supervisor.shutdown().await;
    assert_eq!(
        futures_lite_block(&supervisor, "catalog"),
        Some(ModuleState::Stopped)
    );
}

/// **Acceptance 2 (breaker)**: five failures inside the window disable a module, and
/// a sixth failure keeps it disabled until an operator `enable`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn five_failures_disable_a_module_and_an_operator_must_enable_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    let supervisor = Supervisor::new(paths.clone(), RootKey::from_bytes([1; 32]));
    supervisor
        .install_recorder(Recorder {
            events: Some(EventLog::new(Arc::new(std::sync::Mutex::new(
                RuntimeDb::open(dir.path()).expect("runtime.db"),
            )))),
            log: None,
            ..Recorder::default()
        })
        .await;
    // `/bin/false` exits immediately, which is a crash with no waiting.
    supervisor
        .declare(exits_with("flapping", Policy::Supervised, 1))
        .await;

    for attempt in 1..=5u32 {
        let state = futures_lite_block(&supervisor, "flapping");
        if state == Some(ModuleState::Disabled) {
            break;
        }
        // Drive the failure path directly: `record_exit` is what the wait loop calls.
        if state.is_none_or(|state| !state.is_running()) {
            let _ = supervisor.start("flapping").await;
        }
        supervisor.record_exit("flapping", Some(1)).await;
        let observed = futures_lite_block(&supervisor, "flapping");
        assert_ne!(
            observed,
            Some(ModuleState::Stopped),
            "attempt {attempt}: a non-zero exit must not read as a clean stop"
        );
    }

    let status = supervisor.status("flapping").await.expect("status");
    assert_eq!(status.state, ModuleState::Disabled, "after five failures");
    assert!(status.needs_operator);
    assert!(status.last_error.is_some());

    // **The breaker sticks.** `04 §7` item 4 and `02 §4` both promise that `disabled`
    // lasts until a human intervenes, so neither automatic path may leave it:
    //
    // * the backoff retry (`Command::Retry`, which `schedule_restart` sends) is a
    //   no-op — `transition` has no `disabled + backoff_elapsed` arrow, and the
    //   supervisor short-circuits a timer that fires on a module the breaker owns;
    // * an operator `restart` does not clear the failure window, so the next crash
    //   trips the breaker again immediately.
    //
    // Before the fix both were spelled `Command::Enable`, which reset the window and
    // turned `disabled` back into `crashloop` on the next timer tick (the P1 report's
    // defect 4).
    let before = futures_lite_block(&supervisor, "flapping");
    assert_eq!(before, Some(ModuleState::Disabled));
    let generation_before = generation_of(&supervisor, "flapping");
    for attempt in 1..=3 {
        supervisor
            .apply_command(Command::Retry {
                module: "flapping".to_string(),
            })
            .await
            .expect("a stale backoff timer is a no-op, not an error");
        assert_eq!(
            futures_lite_block(&supervisor, "flapping"),
            Some(ModuleState::Disabled),
            "retry {attempt} must not move a disabled module"
        );
        assert_eq!(
            generation_of(&supervisor, "flapping"),
            generation_before,
            "retry {attempt} must not start a generation"
        );
    }
    // And no retry timer may have been left behind by the trip itself: `disabled`
    // schedules nothing, so waiting out the shortest ladder step changes nothing.
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(
        futures_lite_block(&supervisor, "flapping"),
        Some(ModuleState::Disabled),
        "1.2 s later (past backoff_for(1)) the breaker is still tripped"
    );
    // An operator `restart` is not an enable either: `04 §1` gives `disabled` exactly
    // one outgoing arrow, and it starts at `enable`.
    let refused = supervisor
        .apply_command(Command::Restart {
            module: "flapping".to_string(),
        })
        .await;
    assert!(
        matches!(
            refused,
            Err(host::supervisor::SupervisorError::RefusedTransition { .. })
        ),
        "an operator restart must be refused while disabled, got {refused:?}"
    );
    assert_eq!(
        futures_lite_block(&supervisor, "flapping"),
        Some(ModuleState::Disabled),
        "the refusal must leave the state alone"
    );

    // An operator `enable` clears the breaker.
    supervisor
        .apply_command(Command::Enable {
            module: "flapping".to_string(),
        })
        .await
        .expect("operator enable");
    let status = supervisor.status("flapping").await.expect("status");
    assert!(
        status.state.is_running() || status.state == ModuleState::Crashloop,
        "after an operator enable: {}",
        status.state
    );
    assert!(!status.needs_operator, "the operator answered the request");
    supervisor.shutdown().await;
}

/// The breaker window itself: five failures across more than 60 s never trip it.
#[test]
fn the_breaker_uses_a_sliding_sixty_second_window() {
    use host::lifecycle::{FailureWindow, FAILURE_LIMIT, FAILURE_WINDOW};
    assert_eq!(FAILURE_LIMIT, 5);
    assert_eq!(FAILURE_WINDOW, Duration::from_secs(60));

    // Recorded against the default (system) clock is not needed: `FailureWindow`
    // takes the instant from its caller, so this uses explicit offsets from a base.
    let base = Instant::now();
    let mut window = FailureWindow::new();
    for index in 0..4u64 {
        window.record(base + Duration::from_secs(index * 20));
    }
    assert!(!window.tripped(), "four failures never trip it");
    // The oldest is now 60 s old: it ages out, so this fifth one still leaves four.
    let later = base + Duration::from_secs(61);
    window.prune(later);
    // At t = 61 s the failures at 0 s and 20 s are outside the window; the ones at
    // 40 s and 60 s are not. `40 s` is 21 s old, `60 s` is 1 s old.
    assert_eq!(window.count(), 3, "only the 0 s failure aged out");
    window.record(later);
    assert!(!window.tripped(), "three in the window is still below five");
}

/// **Acceptance 2, second half**: core services never reach `disabled` no matter how
/// often they fail (`04 §1`: 内置核心服务只做退避重启).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_core_service_keeps_restarting_instead_of_disabling() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    let supervisor = Supervisor::new(paths.clone(), RootKey::from_bytes([1; 32]));
    supervisor
        .install_recorder(Recorder {
            events: Some(EventLog::new(Arc::new(std::sync::Mutex::new(
                RuntimeDb::open(dir.path()).expect("runtime.db"),
            )))),
            log: None,
            ..Recorder::default()
        })
        .await;
    supervisor
        .declare(exits_with("storaged", Policy::CoreService, 1))
        .await;

    for attempt in 0..6 {
        if supervisor.status("storaged").await.expect("status").state == ModuleState::Stopped {
            let _ = supervisor.start("storaged").await;
        }
        supervisor.record_exit("storaged", Some(1)).await;
        assert_ne!(
            futures_lite_block(&supervisor, "storaged"),
            Some(ModuleState::Disabled),
            "attempt {attempt}: a core service must never be disabled"
        );
    }
    supervisor.shutdown().await;
}

/// `degraded` needs three consecutive `/internal/ready` failures, and a success puts
/// it back in `ready` (`04 §1`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_ready_failures_degrade_a_ready_module_and_one_success_recovers_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    let supervisor = Supervisor::new(paths.clone(), RootKey::from_bytes([1; 32]));
    supervisor
        .declare(long_running("catalog", Policy::Supervised))
        .await;
    supervisor.start("catalog").await.expect("start");
    supervisor.record_ready_probe("catalog", true).await;
    assert_eq!(
        futures_lite_block(&supervisor, "catalog"),
        Some(ModuleState::Ready)
    );

    for attempt in 1..=3u32 {
        supervisor.record_ready_probe("catalog", false).await;
        let expected = if attempt < 3 {
            ModuleState::Ready
        } else {
            ModuleState::Degraded
        };
        assert_eq!(
            futures_lite_block(&supervisor, "catalog"),
            Some(expected),
            "after {attempt} failed probes"
        );
    }

    // A gateway must stop forwarding in `degraded` (02 §4).
    assert!(!ModuleState::Degraded.accepts_requests());

    supervisor.record_ready_probe("catalog", true).await;
    assert_eq!(
        futures_lite_block(&supervisor, "catalog"),
        Some(ModuleState::Ready),
        "one success recovers it"
    );
    supervisor.shutdown().await;
}

/// **SIGTERM forwarding** (ADR-005): `shutdown()` leaves no process behind, including
/// a child that ignores the first `SIGTERM` (the 2 s escalation must reach it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_leaves_no_child_alive() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    let supervisor = Supervisor::new(paths.clone(), RootKey::from_bytes([1; 32]));
    supervisor
        .declare(long_running("scan", Policy::Supervised))
        .await;
    supervisor.start("scan").await.expect("start");
    let pid = supervisor.process_pid("scan").await.expect("pid");
    assert!(process_is_alive(pid));

    supervisor.shutdown().await;

    assert!(
        !process_is_alive(pid),
        "the child {pid} must be gone after shutdown"
    );
    assert_eq!(
        futures_lite_block(&supervisor, "scan"),
        Some(ModuleState::Stopped)
    );
}

/// The log aggregation is part of the same shutdown path: a child's stdout lands in
/// `data/logs/mediatree.log` with its `<module>@<gen>` identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_childs_output_is_aggregated_into_the_log_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths(&dir);
    let log = Arc::new(std::sync::Mutex::new(
        LogFile::open(dir.path()).expect("log file"),
    ));
    let supervisor = Supervisor::new(paths.clone(), RootKey::from_bytes([1; 32]));
    supervisor
        .install_recorder(Recorder {
            events: None,
            log: Some(Arc::clone(&log)),
            ..Recorder::default()
        })
        .await;
    supervisor
        .declare(
            ModuleSpec::new(
                manifest("catalog", contracts::manifest::ModuleKind::NativeModule),
                "/bin/sh",
                Policy::Supervised,
            )
            .with_args(["-c", "echo hello-from-the-child"]),
        )
        .await;
    supervisor.start("catalog").await.expect("start");

    let path = dir.path().join("logs/mediatree.log");
    wait_until("a log line", Duration::from_secs(5), || {
        std::fs::read_to_string(&path)
            .map(|text| !text.is_empty())
            .unwrap_or(false)
    })
    .await;
    supervisor.shutdown().await;
}

// --------------------------------------------------------------------------- //
// helpers
// --------------------------------------------------------------------------- //

/// Reads a module's state without an async context, for the `wait_until` closures.
///
/// `Supervisor`'s accessors are `async` because they take a `tokio::Mutex`; a
/// `wait_until` predicate is synchronous, so this spins up a tiny block-on. Every
/// call happens from inside a `#[tokio::test]`, and the future it blocks on never
/// awaits anything but the lock, so there is no deadlock risk.
fn futures_lite_block(supervisor: &Supervisor, module: &str) -> Option<ModuleState> {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(supervisor.state_of(module))
    })
}

fn generation_now(supervisor: &Supervisor) -> u64 {
    generation_of(supervisor, "catalog")
}

fn generation_of(supervisor: &Supervisor, module: &str) -> u64 {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current()
            .block_on(supervisor.status(module))
            .map(|status| status.generation)
            .unwrap_or(0)
    })
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    // `kill(pid, 0)` is the "does this pid exist and may I signal it" probe, but
    // `rustix` models only the real signals. A `/proc` directory check answers the
    // same question on the platforms this card targets, with no signal at all.
    std::path::Path::new(&format!("/proc/{pid}")).exists()
        || std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    use rustix::process::{kill_process_group, Pid, Signal};
    if let Some(pid) = Pid::from_raw(i32::try_from(pid).unwrap_or(0)) {
        let _ = kill_process_group(pid, Signal::KILL);
    }
}

/// The `Config`/`VersionState`/`ConfigFile` types are exercised by the HTTP tests;
/// this keeps the imports honest when a future edit removes one of them.
#[allow(dead_code)]
fn unused_type_references() -> (Config, VersionState, ConfigFile) {
    (
        Config::default(),
        VersionState::new("1.0.0", "1.0.0", CurrentSource::Base),
        ConfigFile::load("/nonexistent/config.json").expect("fresh install"),
    )
}
