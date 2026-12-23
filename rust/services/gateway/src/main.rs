//! The `mt-gateway` binary: read the environment, listen, follow the host, drain.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use gateway::client::TrustedProxies;
use gateway::server::{serve, Limits};
use gateway::{AuthConfig, Gateway, GatewayConfig};
use mt_auth::RootKey;
use tokio::net::{TcpSocket, UnixListener};
use tokio::signal::unix::{signal, Signal, SignalKind};
use tokio::sync::watch;

/// How long requests in progress may take after a stop signal. The modules and storaged stop
/// after the gateway, all within the 10 seconds `docker stop` allows.
const DRAIN_LIMIT: Duration = Duration::from_secs(5);

/// How long the port stays closed while the host has not said who may sign in. The host
/// restarts a gateway that is not ready within `ready_timeout_ms` of `module.json`, so that
/// has to be longer.
const HOST_LIMIT: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    let environment = match Environment::read(variable) {
        Ok(environment) => environment,
        Err(error) => return failed(&error),
    };
    start_logging(environment.json_logs);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build();
    let result = match runtime {
        Ok(runtime) => runtime.block_on(run(environment)),
        Err(error) => Err(format!("无法创建运行时：{error}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(&error),
    }
}

/// Python's settings ignore the case of variable names, so `auth_pass` works too.
fn variable(name: &str) -> Option<String> {
    let exact = std::env::var_os(name);
    let value = exact.or_else(|| {
        let mut others = std::env::vars_os();
        let other = others.find(|(key, _)| key.eq_ignore_ascii_case(name));
        other.map(|(_, value)| value)
    });
    value?.into_string().ok()
}

fn failed(error: &str) -> ExitCode {
    eprintln!("mt-gateway: {error}");
    ExitCode::FAILURE
}

/// JSON lines on stdout, where the host collects them.
fn start_logging(json: bool) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let logs = tracing_subscriber::fmt().with_env_filter(filter);
    if json {
        logs.json().init();
    } else {
        logs.init();
    }
}

async fn run(environment: Environment) -> Result<(), String> {
    let Environment {
        config,
        root,
        socket,
        listen,
        ..
    } = environment;
    let signals = [SignalKind::terminate(), SignalKind::interrupt()].map(signal);
    let [Ok(terminate), Ok(interrupt)] = signals else {
        return Err("无法接收停止信号。".to_owned());
    };
    let internal = listen_internal(&socket)?;
    let public = match &listen {
        Some(address) => Some(reserve_public(address).await?),
        None => None,
    };
    let process = config.process.clone();
    let gateway = Arc::new(Gateway::starting(config));
    let follower = tokio::spawn(gateway::platform::follow_host(Arc::clone(&gateway), root));
    tracing::info!(process, socket = %socket.display(), listen, "gateway started");

    let stop = watch::Sender::new(false);
    let limits = Limits::for_process();
    let internal = async {
        let router = gateway::platform::internal_router(Arc::clone(&gateway));
        serve(internal, router, limits, stop.subscribe()).await;
        Ok(())
    };
    let public = serve_public(&gateway, public, limits, stop.subscribe());
    let mut serving = std::pin::pin!(async { tokio::try_join!(internal, public) });
    tokio::select! {
        ended = &mut serving => return ended.and(Err("HTTP 服务异常退出。".to_owned())),
        () = stop_requested(terminate, interrupt) => {}
    }
    tracing::info!("stopping: no new connections, finishing open requests");
    stop.send_replace(true);
    gateway.begin_shutdown();
    if tokio::time::timeout(DRAIN_LIMIT, serving).await.is_err() {
        tracing::warn!("some requests did not finish in time and were cut off");
    }
    follower.abort();
    let _ = std::fs::remove_file(&socket);
    Ok(())
}

async fn stop_requested(mut terminate: Signal, mut interrupt: Signal) {
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
}

