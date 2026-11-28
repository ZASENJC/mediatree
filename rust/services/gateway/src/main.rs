//! `mt-gateway`: the shipped `gateway` binary (task card C4b).
//!
//! # Why this file exists
//!
//! `services/gateway` was a **library**. `07-workstreams.md` §2's first P1 condition
//! is "host 启动网关 …", and a supervisor can only `exec` a file, so the condition was
//! unmeetable by construction — the P1 report recorded "gateway / storaged / catalog
//! 都不是可执行文件" (`lanes/_gates/P1.md` §3 defect 2).
//!
//! # What it does, and what it does not
//!
//! It reads `03 §3.1`'s environment, builds `gateway::build_router`'s router and
//! serves it on `MT_SOCKET`, then waits for `SIGTERM`. Nothing else: every auth
//! decision, every header rule, the frozen allowlist, the SPA fallback and the UDS
//! proxy stay in the library (`C5`), and this file adds no behaviour to them.
//!
//! Three things it must add, because no library has them:
//!
//! 1. **`/internal/health` and `/internal/ready`.** `03 §3.3` requires every process
//!    to answer them, and the gateway's own router deliberately answers only the six
//!    contract rows plus `/api/download-token` (C5's scope). A supervisor that cannot
//!    probe its gateway would leave it `starting` forever, which is the `degraded`
//!    path in reverse.
//! 2. **Registering `host` as a routable endpoint.** `contracts/routes.yaml` gives
//!    `host.version`, `host.config.get` and `host.config.save` to owner `host`, and
//!    `RoutingTable::empty()` answers 503 `module_unavailable` + `module:"host"` for
//!    all three until *something* publishes an endpoint named `host`. Until now
//!    nothing did — the P1 report's 3.2b (`lanes/_gates/P1.md` §3 defect 4) — so
//!    `GET /api/version` was 503 while `mt-host` had it bound on its own socket. The
//!    endpoint is `MT_HOST_SOCKET` at generation 1: the host is not hot-swappable
//!    (`03 §2` makes it `restart-only`), so its generation never moves.
//!
//! 3. **Resolving administrator state before listening.** Startup combines persisted
//!    credentials with the environment. A first installation needs positive confirmation
//!    from the host. If the state cannot be established, startup fails with a diagnostic.
//!
//! # Environment
//!
//! | variable | meaning | default |
//! |---|---|---|
//! | `MT_MODULE_ID` / `MT_GEN` | identity, for the log line and the socket name | `gateway` / `1` |
//! | `MT_SOCKET` | the UDS to listen on | `MT_RUN_ROOT/gateway/<gen>.sock` |
//! | `MT_HOST_SOCKET` | logged; the route table's source once C4/C5's push lands | — |
//! | `MT_STORAGED_SOCKET` | `/api/health`'s database probe | `<run_root>/storaged/1.sock` |
//! | `MT_INTERNAL_TOKEN` | `X-MT-Internal-Token` for every module call (`03 §3.2`) | — |
//! | `MT_DATA_DIR` | `config.json` and the `/api/health` write probe | `./data` |
//! | `MT_MEDIA_ROOT` | passed through to modules; the gateway itself does not read it | `/media` |
//! | `MT_DB_PATH` / `MT_RUNTIME_DB_PATH` | read for the log line only | — |
//! | `MT_LOG_FORMAT` | `json` | `json` |
//! | `MT_DIST_DIR` | `frontend/dist`, for the SPA and `/assets/*` | `<data_dir>/../frontend/dist` if it exists |
//! | `MT_LISTEN` | `host:port`, when the deployment terminates HTTP at the gateway | `0.0.0.0:80` |
//!
//! # Why it listens on a UDS *and* (optionally) on TCP
//!
//! `02 §1` shows the browser reaching `mt-gateway` on `HTTP :80`, while the same
//! section shows modules reaching it over UDS. Both are true at different edges: the
//! gateway is the process holding the TCP listener, and the UDS is how a test (and a
//! sidecar) drives the same router without a port. `MT_LISTEN` empty disables the TCP
//! listener, which is what a card that only wants the supervisor's evidence uses.

#![forbid(unsafe_code)]

mod startup_auth;

use std::path::PathBuf;

