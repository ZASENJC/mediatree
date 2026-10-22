//! `mt-host`: the process `ADR-005` makes PID 1.
//!
//! # What it does, in order
//!
//! 1. **Start up** through [`host::bootstrap`]. A damaged `config.json` exits here,
//!    with the Chinese DIFF-006 message on stderr and a non-zero status — the host
//!    must not come up with `auth_configured == false`, because that re-opens
//!    `POST /api/auth/setup` to anyone (F-05).
//! 2. **Bind** `/run/mediatree/host/internal.sock`, the address modules call
//!    (`03 §3.1`), and serve the router on it.
//! 3. **Wait** for `SIGTERM` / `SIGINT`.
//! 4. **Forward `SIGTERM`**: `Supervisor::shutdown` sends `SIGTERM` to every module's
//!    process group, waits the 2 second grace of `04 §1`, then `SIGKILL`s whatever is
//!    left. `ADR-005`'s "负责监管，并转发 SIGTERM" is this step.
//!
//! # Why the socket, and not a TCP port
//!
//! `02 §3` rule 1: modules talk to host over a UDS, and the gateway never proxies
//! `/internal/*`. The *public* routes host owns (`/api/config`, `/api/version`,
//! `/api/modules`, `/api/capabilities`) are reached through the gateway, which
//! forwards them to this same socket (`03 §3.2`). One listener, two audiences, and
//! the `X-MT-Auth` header is what separates them.
//!
//! # Exit codes
//!
//! | code | meaning |
//! |---|---|
//! | 0 | `SIGTERM`/`SIGINT` handled, every child stopped |
//! | 1 | start-up refused (corrupt config, unusable `runtime.db`, no token) |
//! | 2 | the listener could not be bound |

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Arc;

use host::bootstrap::{bootstrap, BootstrapConfig, StartupError};
use host::http::router;
use host::supervisor::Recorder;
use host::version::ProcDockerProbe;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(code) => std::process::ExitCode::from(code),
    }
}

async fn run() -> Result<(), u8> {
    let config = BootstrapConfig::from_env();
    let probe = ProcDockerProbe::default();

    // 1. Start-up, with DIFF-006's refusal as the first check.
    let bootstrapped = match bootstrap(&config, &probe) {
        Ok(bootstrapped) => bootstrapped,
        Err(error @ StartupError::CorruptConfig(_)) => {
            // The message is already the Chinese operator text (DIFF-006). It goes to
            // stderr rather than the aggregated log: the log file is deliberately not
            // created until the config is known good, so a corrupt config cannot be
            // "fixed" by a restart loop that keeps appending to it.
            eprintln!("host: {error}");
            eprintln!("host: 启动中止（退出码 1）");
            return Err(1);
        }
        Err(error) => {
            eprintln!("host: {error}");
            return Err(1);
        }
    };

    // 2. The recorder: transitions go to runtime.db, the log and the registry.
    let runtime = Arc::clone(&bootstrapped.state.runtime);
    let registry = bootstrapped.state.registry_handle();
    bootstrapped
        .supervisor
        .install_recorder(Recorder {
            runtime: Some(runtime),
            log: Some(Arc::clone(&bootstrapped.log)),
            registry: Some(registry),
        })
        .await;

    // 3. The internal socket.
    let socket = bootstrapped.state.host_socket();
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
    let modules_root = bootstrapped.state.host_paths().data_dir.join("modules");
    let registry = bootstrapped.state.registry_handle();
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

    // 5. DIFF-009: schedule the one-shot `media_root = ''` migration, on its own task
    //    because storaged (the only writer, and a child of this process) may still be
    //    opening `browser.db`. The marker lives in runtime.db, so this is safe to
    //    repeat: an already-migrated database is a no-op.
    {
        let socket = bootstrapped.state.host_paths().storaged_socket;
        let token = bootstrapped.state.internal_token.to_string();
        let runtime = Arc::clone(&bootstrapped.state.runtime);
        tokio::spawn(async move {
            // The ledger read/write happen through short synchronous locks: a
            // `rusqlite::Connection` is `Send` but not `Sync`, so its guard must not be
            // held across the `await` inside the schedule.
            let check = || {
                let guard = runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                host::bootstrap::media_root_cleanup_applied(&guard)
                    .map_err(|error| error.to_string())
            };
            let mark = || {
                let guard = runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                host::bootstrap::mark_media_root_cleanup_applied(&guard)
                    .map_err(|error| error.to_string())
            };
            let result =
                host::bootstrap::schedule_media_root_cleanup(socket, token, check, mark).await;
            if result.already_applied {
                eprintln!("host: media_root='' 一次性迁移已执行过（runtime.db 有标记），跳过");
            } else if let Some(error) = &result.error {
                eprintln!("host: 启动迁移未能完成：{error}（下次启动会重试）");
            } else {
                eprintln!("host: 启动迁移已完成（admin.migrate，DIFF-009）；标记已写入 runtime.db");
            }
        });
    }

    // 6. Serve until a signal, then forward it to every child.
    let app = router(Arc::clone(&bootstrapped.state));
    let supervisor = bootstrapped.supervisor.clone();
    let served = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal());
    if let Err(error) = served.await {
        eprintln!("host: 服务异常退出: {error}");
        modules_handle.abort();
        supervisor.shutdown().await;
        return Err(2);
    }
    // `04 §1` / `ADR-005`: SIGTERM reaches every module's process group.
    eprintln!("host: 收到停止信号，正在转发 SIGTERM");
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
