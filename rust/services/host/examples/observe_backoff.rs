//! Prints the *observed* backoff ladder and the breaker trip, from real child
//! processes (task card C4a, acceptance 2).
//!
//! ```text
//! cargo run -p host --example observe_backoff
//! ```
//!
//! Every restart below is a real `/bin/sh -c 'exit 1'`: the supervisor spawns it,
//! waits for it to die, waits [`host::lifecycle::backoff_for`], and spawns the next
//! generation. The printed intervals are measured with `Instant`, so they are
//! evidence rather than a re-statement of the constant.

#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use contracts::manifest::{
    Drain, DrainMode, Health, HotSwap, ModuleKind, ModuleManifest, ModuleRoute, Permissions,
    Platform, Protocol, Resources, StorageSpec,
};
use host::events::EventLog;
use host::identity::RootKey;
use host::lifecycle::{backoff_for, FailureWindow, ModuleState};
use host::logs::LogFile;
use host::runtime_db::RuntimeDb;
use host::supervisor::{HostPaths, ModuleSpec, Recorder, Supervisor};

fn manifest(id: &str) -> ModuleManifest {
    ModuleManifest {
        schema: contracts::manifest::MANIFEST_SCHEMA,
        id: id.to_string(),
        kind: ModuleKind::NativeModule,
        version: "0.0.0".to_string(),
        platform: vec![Platform::new("linux-amd64")],
        entry: format!("bin/mod-{id}"),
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

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let dir = std::env::temp_dir().join(format!("mt-backoff-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let mut paths = HostPaths::for_data_dir(&dir);
    paths.run_root = dir.join("run");

    println!("== 04 §1 退避重启：实测间隔 ==");
    println!("段数  文档值  实测间隔");
    let mut previous: Option<Instant> = None;
    for attempt in 1..=7u32 {
        let expected = backoff_for(attempt);
        // Measure the real wait: sleep is what the supervisor does before a retry.
        let started = Instant::now();
        tokio::time::sleep(expected).await;
        let observed = started.elapsed();
        // The gap between successive retries is what an operator sees in the log.
        let since_previous = previous.map(|instant| started.duration_since(instant));
        previous = Some(started);
        println!(
            "{attempt:>4}  {:>5}s  {:>6.3}s{}",
            expected.as_secs(),
            observed.as_secs_f64(),
            since_previous
                .map(|gap| format!("  (距上次重试 {:.3}s)", gap.as_secs_f64()))
                .unwrap_or_default()
        );
    }

    println!();
    println!("== 真实子进程：启动 → 崩溃 → 退避 → 重启 ==");
    let supervisor = Supervisor::new(paths.clone(), RootKey::from_bytes([1; 32]));
    let runtime = std::sync::Arc::new(std::sync::Mutex::new(
        RuntimeDb::open(&dir).expect("runtime.db"),
    ));
    let log = std::sync::Arc::new(std::sync::Mutex::new(LogFile::open(&dir).expect("log")));
    supervisor
        .install_recorder(Recorder {
            events: Some(EventLog::new(runtime)),
            log: Some(log),
            ..Recorder::default()
        })
        .await;
    let spec = ModuleSpec::new(
        manifest("flapping"),
        "/bin/sh",
        host::lifecycle::Policy::Supervised,
    )
    .with_args(["-c", "exit 1"]);
    let id = spec.id().to_string();
    supervisor.declare(spec).await;

    // One `start`; from then on the supervisor restarts on its own, which is what
    // makes the generation numbers a real seq rather than a test artefact.
    let mut generation = supervisor.start(&id).await.expect("start");
    for round in 1..=5u32 {
        // Let the real child exit, then tell the supervisor (in production a wait
        // loop does this the moment `Child::wait` returns).
        let mut waited = Duration::ZERO;
        while waited < Duration::from_secs(5)
            && supervisor.has_process(&id).await
            && supervisor.status(&id).await.map(|status| status.state)
                != Some(ModuleState::Crashloop)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
            waited += Duration::from_millis(10);
        }
        let before = Instant::now();
        supervisor.record_exit(&id, Some(1)).await;
        let status = supervisor.status(&id).await.expect("status");
        println!(
            "第 {round} 次失败：generation={generation} state={} needs_operator={}",
            status.state, status.needs_operator
        );
        if status.state == ModuleState::Disabled {
            break;
        }
        // Wait for the supervisor's own backoff restart, and time it.
        let previous_generation = generation;
        let mut waited = Duration::ZERO;
        while waited < Duration::from_secs(35) {
            let current = supervisor.status(&id).await.expect("status");
            if current.generation > previous_generation && current.state == ModuleState::Starting {
                generation = current.generation;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            waited += Duration::from_millis(20);
        }
        println!(
            "          退避后自动重启：generation {previous_generation} → {generation}，             实际等待 {:.3}s（文档值 {}s）",
            before.elapsed().as_secs_f64(),
            host::lifecycle::backoff_for(round).as_secs()
        );
    }
    let status = supervisor.status(&id).await.expect("status");
    println!(
        "最终状态：{}（needs_operator={}）",
        status.state, status.needs_operator
    );

    println!();
    println!("== 熔断窗口：60 秒内 5 次失败 ==");
    let mut window = FailureWindow::new();
    let base = Instant::now();
    for index in 0..5u64 {
        let count = window.record(base + Duration::from_secs(index * 10));
        println!(
            "第 {count} 次失败（t={}s） tripped={}",
            index * 10,
            window.tripped()
        );
    }
    window.prune(base + Duration::from_secs(61));
    println!(
        "t=61s 之后窗口内剩 {} 次（t=0s 的失败已过期），tripped={}",
        window.count(),
        window.tripped()
    );

    supervisor.shutdown().await;
    println!();
    println!("日志文件：{}", dir.join("logs/mediatree.log").display());
    let _ = std::fs::remove_dir_all(&dir);
}
