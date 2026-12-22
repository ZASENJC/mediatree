//! The loops that notice what running processes do.

mod support;

use std::time::Duration;

use host::lifecycle::ModuleState;
use support::{manifest, wait_for, Harness};

#[tokio::test(flavor = "multi_thread")]
async fn three_failed_probes_degrade_a_module_and_one_success_restores_it() {
    let host = Harness::new().await;
    host.run(manifest("catalog", "native-module", |_| {})).await;
    let supervisor = &host.state.supervisor;
    for expected in [
        ModuleState::Ready,
        ModuleState::Ready,
        ModuleState::Degraded,
    ] {
        supervisor.record_ready_probe("catalog", false).await;
        assert_eq!(supervisor.state_of("catalog").await, Some(expected));
    }
    supervisor.record_ready_probe("catalog", true).await;
    assert_eq!(
        supervisor.state_of("catalog").await,
        Some(ModuleState::Ready)
    );
    supervisor.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_process_is_noticed_and_replaced() {
    let host = Harness::new().await;
    host.run(manifest("catalog", "native-module", |_| {})).await;
    let supervisor = host.state.supervisor.clone();
    let first = supervisor.process_pid("catalog").await.expect("pid");
    let _loops = host::modules::watch(&supervisor);

    let killed = std::process::Command::new("kill")
        .args(["-9", &first.to_string()])
        .status();
    assert!(killed.expect("kill").success());
    wait_for("a new process", Duration::from_secs(5), async || {
        let status = supervisor.status("catalog").await.expect("status");
        status.generation == 2 && status.state == ModuleState::Starting
    })
    .await;
    assert_ne!(supervisor.process_pid("catalog").await, Some(first));
    supervisor.shutdown().await;
}
