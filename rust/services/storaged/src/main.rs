//! `mt-storaged`: opens `browser.db` and serves the internal socket.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use storaged::auth::RootKey;
use storaged::http::{self, AppState};
use storaged::{ErrorCode, Service, ServiceConfig, Writer, DATABASE_FILE};

/// How long a starting process waits for its predecessor to let go of the database.
const WAIT_FOR_DATABASE: Duration = Duration::from_secs(20);
/// How long running requests may finish after a stop signal. The host kills after eight
/// seconds (`STORAGED_GRACE`), or sooner when the whole container stops.
const DRAIN: Duration = Duration::from_secs(7);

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
    std::fs::create_dir_all(&env.data_dir)
        .map_err(|error| format!("无法创建 {}：{error}", env.data_dir.display()))?;
    let writer = open_writer(&env)?;
    let config = ServiceConfig {
        builtin_scrapers: env.builtin_scrapers,
        ..ServiceConfig::default()
    };
    let service = Service::new(writer, config).map_err(|error| format!("无法启动：{error}"))?;
    let service = Arc::new(service);
    let state = AppState::new(Arc::clone(&service), env.root);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("无法创建运行时：{error}"))?;
    let socket = env.socket;
    let result = runtime.block_on(async move {
        let (stopping, stopped) = tokio::sync::oneshot::channel();
        let serving = http::serve_uds(&socket, state, async move {
            shutdown_signal().await;
            let _ = stopping.send(());
        });
        let overdue = async move {
            match stopped.await {
                Ok(()) => tokio::time::sleep(DRAIN).await,
                Err(_) => std::future::pending().await,
            }
        };
        // Only the next start can settle a restore that stopped halfway.
        let closed = async move {
            while !service.writer().needs_restart() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        tokio::select! {
            result = serving => result.map_err(|error| format!("监听 {} 失败：{error}", socket.display())),
            () = closed => Err("恢复没有完成，重启后自动还原到恢复之前的数据".to_string()),
            () = overdue => Err("停止时仍有请求未完成，未提交的写入会回滚".to_string()),
        }
    });
    runtime.shutdown_background();
    result
}

fn open_writer(env: &Environment) -> Result<Writer, String> {
    let deadline = Instant::now() + WAIT_FOR_DATABASE;
    loop {
        match Writer::open(&env.db_path, &env.data_dir) {
            Err(error) if error.code == ErrorCode::Busy && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(200));
            }
            result => {
                return result
                    .map_err(|error| format!("无法打开 {}：{error}", env.db_path.display()))
            }
        }
    }
}

struct Environment {
    socket: PathBuf,
    root: RootKey,
    data_dir: PathBuf,
    db_path: PathBuf,
    builtin_scrapers: bool,
}

impl Environment {
    fn read() -> Result<Self, String> {
        let path = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let root = std::env::var("MT_INTERNAL_ROOT")
            .ok()
            .and_then(|text| RootKey::parse(&text))
            .ok_or("MT_INTERNAL_ROOT 缺失或格式不对，应由 mt-host 注入")?;
        let data_dir = path("MT_DATA_DIR").unwrap_or_else(|| PathBuf::from("data"));
        let socket = path("MT_SOCKET").or_else(|| path("MT_STORAGED_SOCKET"));
        Ok(Self {
            socket: socket.ok_or("缺少 MT_SOCKET，应由 mt-host 注入")?,
            root,
            db_path: path("MT_DB_PATH").unwrap_or_else(|| data_dir.join(DATABASE_FILE)),
            data_dir,
            builtin_scrapers: std::env::var("ENABLE_BUILTIN_SCRAPER_PLUGINS")
                .map_or(true, |text| !is_off(&text)),
        })
    }
}

/// The spellings of `false` that Python's settings accept.
fn is_off(text: &str) -> bool {
    ["0", "off", "f", "false", "n", "no"].contains(&text.trim().to_ascii_lowercase().as_str())
}

async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut terminate), Ok(mut interrupt)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
}
