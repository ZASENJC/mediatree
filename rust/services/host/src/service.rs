//! The running host: start order, background loops and shutdown.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use contracts::events::EventType;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::application::Application;
use crate::bootstrap::{bootstrap, BootstrapConfig, Bootstrapped};
use crate::capabilities::Registry;
use crate::children;
use crate::http::{lock, router, AppState};
use crate::launcher::releases::{Progress, Releases};
use crate::logs::{local_zone, note, LogFile, LogLevel};
use crate::modules::admit;
use crate::run_dir::{self, RunDir};
use crate::signals::Stopping;
use crate::supervisor::{ModuleSpec, Recorder, Supervisor};
use crate::trial::{self, Parts};
use crate::version::CurrentSource;

/// How long to wait for `storaged`, and for modules before the public port opens.
const READY: Duration = Duration::from_secs(10);
/// How long open connections may take once every child is gone.
const CONNECTIONS_CLOSE: Duration = Duration::from_millis(200);
const PRUNE_EVENTS: Duration = Duration::from_secs(3600);

type Log = Arc<std::sync::Mutex<LogFile>>;

/// Why the supervisor ended without having been asked to.
#[derive(Debug)]
pub enum Failure {
    /// It could not start, or broke off.
    Broken(String),
    /// This version does not work here, and another attempt would not change that.
    Unusable(String),
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self::Broken(reason)
    }
}

/// Runs the installation until SIGTERM or SIGINT, or until the updater asks for a restart.
///
/// # Errors
///
/// [`Failure`], for the operator.
pub async fn serve(mut config: BootstrapConfig) -> Result<(), Failure> {
    // Ends with the launcher, which would otherwise start a second one beside this.
    #[cfg(target_os = "linux")]
    let _ = rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::TERM));
    let mut stopping = Stopping::new()?;
    let run_dir = socket_directory(&config)?;
    config.run_root = Some(run_dir.path().to_path_buf());
    let host = bootstrap(&config).map_err(|e| e.to_string())?;
    let text = format!("套接字目录：{}", run_dir.path().display());
    note(&host.log, LogLevel::Info, &text);
    if local_zone().is_none() {
        let text = "无法识别 TZ 或 /etc/localtime 里的时区，日志时间按 UTC 显示";
        note(&host.log, LogLevel::Warning, text);
    }
    let supervisor = host.supervisor.clone();
    let recorder = Recorder {
        events: Some(host.state.events.clone()),
        log: Some(Arc::clone(&host.log)),
        registry: Some(Arc::clone(&host.state.capabilities)),
        tasks: Some(host.state.tasks.clone()),
    };
    supervisor.install_recorder(recorder).await;

    let listener = listen(&supervisor.paths().host_socket)?;
    let (close, closed) = oneshot::channel::<()>();
    let app = router(Arc::clone(&host.state));
    let mut server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async { drop(closed.await) })
            .await
    });

    let mut background = JoinSet::new();
    children::adopt_orphans();
    let log = Arc::clone(&host.log);
    background.spawn(children::tend(move |text| {
        note(&log, LogLevel::Warning, text)
    }));
    background.spawn(prune_events(Arc::clone(&host.state)));
    let plan = Plan::new(&config, &host);
    let parts = plan.parts.clone();
    let new = new_package(&config);
    if new.is_some() {
        // It may have been tried before.
        supervisor.forget_failures().await;
    }
    background.spawn(start(host.clone(), plan, config.listen));

    let outcome = tokio::select! {
        () = stopping.requested() => Ok(()),
        () = host.state.restart.notified() => Ok(()),
        reason = watch(new, &host, parts) => Err(Failure::Unusable(reason)),
        ended = &mut server => Err(Failure::Broken(match ended {
            Ok(Err(error)) => format!("内部接口异常退出：{error}"),
            _ => "内部接口异常退出".to_string(),
        })),
    };
    note(&host.log, LogLevel::Info, "正在停止");
    stop(&host.state, &supervisor, background).await;
    // Programs of a module that ignored their end. The launcher would do it too, but
    // may be what has died.
    children::end_all(Duration::ZERO).await;
    // Kept open until here: modules save their last progress through it.
    let _ = close.send(());
    if outcome.is_ok() {
        let _ = tokio::time::timeout(CONNECTIONS_CLOSE, server).await;
    }
    note(&host.log, LogLevel::Info, "已停止");
    outcome
}

fn socket_directory(config: &BootstrapConfig) -> Result<RunDir, String> {
    // A container always has the last one, even with a read-only file system.
    let shared = [
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
        PathBuf::from("/dev/shm"),
    ];
    run_dir::prepare(config.run_root.as_deref(), &shared)
}

/// The package that runs, if it has not worked before.
fn new_package(config: &BootstrapConfig) -> Option<(Releases, String)> {
    let package = config.app_dir.file_name()?.to_str()?.to_string();
    let releases = Releases::new(&config.data_dir, &config.base_dir);
    let new = config.app_source == CurrentSource::AppPackage
        && releases.progress(&package) != Progress::Works;
    new.then_some((releases, package))
}

/// Completes only if a `new` package does not work.
async fn watch(new: Option<(Releases, String)>, host: &Bootstrapped, parts: Parts) -> String {
    let supervisor = host.supervisor.clone();
    match new {
        Some((releases, package)) => trial::run(releases, package, supervisor, parts).await,
        None => {
            trial::report(&host.log, &supervisor, parts).await;
            std::future::pending().await
        }
    }
}