use axum::routing::get;

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mt-gateway: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let env = Environment::read()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("无法创建运行时：{error}"))?;
    let auth = runtime.block_on(startup_auth::credentials(
        &env.data_dir,
        env.host_socket.as_deref(),
        &env.internal_token,
        env.generation,
        // C14 must authenticate both endpoints and bind the gateway generation.
        // The deployed shared-token client cannot carry a legacy credential.
        None,
        startup_auth::environment,
    ))?;
    eprintln!(
        "mt-gateway: module={} gen={} socket={} host_socket={} storaged_socket={} data_dir={} \
         dist={} auth_configured={} tcp={}",
        env.module_id,
        env.generation,
        env.socket.display(),
        env.host_socket
            .as_ref()
            .map_or_else(|| "-".to_string(), |path| path.display().to_string()),
        env.storaged_socket.display(),
        env.data_dir.display(),
        env.dist_dir
            .as_ref()
            .map_or_else(|| "-".to_string(), |path| path.display().to_string()),
        auth.configured(),
        env.listen.as_deref().unwrap_or("-")
    );

    let mut config = gateway::GatewayConfig::api_only(&env.data_dir, env.internal_token.clone());
    config.dist_dir = env.dist_dir.clone();
    config.storaged_socket = Some(env.storaged_socket.display().to_string());
    config.default_port = env
        .listen
        .as_deref()
        .and_then(|listen| listen.rsplit_once(':'))
        .map_or_else(|| "80".to_string(), |(_, port)| port.to_string());
    let mut routes = gateway::routing::RoutingTable::empty();
    // `02 §1`: the host owns `/api/config` and `/api/version`, and the gateway
    // forwards those three rows to `mt-host`'s own socket. Publishing the endpoint
    // here is the one registration nothing else does: the host is `restart-only`
    // (`03 §2`), so its generation is always 1 and it never appears in a swap.
    if let Some(host_socket) = env.host_socket.as_ref() {
        routes.set(gateway::routing::ModuleEndpoint::new(
            "host",
            1,
            host_socket.display().to_string(),
        ));
        eprintln!("mt-gateway: host 端点已注册（{}）", host_socket.display());
    } else {
        // Honest, not fatal: an API-only test gateway legitimately has no host. The
        // three rows then answer 503 `module:"host"`, which is what 02 §4 says an
        // unavailable module does.
        eprintln!(
            "mt-gateway: 没有 MT_HOST_SOCKET，/api/version 与 /api/config 将返回 503 module=host"
        );
    }

    let (router, lease) = auth.router(config, routes)?;
    let router = router
        // `03 §3.3`: the two endpoints every process answers. They are added here
        // rather than in the library because `02 §2.1` gives the gateway exactly six
        // public rows, and a seventh inside the allowlist would be a contract change.
        .route("/internal/health", get(internal_health))
        .route("/internal/ready", get(internal_ready));

    runtime.block_on(async move {
        let bind = bind_listeners(&env);
        let (listener, tcp, _socket_path) = match &lease {
            Some(lease) => lease.during(bind).await??,
            None => bind.await?,
        };
        let serve = serve_listeners(listener, tcp, router);
        match lease {
            Some(lease) => tokio::select! {
                biased;
                () = lease.invalidated() => Err("旧版管理员校验已失效，网关退出以重新确认身份。".into()),
                result = serve => result,
            },
            None => serve.await,
        }
    })
}

async fn serve_listeners(
    listener: tokio::net::UnixListener,
    tcp: Option<tokio::net::TcpListener>,
    router: axum::Router,
) -> Result<(), String> {
    use gateway::connection::TrackedListener;

    let router = router.into_make_service_with_connect_info::<gateway::ConnectionClosed>();
    let listener = TrackedListener(listener);
    match tcp {
        Some(tcp) => {
            let tcp = TrackedListener(tcp);
            tokio::select! {
                result = axum::serve(listener, router.clone()).with_graceful_shutdown(
                    shutdown_signal(),
                ) => result.map_err(|error| format!("UDS 服务异常退出：{error}"))?,
                result = axum::serve(tcp, router)
                    .with_graceful_shutdown(shutdown_signal()) => {
                    result.map_err(|error| format!("TCP 服务异常退出：{error}"))?
                }
            }
            Ok(())
        }
        None => axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_signal())
            .await
            .map_err(|error| format!("UDS 服务异常退出：{error}")),
    }
}

/// Bind the two configured listeners. Legacy activation fences each poll, including
/// an asynchronous TCP address lookup, against the same revision verified at startup.
async fn bind_listeners(
    env: &Environment,
) -> Result<
    (
        tokio::net::UnixListener,
        Option<tokio::net::TcpListener>,
        OwnedSocketPath,
    ),
    String,
> {
    let tcp = match env.listen.as_deref() {
        Some(address) => {
            let listener = tokio::net::TcpListener::bind(address)
                .await
                .map_err(|error| format!("无法监听 {address}：{error}"))?;
            let bound = listener
                .local_addr()
                .map_err(|error| format!("无法读取 HTTP 监听地址：{error}"))?;
            eprintln!("mt-gateway: HTTP 监听 {bound}");
            Some(listener)
        }
        None => None,
    };

    if let Some(parent) = env.socket.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("无法创建 {}：{error}", parent.display()))?;
    }
    // A stale socket from a previous generation makes `bind` fail with
    // EADDRINUSE; the generation number is in the filename, so any file there
    // belongs to a finished process.
    let _ = std::fs::remove_file(&env.socket);
    let listener = tokio::net::UnixListener::bind(&env.socket)
        .map_err(|error| format!("无法监听 {}：{error}", env.socket.display()))?;
    let owned =
        OwnedSocketPath::record(&env.socket).map_err(|_| "无法确认已绑定的网关 socket。")?;
    restrict(&env.socket);
    eprintln!("mt-gateway: 监听 {}", env.socket.display());

    Ok((listener, tcp, owned))
}

