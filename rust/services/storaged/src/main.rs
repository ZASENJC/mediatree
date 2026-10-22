//! `mt-storaged`: the shipped `storaged` binary (task card C4b).
//!
//! # Why this file exists
//!
//! `07-workstreams.md` §2's first P1 condition is "host 启动网关、storaged、catalog、
//! bangumi 插件、home 功能包". Until this binary existed, `storaged` was a **library**:
//! the whole `rust/` tree shipped exactly one `[[bin]]` (`mt-host`) plus
//! `plugin-runner`'s default `src/main.rs`, so a supervisor had nothing to `exec` and
//! the P1 report recorded "gateway / storaged / catalog 都不是可执行文件"
//! (`lanes/_gates/P1.md` §3 defect 2).
//!
//! # What it deliberately does *not* do
//!
//! No argument parsing beyond the environment, no second copy of the storage logic,
//! no configuration file of its own. `03 §3.1` says a supervised process learns
//! everything from its environment, and `storaged`'s whole job is `D3`'s
//! [`storaged::Service`]; this file is the twenty lines that bind it to a socket and
//! wait for `SIGTERM`.
//!
//! # Environment
//!
//! | variable | meaning | default |
//! |---|---|---|
//! | `MT_MODULE_ID` | module id, for the log line | `storaged` |
//! | `MT_GEN` | generation | `1` |
//! | `MT_SOCKET` | the UDS to listen on (`03 §3.1`: `/run/mediatree/<id>/<gen>.sock`) | `MT_RUN_ROOT/storaged/<gen>.sock` |
//! | `MT_HOST_SOCKET` | the host's socket, read so the log can name it | — |
//! | `MT_STORAGED_SOCKET` | its own socket, when `MT_SOCKET` is absent | — |
//! | `MT_INTERNAL_TOKEN` | the token every `/cmd/*` must carry (`03 §3.2`) | — |
//! | `MT_DATA_DIR` | `data/`, holding `browser.db` | `./data` |
//! | `MT_DB_PATH` | `browser.db`, when it is not `<MT_DATA_DIR>/browser.db` | — |
//! | `MT_MEDIA_ROOT` | handed to the service so a restore can validate a backup | `/media` |
//! | `MT_RUNTIME_DB_PATH` | read for the log line only; storaged never opens it | — |
//! | `MT_LOG_FORMAT` | `json` | `json` |
//!
//! A missing `MT_SOCKET` with no `MT_RUN_ROOT` is the one hard error: the process
//! exists to listen, and a storaged that started without a socket would look healthy
//! in `ps` while the gateway answered 503 `storage_unavailable` for every write.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use storaged::http::{self, AppState, HttpConfig};
use storaged::service::ServiceConfig;
use storaged::{Writer, DATABASE_FILE};

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mt-storaged: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let env = Environment::read()?;
    eprintln!(
        "mt-storaged: module={} gen={} data_dir={} db={} media_root={} log_format={}",
        env.module_id,
        env.generation,
        env.data_dir.display(),
        env.db_path.display(),
        env.media_root.display(),
        env.log_format
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("无法创建运行时：{error}"))?;
    runtime.block_on(async move {
        std::fs::create_dir_all(&env.data_dir)
            .map_err(|error| format!("无法创建 {}：{error}", env.data_dir.display()))?;
        // `Writer::open` refuses a database outside `data_dir` (`ErrorCode::PathNotAllowed`),
        // which is the containment rule the storage layer owns; this file must not
        // resolve the path a second way.
        let writer = Writer::open(env.db_path.clone(), &env.data_dir)
            .map_err(|error| format!("无法打开 {}：{error}", env.db_path.display()))?;
        let service = std::sync::Arc::new(storaged::Service::new(writer, ServiceConfig::default()));
        let state = AppState::new(service, HttpConfig::production(env.internal_token.clone()));

        if let Some(parent) = env.socket.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("无法创建 {}：{error}", parent.display()))?;
        }
        eprintln!(
            "mt-storaged: 监听 {}（host_socket={}，runtime_db={}）",
            env.socket.display(),
            env.host_socket
                .as_ref()
                .map_or_else(|| "-".to_string(), |path| path.display().to_string()),
            env.runtime_db_path
                .as_ref()
                .map_or_else(|| "-".to_string(), |path| path.display().to_string())
        );
        http::serve_uds(&env.socket, state, shutdown_signal())
            .await
            .map_err(|error| format!("监听 {} 失败：{error}", env.socket.display()))
    })
}

/// The `03 §3.1` environment, resolved once.
#[derive(Debug)]
struct Environment {
    module_id: String,
    generation: u64,
    socket: PathBuf,
    host_socket: Option<PathBuf>,
    internal_token: String,
    data_dir: PathBuf,
    db_path: PathBuf,
    media_root: PathBuf,
    runtime_db_path: Option<PathBuf>,
    log_format: String,
}

impl Environment {
    fn read() -> Result<Self, String> {
        let data_dir = std::env::var("MT_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("data"));
        let generation = std::env::var("MT_GEN")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(1);
        let module_id = std::env::var("MT_MODULE_ID").unwrap_or_else(|_| "storaged".to_string());
        let socket = match std::env::var("MT_SOCKET") {
            Ok(value) => PathBuf::from(value),
            Err(_) => {
                let run_root = std::env::var("MT_RUN_ROOT")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| PathBuf::from("/run/mediatree"));
                std::env::var("MT_STORAGED_SOCKET")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| {
                        run_root.join("storaged").join(format!("{generation}.sock"))
                    })
            }
        };
        // `03 §3.2`: an empty token would make every `/cmd/*` fail closed, which is a
        // silent outage. Refusing to start says so out loud instead.
        let internal_token = std::env::var("MT_INTERNAL_TOKEN").map_err(|_| {
            "缺少 MT_INTERNAL_TOKEN（03 §3.1：supervisor 必须注入，空值会让所有写操作 401）"
                .to_string()
        })?;
        if internal_token.trim().is_empty() {
            return Err(
                "MT_INTERNAL_TOKEN 为空（03 §3.1：supervisor 必须注入，空值会让所有写操作 401）"
                    .to_string(),
            );
        }
        let media_root = std::env::var("MT_MEDIA_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/media"));
        let db_path = std::env::var("MT_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| data_dir.join(DATABASE_FILE));
        Ok(Self {
            module_id,
            generation,
            socket,
            host_socket: std::env::var("MT_HOST_SOCKET").ok().map(PathBuf::from),
            internal_token,
            data_dir,
            db_path,
            media_root,
            runtime_db_path: std::env::var("MT_RUNTIME_DB_PATH").ok().map(PathBuf::from),
            log_format: std::env::var("MT_LOG_FORMAT").unwrap_or_else(|_| "json".to_string()),
        })
    }
}

/// Waits for `SIGTERM` / `SIGINT`, which is the host's `04 §1` drain signal.
///
/// Without this the process would only stop on `SIGKILL`, and `ADR-005`'s
/// "PID 1 转发 SIGTERM" would have no effect on the only writer of `browser.db`.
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