async fn stop(state: &AppState, supervisor: &Supervisor, mut background: JoinSet<()>) {
    state.events.close();
    background.shutdown().await;
    supervisor.shutdown().await;
}

/// What there is to start.
struct Plan {
    storaged: Option<ModuleSpec>,
    /// Each after the ones it cannot do without.
    modules: Vec<ModuleSpec>,
    gateway: Option<ModuleSpec>,
    parts: Parts,
}

impl Plan {
    /// Reads the application, and registers what it provides.
    fn new(config: &BootstrapConfig, host: &Bootstrapped) -> Self {
        let application = Application::new(&config.app_dir);
        let builtin_scrapers = config.environment.enable_builtin_scraper_plugins;
        let mut unusable = Vec::new();
        let mut core = |id: &str, service: Result<ModuleSpec, String>| {
            let failed = |reason| unusable.push((id.to_string(), reason));
            service.map_err(failed).ok()
        };
        let storaged = core("storaged", application.storaged(builtin_scrapers));
        let gateway = core("gateway", application.gateway(config.listen));

        let mut registry = lock(&host.state.capabilities);
        let register = |registry: &mut Registry, service: Option<&ModuleSpec>| {
            let registered = service.map(|service| registry.register_manifest(&service.manifest));
            if let Some(Err(error)) = registered {
                note(&host.log, LogLevel::Error, &error.to_string());
            }
        };
        register(&mut registry, storaged.as_ref());
        let discovery = application.modules();
        let admission = admit(&mut registry, discovery.modules);
        register(&mut registry, gateway.as_ref());
        drop(registry);

        unusable.extend(discovery.skipped.into_iter().chain(admission.refused));
        for (id, reason) in &unusable {
            let text = format!("模块 {id} 不启动：{reason}");
            note(&host.log, LogLevel::Error, &text);
        }
        let modules = admission.start;
        let started = storaged.iter().chain(&modules).chain(&gateway);
        let started = started.map(|module| module.id().to_string()).collect();
        Self {
            storaged,
            modules,
            gateway,
            parts: Parts { started, unusable },
        }
    }
}

/// Starts the processes in the order their data and callers need: the writer, the one-time
/// migration, modules and plugins, and finally the public server.
async fn start(host: Bootstrapped, plan: Plan, listen: SocketAddr) {
    let Bootstrapped {
        state,
        supervisor,
        log,
    } = host;
    if let Some(storaged) = plan.storaged {
        begin(&supervisor, &log, storaged).await;
        migrate(&state, &supervisor, &log).await;
        // Modules read the library as they start, and find it complete from here on.
        let storaged = ["storaged".to_string()];
        supervisor.settle(&storaged, READY).await;
    }

    let modules: Vec<String> = plan.modules.iter().map(|m| m.id().to_string()).collect();
    for module in plan.modules {
        begin(&supervisor, &log, module).await;
    }
    let (plugins, problems) = state.plugins.start_enabled().await;
    for problem in problems {
        note(&log, LogLevel::Error, &problem);
    }

    let Parts { started, unusable } = &plan.parts;
    let known = started.iter().chain(unusable.iter().map(|(id, _)| id));
    let consumers: Vec<&str> = known.chain(&plugins).map(String::as_str).collect();
    let forgotten = lock(&state.runtime).keep_consumers(&consumers);
    let announced =
        state
            .events
            .publish_own(EventType::SystemStarted, "system", serde_json::Map::new());
    if let Err(error) = forgotten.and(announced) {
        note(
            &log,
            LogLevel::Error,
            &format!("无法写入 runtime.db：{error}"),
        );
    }

    // Not the plugins: compiling one can take seconds, and nothing on screen needs it.
    supervisor.settle(&modules, READY).await;
    if let Some(gateway) = plan.gateway {
        begin(&supervisor, &log, gateway).await;
        note(&log, LogLevel::Info, &format!("已启动，监听 {listen}"));
    }
}

async fn begin(supervisor: &Supervisor, log: &Log, module: ModuleSpec) {
    let id = module.id().to_string();
    supervisor.declare(module).await;
    if let Err(error) = supervisor.resume(&id).await {
        note(log, LogLevel::Error, &format!("模块没有启动：{error}"));
    }
}

async fn migrate(state: &AppState, supervisor: &Supervisor, log: &Log) {
    let socket = &supervisor.paths().storaged_socket;
    let wait = crate::migration::WAIT_FOR_WRITER;
    match crate::migration::run_once(&state.runtime, socket, supervisor.root_key(), wait).await {
        Ok(true) => note(log, LogLevel::Info, "一次性数据迁移已完成"),
        Ok(false) => {}
        Err(error) => {
            let text = format!("数据迁移未完成，下次启动重试：{error}");
            note(log, LogLevel::Error, &text);
        }
    }
}

async fn prune_events(state: Arc<AppState>) {
    let mut hourly = tokio::time::interval(PRUNE_EVENTS);
    loop {
        hourly.tick().await;
        let events = state.events.clone();
        let _ = tokio::task::spawn_blocking(move || events.prune()).await;
    }
}

/// Binds the internal socket for this user only.
fn listen(socket: &Path) -> Result<tokio::net::UnixListener, String> {
    use std::os::unix::fs::PermissionsExt;
    let failed = |error: std::io::Error| format!("无法监听 {}：{error}", socket.display());
    let _ = std::fs::remove_file(socket);
    let listener = tokio::net::UnixListener::bind(socket).map_err(failed)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).map_err(failed)?;
    Ok(listener)
}