/// Removing a stale path on cancellation or shutdown must never unlink a replacement.
struct OwnedSocketPath {
    path: PathBuf,
    device: u64,
    inode: u64,
}
impl OwnedSocketPath {
    fn record(path: &std::path::Path) -> std::io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        Ok(Self {
            path: path.into(),
            device: meta.dev(),
            inode: meta.ino(),
        })
    }
}
impl Drop for OwnedSocketPath {
    fn drop(&mut self) {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if let Ok(meta) = std::fs::symlink_metadata(&self.path) {
            if meta.file_type().is_socket() && (meta.dev(), meta.ino()) == (self.device, self.inode)
            {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

/// `GET /internal/health` — `03 §3.3`: "进程能响应就返回 200".
///
/// No token check, exactly like `storaged`'s and the SDK's own: the endpoint says
/// nothing that is not already visible in `ps`, and requiring the token would make a
/// supervisor's first probe fail on a process whose token has not been read yet.
async fn internal_health() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({ "ok": true }))
}

/// `GET /internal/ready` — the gateway's readiness is "the router is serving".
///
/// Deliberately **not** a function of any module: `02 §4` makes a dead module a 503
/// on its own routes, not a gateway that refuses everything. `/api/health` is where
/// the storage check lives, because that is the contract row the frontend polls.
async fn internal_ready() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({ "ok": true }))
}

/// The `03 §3.1` environment, resolved once.
#[derive(Debug)]
struct Environment {
    module_id: String,
    generation: u64,
    socket: PathBuf,
    host_socket: Option<PathBuf>,
    storaged_socket: PathBuf,
    internal_token: String,
    data_dir: PathBuf,
    dist_dir: Option<PathBuf>,
    listen: Option<String>,
}

impl Environment {
    fn read() -> Result<Self, String> {
        let data_dir = std::env::var_os("MT_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("data"));
        let generation = std::env::var("MT_GEN")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(1);
        let module_id = std::env::var("MT_MODULE_ID").unwrap_or_else(|_| "gateway".to_string());
        let run_root = std::env::var("MT_RUN_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/run/mediatree"));
        let socket = std::env::var("MT_SOCKET")
            .map(PathBuf::from)
            .unwrap_or_else(|_| run_root.join(&module_id).join(format!("{generation}.sock")));
        let storaged_socket = std::env::var("MT_STORAGED_SOCKET")
            .map(PathBuf::from)
            .unwrap_or_else(|_| run_root.join("storaged/1.sock"));
        let internal_token = std::env::var("MT_INTERNAL_TOKEN").map_err(|_| {
            "缺少 MT_INTERNAL_TOKEN（03 §3.1：supervisor 必须注入；空值会让网关无法向模块发内部请求）"
                .to_string()
        })?;
        if internal_token.trim().is_empty() {
            return Err(
                "MT_INTERNAL_TOKEN 为空（03 §3.1：supervisor 必须注入；空值会让网关无法向模块发内部请求）"
                    .to_string(),
            );
        }
        // `MT_DIST_DIR` first, then the container layout `05 §7` describes
        // (`bin/mt-gateway` next to `frontend/dist`), then nothing. A missing
        // directory is not an error: `GatewayConfig::dist_dir = None` is C5's
        // documented "API only" mode.
        let dist_dir = std::env::var("MT_DIST_DIR")
            .map(PathBuf::from)
            .ok()
            .or_else(|| {
                let candidate = data_dir.join("../frontend/dist");
                candidate.is_dir().then_some(candidate)
            })
            .filter(|path| path.is_dir());
        let listen = std::env::var("MT_LISTEN").ok().or_else(|| {
            // `MT_LISTEN` unset: the container default of `02 §1` (`:80`). An empty
            // value is the explicit "no TCP listener" spelling.
            Some("0.0.0.0:80".to_string())
        });
        let listen = listen.filter(|value| !value.trim().is_empty());
        Ok(Self {
            module_id,
            generation,
            socket,
            host_socket: std::env::var_os("MT_HOST_SOCKET").map(PathBuf::from),
            storaged_socket,
            internal_token,
            data_dir,
            dist_dir,
            listen,
        })
    }
}

/// `chmod 0600` on the socket, so only the runtime user can dial it (`03 §3.1`).
fn restrict(socket: &std::path::Path) {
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

/// Waits for `SIGTERM` / `SIGINT`, which is how `04 §1` drains a gateway.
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