/// Take the address without listening yet: a port that is in use is reported at once.
async fn reserve_public(address: &str) -> Result<TcpSocket, String> {
    let failed = |error: std::io::Error| format!("无法监听 {address}：{error}");
    let mut result = Err(format!("无法监听 {address}：没有这个地址"));
    for candidate in tokio::net::lookup_host(address).await.map_err(failed)? {
        let reserve = || {
            let socket = match candidate {
                SocketAddr::V4(_) => TcpSocket::new_v4()?,
                SocketAddr::V6(_) => TcpSocket::new_v6()?,
            };
            socket.set_reuseaddr(true)?;
            socket.bind(candidate)?;
            Ok(socket)
        };
        result = reserve().map_err(failed);
        if result.is_ok() {
            break;
        }
    }
    result
}

/// Open the port once requests can be answered, and tell the host so. Until then a browser
/// would only get errors, and a health check would pass too early.
async fn serve_public(
    gateway: &Arc<Gateway>,
    socket: Option<TcpSocket>,
    limits: Limits,
    stop: watch::Receiver<bool>,
) -> Result<(), String> {
    tokio::select! {
        () = gateway.stopping() => return Ok(()),
        informed = tokio::time::timeout(HOST_LIMIT, gateway.wait_for_host()) => {
            if informed.is_err() {
                tracing::warn!(
                    "mt-host 在 {} 秒内没有给出账号状态和模块列表，先开放端口。\
                     在它答复之前，页面能打开，但接口会返回 503。",
                    HOST_LIMIT.as_secs()
                );
            }
        }
    }
    let Some(socket) = socket else {
        gateway.set_ready();
        return Ok(());
    };
    let failed = |error: std::io::Error| format!("无法开始监听：{error}");
    let listener = socket.listen(1024).map_err(failed)?;
    let bound = listener.local_addr().map_err(failed)?;
    gateway.set_ready();
    eprintln!("mt-gateway: HTTP 监听 {bound}");
    let router = gateway::build_router(Arc::clone(gateway));
    serve(listener, router, limits, stop).await;
    Ok(())
}

/// The host probes readiness here. Only the runtime user may connect.
fn listen_internal(socket: &Path) -> Result<UnixListener, String> {
    use std::os::unix::fs::PermissionsExt;
    let failed = |error: std::io::Error| format!("无法监听 {}：{error}", socket.display());
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    // The name carries the generation, so a leftover belongs to a finished process.
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).map_err(failed)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).map_err(failed)?;
    Ok(listener)
}

struct Environment {
    config: GatewayConfig,
    root: RootKey,
    socket: PathBuf,
    /// `None` with an explicitly empty `MT_LISTEN`.
    listen: Option<String>,
    json_logs: bool,
}

