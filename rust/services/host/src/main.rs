//! `mt-host`: the container's PID 1.
//!
//! `mt-host` alone supervises the installation until SIGTERM or SIGINT;
//! `mt-host reset-admin [用户名]` replaces the administrator account.
//! Exit codes: 0 stopped as asked, 1 start-up refused, 2 the socket is unusable.

#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use host::bootstrap::{bootstrap, BootstrapConfig};
use host::http::router;
use host::supervisor::Recorder;
use host::version::ProcDockerProbe;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let config = match BootstrapConfig::from_env() {
        Ok(config) => config,
        Err(error) => return refuse(&error.to_string()),
    };
    match arguments[..] {
        [] => {}
        ["reset-admin"] => return reset_admin(None, &config),
        ["reset-admin", name] => return reset_admin(Some(name), &config),
        _ => return refuse("用法：mt-host [reset-admin [用户名]]（密码从标准输入读取）"),
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return refuse(&format!("无法启动异步运行时：{error}")),
    };
    match runtime.block_on(run(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => ExitCode::from(code),
    }
}

fn refuse(reason: &str) -> ExitCode {
    eprintln!("host: {reason}");
    ExitCode::from(1)
}

fn reset_admin(name: Option<&str>, config: &BootstrapConfig) -> ExitCode {
    match host::reset_admin::run(name, config) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(reason) => refuse(&reason),
    }
}

async fn run(config: BootstrapConfig) -> Result<(), u8> {
    let bootstrapped = bootstrap(&config, &ProcDockerProbe::default()).map_err(|error| {
        // The log file does not exist yet, so this goes to stderr only.
        eprintln!("host: {error}");
        1u8
    })?;

    // 2. The recorder: transitions go to runtime.db, the log and the registry.
    let registry = Arc::clone(&bootstrapped.state.capabilities);
    bootstrapped
        .supervisor
        .install_recorder(Recorder {
            events: Some(bootstrapped.state.events.clone()),
            log: Some(Arc::clone(&bootstrapped.log)),
            registry: Some(registry),
            tasks: Some(bootstrapped.state.tasks.clone()),
        })
        .await;

    // 3. The internal socket.
    let socket = bootstrapped.supervisor.paths().host_socket.clone();
    if let Some(parent) = socket.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!("host: 无法创建 {}: {error}", parent.display());
            return Err(2);
        }
    }
    // A stale socket from a previous run would make `bind` fail with EADDRINUSE.
    let _ = std::fs::remove_file(&socket);
    let listener = match tokio::net::UnixListener::bind(&socket) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("host: 无法监听 {}: {error}", socket.display());
            return Err(2);
        }
    };
    lock_down(&socket);
    eprintln!("host: 已监听 {}", socket.display());

    // 4. Module discovery, start-up, and the two loops (`02 §1`, `04 §1`).
    //
    //    This block is the production caller `Supervisor::declare` /
    //    `record_ready_probe` / `record_exit` never had (P1 report §3 defects 1 and 5).
    //    It runs on its own task so the internal socket starts accepting first: a
    //    module's SDK may read `/internal/config` while it mounts, and a listener that
    //    nobody is accepting on would make that call wait for the whole discovery pass.
    let supervisor = bootstrapped.supervisor.clone();
    let modules_root = bootstrapped.supervisor.paths().data_dir.join("modules");
    let registry = Arc::clone(&bootstrapped.state.capabilities);
    let modules_handle = tokio::spawn({
        let supervisor = supervisor.clone();
        async move {
            let discovery = match host::modules::discover(&modules_root) {
                Ok(discovery) => discovery,
                Err(error) => {
                    // The directory exists but cannot be listed. Refusing to start the
                    // host would turn a permissions problem into a dead container, so
                    // this is reported and the host runs with no modules — which
                    // `/api/modules` shows as an empty list rather than a lie.
                    eprintln!("host: 模块发现失败：{error}（不启动任何模块）");
                    return host::modules::Running::default();
                }
            };
            for (id, reason) in &discovery.skipped {
                eprintln!("host: 跳过模块 {id}：{reason}");
            }
            let problems = {
                let mut registry = registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                host::modules::register_capabilities(&mut registry, &discovery)
            };
            for problem in problems {
                eprintln!("host: 能力注册问题：{problem}");
            }
            let started = host::modules::start_all(&supervisor, &discovery).await;
            eprintln!(
                "host: 已声明并启动 {} 个模块（{}）",
                started.len(),
                if started.is_empty() {
                    "data/modules 下没有 module.json".to_string()
                } else {
                    started.join(", ")
                }
            );
            host::modules::start_loops(supervisor)
        }
    });

    // 5. The one-time library migration, once storaged accepts connections.
    {
        let supervisor = bootstrapped.supervisor.clone();
        let runtime = Arc::clone(&bootstrapped.state.runtime);
        tokio::spawn(async move {
            let socket = supervisor.paths().storaged_socket.clone();
            let root = supervisor.root_key();
            let wait = host::migration::WAIT_FOR_WRITER;
            match host::migration::run_once(&runtime, &socket, root, wait).await {
                Ok(true) => eprintln!("host: 一次性数据迁移已完成"),
                Ok(false) => {}
                Err(error) => eprintln!("host: 数据迁移未完成，下次启动重试：{error}"),
            }
        });
    }

    let events = bootstrapped.state.events.clone();
    let retention = tokio::spawn(async move {
        let mut hourly = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            hourly.tick().await;
            let events = events.clone();
            let _ = tokio::task::spawn_blocking(move || events.prune()).await;
        }
    });

    // 6. Serve until a signal, then forward it to every child.
    let app = router(Arc::clone(&bootstrapped.state));
    let supervisor = bootstrapped.supervisor.clone();
    let events = bootstrapped.state.events.clone();
    let served = axum::serve(listener, app).with_graceful_shutdown(async move {
        shutdown_signal().await;
        events.close();
    });
    if let Err(error) = served.await {
        eprintln!("host: 服务异常退出: {error}");
        modules_handle.abort();
        supervisor.shutdown().await;
        return Err(2);
    }
    // `04 §1` / `ADR-005`: SIGTERM reaches every module's process group.
    eprintln!("host: 收到停止信号，正在转发 SIGTERM");
    retention.abort();
    // Stop the loops first: the probe would otherwise keep counting failures against
    // children that are being terminated, and `shutdown` would race a `record_exit`
    // that schedules a restart of a module it is about to stop.
    modules_handle.abort();
    supervisor.shutdown().await;
    Ok(())
}

/// Waits for `SIGTERM` or `SIGINT`.
///
/// `tokio::signal` is why the crate enables tokio's `signal` feature; there is no
/// hand-written handler, and therefore no `unsafe` (`libc::signal`).
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let Ok(mut terminate) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        let Ok(mut interrupt) = signal(SignalKind::interrupt()) else {
            let _ = terminate.recv().await;
            return;
        };
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Restores the socket's mode to `0600`, so only the runtime user can dial it
/// (`03 §3.1` puts the directory at `0700`; this narrows the socket itself).
fn lock_down(socket: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = std::fs::metadata(socket) {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o600);
            let _ = std::fs::set_permissions(socket, permissions);
        }
    }
    let _ = socket;
}