impl Environment {
    fn read(variable: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let set = |name: &str| variable(name).filter(|value| !value.trim().is_empty());
        let required = |name: &str| {
            set(name).ok_or_else(|| format!("缺少环境变量 {name}，网关只能由 mt-host 启动。"))
        };
        let module = set("MT_MODULE_ID").unwrap_or_else(|| "gateway".to_owned());
        let generation = match set("MT_GEN") {
            Some(text) => text
                .parse::<u64>()
                .map_err(|_| "环境变量 MT_GEN 不是有效的代次。".to_owned())?,
            None => 1,
        };
        let root = RootKey::parse(&required("MT_INTERNAL_ROOT")?)
            .ok_or("环境变量 MT_INTERNAL_ROOT 的格式不对。")?;
        let listen = match variable("MT_LISTEN") {
            Some(address) => Some(address.trim().to_owned()).filter(|a| !a.is_empty()),
            None => {
                let port = set("PORT").unwrap_or_else(|| "80".to_owned());
                let port = port.trim().parse::<u16>();
                let port = port.map_err(|_| "环境变量 PORT 不是有效的端口。".to_owned())?;
                Some(format!("0.0.0.0:{port}"))
            }
        };

        let data_dir = set("MT_DATA_DIR").unwrap_or_else(|| "data".to_owned());
        let mut config = GatewayConfig::api_only(data_dir, required("MT_INTERNAL_TOKEN")?);
        config.process = mt_auth::process_id(&module, generation);
        config.host_socket = Some(required("MT_HOST_SOCKET")?);
        config.storaged_socket = set("MT_STORAGED_SOCKET");
        config.dist_dir = set("MT_DIST_DIR").map(PathBuf::from);
        if let Some((_, port)) = listen.as_deref().and_then(|l| l.rsplit_once(':')) {
            config.default_port = port.to_owned();
        }
        let (proxies, invalid) = TrustedProxies::parse(&set("TRUSTED_PROXIES").unwrap_or_default());
        if !invalid.is_empty() {
            let invalid = invalid.join("、");
            return Err(format!(
                "TRUSTED_PROXIES 只接受 IP 地址或网段，无法识别：{invalid}"
            ));
        }
        config.trusted_proxies = proxies;
        config.environment_admin = AuthConfig {
            user: variable("AUTH_USER").unwrap_or_default(),
            password: variable("AUTH_PASS").unwrap_or_default(),
            ..AuthConfig::default()
        };
        Ok(Self {
            config,
            root,
            socket: PathBuf::from(required("MT_SOCKET")?),
            listen,
            json_logs: set("MT_LOG_FORMAT").is_none_or(|format| format == "json"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(extra: &[(&str, &str)]) -> Result<Environment, String> {
        let root = "ab".repeat(32);
        let mut variables = vec![
            ("MT_INTERNAL_ROOT", root.as_str()),
            ("MT_INTERNAL_TOKEN", "own"),
            ("MT_HOST_SOCKET", "/run/host.sock"),
            ("MT_SOCKET", "/run/gateway/2.sock"),
            ("MT_GEN", "2"),
        ];
        variables.extend(extra);
        Environment::read(|name| {
            let found = variables.iter().rev().find(|(key, _)| *key == name);
            found.map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn the_port_comes_from_the_host() {
        let environment = read(&[]).unwrap();
        assert_eq!(environment.listen.as_deref(), Some("0.0.0.0:80"));
        assert_eq!(environment.config.process, "gateway@2");
        let environment = read(&[("PORT", "8123")]).unwrap();
        assert_eq!(environment.listen.as_deref(), Some("0.0.0.0:8123"));
        assert_eq!(environment.config.default_port, "8123");
        let environment = read(&[("PORT", "8123"), ("MT_LISTEN", "127.0.0.1:0")]).unwrap();
        assert_eq!(environment.listen.as_deref(), Some("127.0.0.1:0"));
        assert!(read(&[("MT_LISTEN", "")]).unwrap().listen.is_none());
        assert!(read(&[("PORT", "http")]).is_err());
    }

    #[test]
    fn an_identity_and_a_host_are_required() {
        for name in [
            "MT_INTERNAL_ROOT",
            "MT_INTERNAL_TOKEN",
            "MT_HOST_SOCKET",
            "MT_SOCKET",
        ] {
            let error = read(&[(name, "")]).err().unwrap();
            assert!(error.contains(name), "{error}");
        }
        let error = read(&[("MT_INTERNAL_ROOT", "not hex")]).err().unwrap();
        assert!(!error.contains("not hex"));
    }

    #[test]
    fn an_unreadable_proxy_list_stops_the_start() {
        assert!(read(&[("TRUSTED_PROXIES", "10.0.0.0/8, 192.168.1.2")]).is_ok());
        let error = read(&[("TRUSTED_PROXIES", "nginx")]).err().unwrap();
        assert!(error.contains("nginx"));
    }

    #[test]
    fn the_host_waits_longer_for_the_gateway_than_the_gateway_for_the_host() {
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../module.json")).unwrap();
        let ready = manifest["health"]["ready_timeout_ms"].as_u64().unwrap();
        assert!(Duration::from_millis(ready) >= HOST_LIMIT + Duration::from_secs(5));
    }
}
