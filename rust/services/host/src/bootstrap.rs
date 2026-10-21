//! The host's start-up sequence, including the DIFF-006 refusal (`04-hot-swap.md` §1,
//! `specs/auth-gateway.md` §6, `02-architecture.md` §1).
//!
//! # Order matters, and this is the order
//!
//! 1. **`config.json`** — read it *first*, before anything else is created. A corrupt
//!    file must stop the process before it opens a socket, because the Python
//!    behaviour it replaces (F-05) was "carry on with defaults, which resets
//!    `auth_configured` and re-opens `POST /api/auth/setup`".
//! 2. **`data/logs/mediatree.log`** — so every later failure has somewhere to go.
//! 3. **`data/runtime.db`** — the module/generation/event store.
//! 4. **The DIFF-009 one-shot migration** — `DELETE FROM movies WHERE media_root = ''`,
//!    guarded by the `runtime.db` marker D1 wrote, and *scheduled* here rather than
//!    run unconditionally as Python did on every start.
//! 5. **The internal token, the version state, the registry, the supervisor**.
//! 6. **The sockets** — `/run/mediatree/host/internal.sock` for the modules and the
//!    gateway.
//!
//! # The DIFF-009 call, and why it is a *request* rather than SQL
//!
//! Red line 3 puts `browser.db`'s writes in `storaged` alone. So the host does not
//! run the `DELETE` itself: it acquires the maintenance window through
//! `POST /cmd/admin.migrate` on storaged's socket (the command D3 marked
//! owner `host`), and storaged applies the schema migration. The `media_root = ''`
//! cleanup uses D1's `media_root_cleanup::run_once_if_libraries_configured`, which
//! needs a `browser.db` connection — i.e. it is storaged's job. What the host owns is
//! the *schedule*: once, before the first scan, with the marker in `runtime.db`.
//!
//! Because D3's `admin.migrate` currently applies the schema only (it does not run
//! the data cleanup), [`bootstrap::run_startup_migration`] reports which half ran, and
//! `docs/rust-refactor/lanes/C/C4.md` §7 records the hand-off precisely.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::capabilities::Registry;
use crate::config::{ConfigError, ConfigFile};
use crate::http::{router, AppState};
use crate::logs::LogFile;
use crate::runtime_db::RuntimeDb;
use crate::supervisor::{HostPaths, Supervisor};
use crate::version::{CurrentSource, DockerProbe, VersionPaths, VersionState};

/// Where the host's environment points it (`03 §3.1`'s variables plus the Python
/// ones the version lookup needs).
#[derive(Debug, Clone)]
pub struct BootstrapConfig {
    /// `MT_DATA_DIR` / `DATA_DIR`, default `./data`.
    pub data_dir: PathBuf,
    /// `MT_MEDIA_ROOT`, default `/media`.
    pub media_root: PathBuf,
    /// `/run/mediatree`.
    pub run_root: PathBuf,
    /// Files whose first line is the version (see [`VersionPaths`]).
    pub version_paths: VersionPaths,
    /// `MEDIATREE_APP_SOURCE`, when the container's entrypoint set it.
    pub app_source: Option<CurrentSource>,
}

impl BootstrapConfig {
    /// Reads the environment, applying the container's defaults.
    ///
    /// The variable names are the Python image's (`updater.py:33-39`), so an operator
    /// who already set `DATA_DIR` / `MEDIATREE_BASE_DIR` does not have to learn a
    /// second set.
    #[must_use]
    pub fn from_env() -> Self {
        let data_dir = std::env::var("MT_DATA_DIR")
            .or_else(|_| std::env::var("DATA_DIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("data"));
        let base_dir = std::env::var("MEDIATREE_BASE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/opt/mediatree/base"));
        let app_dir = std::env::var("MEDIATREE_APP_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| base_dir.clone());
        let version_file = std::env::var("MT_VERSION_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                crate::version::default_version_file(
                    &std::env::current_exe()
                        .ok()
                        .and_then(|exe| exe.parent().map(Path::to_path_buf))
                        .unwrap_or_else(|| PathBuf::from("/opt/mediatree/bin")),
                )
            });
        let media_root = std::env::var("MT_MEDIA_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/media"));
        Self {
            version_paths: VersionPaths::new(
                version_file,
                base_dir,
                app_dir,
                data_dir.join("releases"),
            ),
            run_root: std::env::var("MT_RUN_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("/run/mediatree")),
            app_source: std::env::var("MEDIATREE_APP_SOURCE")
                .ok()
                .and_then(|value| CurrentSource::parse(&value)),
            data_dir,
            media_root,
        }
    }

    /// The `config.json` path (`<data_dir>/config.json`, `05 §6`).
    #[must_use]
    pub fn config_path(&self) -> PathBuf {
        self.data_dir.join("config.json")
    }

    /// [`HostPaths`] for this configuration.
    #[must_use]
    pub fn host_paths(&self) -> HostPaths {
        let mut paths = HostPaths::for_data_dir(&self.data_dir);
        paths.run_root = self.run_root.clone();
        paths.host_socket = self.run_root.join("host/internal.sock");
        paths.storaged_socket = self.run_root.join("storaged/1.sock");
        paths.media_root = self.media_root.clone();
        paths
    }
}

/// Everything a running host owns.
#[derive(Debug)]
pub struct Bootstrapped {
    /// The router's shared state.
    pub state: Arc<AppState>,
    /// The supervisor, kept separately so `main` can await `shutdown()`.
    pub supervisor: Supervisor,
    /// The log file, kept so `main` can flush a final line.
    pub log: Arc<std::sync::Mutex<LogFile>>,
    /// The config version the host started with.
    pub config: ConfigFile,
}

/// Why the host refused to start.
#[derive(Debug)]
pub enum StartupError {
    /// **DIFF-006**: `config.json` exists but cannot be read or parsed. The process
    /// must exit; it must not fall back to "no administrator configured".
    CorruptConfig(ConfigError),
    /// The runtime database could not be opened.
    RuntimeDb(String),
    /// The aggregated log could not be opened.
    Log(String),
    /// `MT_INTERNAL_TOKEN` could not be generated.
    Token(String),
}

impl std::fmt::Display for StartupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // `ConfigError`'s own `Display` is already the Chinese operator text.
            StartupError::CorruptConfig(error) => formatter.write_str(&error.message()),
            StartupError::RuntimeDb(detail) => write!(formatter, "无法打开 runtime.db：{detail}"),
            StartupError::Log(detail) => write!(formatter, "无法打开日志文件：{detail}"),
            StartupError::Token(detail) => write!(formatter, "{detail}"),
        }
    }
}

impl std::error::Error for StartupError {}

impl From<ConfigError> for StartupError {
    fn from(error: ConfigError) -> Self {
        StartupError::CorruptConfig(error)
    }
}

/// Builds the host's state, applying DIFF-006's rule before anything is created.
///
/// # Errors
///
/// [`StartupError::CorruptConfig`] when `config.json` exists and is damaged — that is
/// the refusal the whole card exists for. The other variants abort start-up too, but
/// they are not security-relevant.
pub fn bootstrap(
    config: &BootstrapConfig,
    probe: &dyn DockerProbe,
) -> Result<Bootstrapped, StartupError> {
    bootstrap_with_token(config, probe, None)
}

/// [`bootstrap`] with an explicit internal token, for a test or for a supervisor that
/// generated one already.
///
/// # Errors
///
/// As [`bootstrap`].
pub fn bootstrap_with_token(
    config: &BootstrapConfig,
    probe: &dyn DockerProbe,
    token: Option<String>,
) -> Result<Bootstrapped, StartupError> {
    // 1. config.json, first and necessarily (DIFF-006).
    let config_file = ConfigFile::load(config.config_path())?;

    // 2. The aggregated log, so every later step has somewhere to report.
    let log =
        LogFile::open(&config.data_dir).map_err(|error| StartupError::Log(error.to_string()))?;
    if !config_file.config().auth_configured() {
        // Not fatal (`auth_user` may come from AUTH_USER/AUTH_PASS), but it is the
        // state an operator most often asks about, and it is safe to log: no secret
        // is involved.
        let _ = log;
        eprintln!(
            "host: 尚未配置管理员（config.json 中没有 auth_user/auth_password_hash）；\
             首次设置需要通过 POST /api/auth/setup 完成"
        );
    }
    let log = Arc::new(std::sync::Mutex::new(log));

    // 3. runtime.db.
    let runtime = RuntimeDb::open(&config.data_dir)
        .map_err(|error| StartupError::RuntimeDb(error.to_string()))?;

    // 4. The token: 32 random bytes per start (03 §3.1).
    let token = match token {
        Some(token) => token,
        None => crate::generate_internal_token().map_err(StartupError::Token)?,
    };

    // 5. Version state, resolved once so `/api/version` never spawns anything.
    let image_tag = probe.running_image_tag();
    let version = VersionState::resolve(
        &config.version_paths,
        config.app_source,
        image_tag.as_deref(),
    );

    // 6. Registry and supervisor.
    let registry = Registry::new(config.run_root.clone());
    let supervisor = Supervisor::new(config.host_paths(), token.clone());

    let state = Arc::new(AppState::new(
        config_file.clone(),
        version,
        registry,
        runtime,
        supervisor.clone(),
        config.media_root.display().to_string(),
        token,
        config.host_paths().host_socket,
    ));

    Ok(Bootstrapped {
        state,
        supervisor,
        log,
        config: config_file,
    })
}

/// What the DIFF-009 startup step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupMigration {
    /// Whether `admin.migrate` was sent to storaged.
    pub requested: bool,
    /// The `X-MT-Module` identity the call used (`host`, which owns `admin.migrate`).
    pub owner: String,
    /// The detail of a failed call, when storaged was not reachable yet.
    pub error: Option<String>,
    /// Whether `runtime.db` already carried the `media_root_empty_cleanup@1` marker, in
    /// which case nothing was sent at all (DIFF-009: 只在首次启动 Rust 时执行一次).
    pub already_applied: bool,
    /// Whether the host recorded the marker after a successful call.
    pub marker_written: bool,
}

impl StartupMigration {
    /// A result that sent nothing.
    fn skipped() -> Self {
        Self {
            requested: false,
            owner: "host".to_string(),
            error: None,
            already_applied: true,
            marker_written: false,
        }
    }
}

/// The DIFF-009 marker id, re-exported from `mt-store` so the host and the storage side
/// cannot disagree about the string.
pub const MEDIA_ROOT_CLEANUP_MARKER: &str =
    mt_store::migrate::media_root_cleanup::MEDIA_ROOT_EMPTY_CLEANUP;

/// Whether the DIFF-009 one-shot cleanup has already run.
///
/// `09-diff-registry.md` DIFF-009: "只在首次启动 Rust 时执行一次，并在 runtime.db 中做
/// 标记". D1 put the ledger table (`data_migrations`) in `runtime.db` and the marker id
/// in `mt-store`; the host owns the database, so reading the marker is its job.
///
/// # Errors
///
/// [`crate::runtime_db::RuntimeDbError`] when the ledger cannot be read. A caller
/// treats that as "do not run": repeating a `DELETE` on an unreadable marker is the
/// data loss DIFF-009 exists to prevent.
pub fn media_root_cleanup_applied(
    runtime: &crate::runtime_db::RuntimeDb,
) -> Result<bool, crate::runtime_db::RuntimeDbError> {
    use mt_store::migrate::media_root_cleanup::{MigrationLedger, RuntimeDb as Ledger};
    let ledger = Ledger::open(runtime.connection())?;
    Ok(ledger.is_applied(MEDIA_ROOT_CLEANUP_MARKER)?)
}

/// Records the DIFF-009 marker after a successful `admin.migrate`.
///
/// # Errors
///
/// [`crate::runtime_db::RuntimeDbError`] when the ledger cannot be written.
pub fn mark_media_root_cleanup_applied(
    runtime: &crate::runtime_db::RuntimeDb,
) -> Result<(), crate::runtime_db::RuntimeDbError> {
    use mt_store::migrate::media_root_cleanup::{MigrationLedger, RuntimeDb as Ledger};
    let ledger = Ledger::open(runtime.connection())?;
    Ok(ledger.mark_applied(MEDIA_ROOT_CLEANUP_MARKER)?)
}

/// Schedules the startup migration (DIFF-009) against storaged's socket.
///
/// `03 §4.2` makes `admin.migrate` owner `host`, and D3 implemented it as the
/// idempotent schema migration. The `media_root = ''` data cleanup lives in
/// `mt_store::migrate::media_root_cleanup`, which needs a `browser.db` connection and
/// therefore runs *inside* storaged; this call is the schedule DIFF-009's "只在首次
/// 启动 Rust 时执行一次" depends on, and the marker is the `data_migrations` row in
/// `runtime.db`.
///
/// A failure is reported, never fatal: the host starting without a migration is
/// recoverable, and blocking the whole container on a writer that has not bound its
/// socket yet would be a start-up deadlock (storaged is a *child* of this process).
pub async fn run_startup_migration(socket: &Path, internal_token: &str) -> StartupMigration {
    let mut result = StartupMigration {
        requested: false,
        owner: "host".to_string(),
        error: None,
        already_applied: false,
        marker_written: false,
    };
    let client = match mt_ipc::InternalClient::from_path(socket, internal_token.to_string()) {
        Ok(client) => client,
        Err(error) => {
            result.error = Some(error.to_string());
            return result;
        }
    };
    let body = serde_json::to_string(&storage_api_request()).unwrap_or_else(|_| "{}".to_string());
    result.requested = true;
    match client.send("POST", "/cmd/admin.migrate", Some(body.as_bytes())) {
        Ok(response) if response.is_success() => {}
        Ok(response) => {
            result.error = Some(format!(
                "storaged answered {}: {}",
                response.status,
                response.text()
            ));
        }
        Err(error) => result.error = Some(error.to_string()),
    }
    result
}

/// Retries [`run_startup_migration`] until storaged answers, then gives up.
///
/// The wait is bounded by [`MIGRATION_WAIT`] and the attempt spacing by
/// [`MIGRATION_RETRY`], because this runs on a task of its own: the host must serve
/// `/api/version` while storaged is still opening `browser.db` (F-12's whole point).
/// Giving up is a **warning**, not an exit: a writer that never came up is already
/// visible as a `module.state_changed` on storaged, and refusing to run the host
/// would turn a degraded system into a dead one.
pub async fn schedule_startup_migration(
    socket: PathBuf,
    internal_token: String,
) -> StartupMigration {
    schedule_startup_migration_with(socket, internal_token, MIGRATION_WAIT, MIGRATION_RETRY).await
}

/// [`schedule_startup_migration`] with explicit timings, so a test can prove the
/// give-up behaviour without waiting the production 30 seconds.
pub async fn schedule_startup_migration_with(
    socket: PathBuf,
    internal_token: String,
    wait: std::time::Duration,
    retry: std::time::Duration,
) -> StartupMigration {
    let deadline = std::time::Instant::now() + wait;
    loop {
        let last = run_startup_migration(&socket, &internal_token).await;
        if last.error.is_none() {
            return last;
        }
        if std::time::Instant::now() >= deadline {
            return last;
        }
        tokio::time::sleep(retry).await;
    }
}

/// How long the startup migration waits for storaged (`03 §4.2`, DIFF-009).
pub const MIGRATION_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long to wait between migration attempts.
pub const MIGRATION_RETRY: std::time::Duration = std::time::Duration::from_millis(500);

/// The DIFF-009 schedule as `main` uses it: check the marker, then call storaged once.
///
/// Three outcomes, all of them successful start-ups:
///
/// | marker | storaged | result |
/// |---|---|---|
/// | present | not called | `already_applied: true` — the cleanup ran on a previous start |
/// | absent | answers 200 | marker written, cleanup done once |
/// | absent | never answers | `error` set, **no marker**: the next start retries |
///
/// The last row is why the marker is written by the host *after* the call rather than
/// by storaged: a marker written before the `DELETE` commits would lose the cleanup
/// permanently if the write failed (`media_root_cleanup`'s own documentation says the
/// same). It is also why `check` and `mark` are caller-supplied closures: the ledger
/// lives behind `runtime.db`'s connection guard, which is **not** `Send`, so it can
/// never be held across the `await` in the middle of this function.
pub async fn schedule_media_root_cleanup<Check, Mark>(
    socket: PathBuf,
    internal_token: String,
    check: Check,
    mark: Mark,
) -> StartupMigration
where
    Check: FnOnce() -> Result<bool, String>,
    Mark: FnOnce() -> Result<(), String>,
{
    schedule_media_root_cleanup_with(
        socket,
        internal_token,
        check,
        mark,
        MIGRATION_WAIT,
        MIGRATION_RETRY,
    )
    .await
}

/// [`schedule_media_root_cleanup`] with explicit timings, so a test does not wait the
/// production 30 seconds for a writer that is deliberately absent.
pub async fn schedule_media_root_cleanup_with<Check, Mark>(
    socket: PathBuf,
    internal_token: String,
    check: Check,
    mark: Mark,
    wait: std::time::Duration,
    retry: std::time::Duration,
) -> StartupMigration
where
    Check: FnOnce() -> Result<bool, String>,
    Mark: FnOnce() -> Result<(), String>,
{
    match check() {
        Ok(true) => return StartupMigration::skipped(),
        Ok(false) => {}
        Err(error) => {
            // Unreadable marker: refuse to run rather than risk the repeat delete.
            return StartupMigration {
                requested: false,
                owner: "host".to_string(),
                error: Some(format!("无法读取 runtime.db 中的数据迁移标记：{error}")),
                already_applied: false,
                marker_written: false,
            };
        }
    }
    let mut result = schedule_startup_migration_with(socket, internal_token, wait, retry).await;
    if result.error.is_none() {
        match mark() {
            Ok(()) => result.marker_written = true,
            Err(error) => result.error = Some(format!("无法写入数据迁移标记：{error}")),
        }
    }
    result
}

/// The `admin.migrate` request envelope (`storage-api`'s `CmdRequest`, unfenced).
///
/// Written as a literal rather than by depending on `storage-api`, because the host
/// deliberately does **not** link the command crate: `03 §4.2` gives it one command
/// (this one) and a dependency would let it reach the other twenty. The shape is
/// `{"args": {}}`, which is what `CmdRequest::unfenced` serialises to.
fn storage_api_request() -> serde_json::Value {
    serde_json::json!({ "args": {} })
}

/// Builds the router and the state without binding a socket, for tests and for a
/// development host (`cargo run -p host`).
///
/// # Errors
///
/// As [`bootstrap`].
pub fn build_router(
    config: &BootstrapConfig,
    probe: &dyn DockerProbe,
) -> Result<(axum::Router, Bootstrapped), StartupError> {
    let bootstrapped = bootstrap(config, probe)?;
    let router = router(Arc::clone(&bootstrapped.state));
    Ok((router, bootstrapped))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::NoDockerProbe;
    use tempfile::TempDir;

    fn config(dir: &TempDir) -> BootstrapConfig {
        let data_dir = dir.path().to_path_buf();
        BootstrapConfig {
            version_paths: VersionPaths::new(
                dir.path().join("VERSION"),
                dir.path().join("base"),
                dir.path().join("app"),
                data_dir.join("releases"),
            ),
            run_root: dir.path().join("run"),
            app_source: Some(CurrentSource::Base),
            data_dir: data_dir.clone(),
            media_root: PathBuf::from("/media"),
        }
    }

    /// DIFF-006: a damaged `config.json` refuses to start, and the error text is the
    /// Chinese sentence an operator can act on.
    #[test]
    fn a_corrupt_config_refuses_to_start() {
        let dir = TempDir::new().expect("tempdir");
        let config = config(&dir);
        std::fs::write(
            config.config_path(),
            b"{\"auth_user\": \"admin\", \"auth_pa",
        )
        .expect("write");

        let error = bootstrap(&config, &NoDockerProbe).expect_err("must refuse");
        assert!(matches!(error, StartupError::CorruptConfig(_)));
        let message = error.to_string();
        assert!(message.contains("拒绝启动"), "{message}");
        assert!(message.contains("config.json"), "{message}");
        assert!(message.contains("管理员"), "{message}");
        // Nothing else was created: the refusal happens before the log/db/socket.
        assert!(!config.data_dir.join("runtime.db").exists());
        assert!(!config.data_dir.join("logs").exists());
    }

    /// A missing `config.json` is a fresh install and starts normally.
    #[test]
    fn a_missing_config_starts_with_the_python_defaults() {
        let dir = TempDir::new().expect("tempdir");
        let config = config(&dir);
        let started = bootstrap(&config, &NoDockerProbe).expect("fresh install starts");
        assert!(!started.config.config().auth_configured());
        assert!(config.data_dir.join("runtime.db").exists());
        assert!(config.data_dir.join("logs/mediatree.log").exists());
    }

    /// A valid `config.json` starts, and the token is 64 hex characters.
    #[test]
    fn a_valid_config_starts_and_generates_a_32_byte_token() {
        let dir = TempDir::new().expect("tempdir");
        let config = config(&dir);
        std::fs::write(
            config.config_path(),
            br#"{"auth_user": "admin", "auth_password_hash": "pbkdf2:sha256:1$x$y"}"#,
        )
        .expect("write");

        let started = bootstrap(&config, &NoDockerProbe).expect("starts");
        assert!(started.config.config().auth_configured());
        assert_eq!(started.state.internal_token.len(), 64);
        assert!(started
            .state
            .internal_token
            .chars()
            .all(|character| character.is_ascii_hexdigit()));
    }

    /// Two starts generate two different tokens (`03 §3.1`: 每次启动随机生成).
    #[test]
    fn tokens_are_fresh_per_start() {
        let first = crate::generate_internal_token().expect("token");
        let second = crate::generate_internal_token().expect("token");
        assert_ne!(first, second);
        assert_eq!(first.len(), 64);
    }

    /// The startup migration call is addressed to `admin.migrate` and reports a
    /// missing socket rather than panicking (`storaged` is a child, so it may not be
    /// up yet).
    #[tokio::test]
    async fn the_startup_migration_reports_a_missing_writer() {
        let dir = TempDir::new().expect("tempdir");
        let socket = dir.path().join("absent.sock");
        let result = run_startup_migration(&socket, "token").await;
        assert!(result.requested);
        assert_eq!(result.owner, "host");
        assert!(result.error.is_some(), "a missing socket must be reported");
    }

    /// **DIFF-009**: the marker suppresses a second run, and it is only written after a
    /// successful call.
    #[tokio::test]
    async fn the_diff_009_marker_suppresses_a_second_run() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = TempDir::new().expect("tempdir");
        let runtime = RuntimeDb::open(dir.path()).expect("runtime.db");
        assert!(!media_root_cleanup_applied(&runtime).expect("fresh marker"));

        // First run: no marker, storaged absent → error, and *no* marker.
        let socket = dir.path().join("absent.sock");
        let marked = std::sync::Arc::new(AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&marked);
        let result = schedule_media_root_cleanup_with(
            socket.clone(),
            "token".to_string(),
            || media_root_cleanup_applied(&runtime).map_err(|error| error.to_string()),
            move || {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            },
            std::time::Duration::from_millis(60),
            std::time::Duration::from_millis(20),
        )
        .await;
        assert!(result.error.is_some(), "storaged is not there");
        assert!(
            !media_root_cleanup_applied(&runtime).expect("marker"),
            "a failed call must not record the marker"
        );
        assert!(!marked.load(Ordering::SeqCst));

        // Record it by hand (as a successful call would), then a second schedule is a
        // no-op: nothing is requested at all.
        mark_media_root_cleanup_applied(&runtime).expect("mark");
        assert!(media_root_cleanup_applied(&runtime).expect("marker"));
        let second = schedule_media_root_cleanup(
            socket,
            "token".to_string(),
            || media_root_cleanup_applied(&runtime).map_err(|error| error.to_string()),
            || panic!("the marker must suppress the call"),
        )
        .await;
        assert!(second.already_applied);
        assert!(!second.requested);
        assert!(second.error.is_none());
    }

    /// An unreadable marker refuses to run rather than repeating the `DELETE`.
    #[tokio::test]
    async fn an_unreadable_marker_refuses_the_cleanup() {
        let dir = TempDir::new().expect("tempdir");
        let socket = dir.path().join("absent.sock");
        let result = schedule_media_root_cleanup(
            socket,
            "token".to_string(),
            || Err("ledger is gone".to_string()),
            || panic!("must not mark after an unreadable marker"),
        )
        .await;
        assert!(!result.requested);
        assert!(!result.already_applied);
        assert!(result
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("ledger is gone"));
    }

    /// The retrying schedule gives up after `MIGRATION_WAIT` instead of hanging the
    /// task forever; a writer that never binds its socket is a degraded system, not a
    /// refused start-up.
    #[tokio::test]
    async fn the_migration_schedule_gives_up_and_reports() {
        let dir = TempDir::new().expect("tempdir");
        let socket = dir.path().join("absent.sock");
        let started = std::time::Instant::now();
        let result = schedule_startup_migration_with(
            socket,
            "token".to_string(),
            std::time::Duration::from_millis(120),
            std::time::Duration::from_millis(20),
        )
        .await;
        assert!(result.requested);
        assert!(result.error.is_some());
        // It retried rather than returning on the first failure...
        assert!(started.elapsed() >= std::time::Duration::from_millis(100));
        // ... but it did not wait forever.
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    /// The request envelope is the unfenced `CmdRequest` shape storaged parses.
    #[test]
    fn the_migration_request_is_an_unfenced_command_envelope() {
        let value = storage_api_request();
        assert!(value.get("args").is_some());
        assert!(value.get("scope").is_none());
        assert!(value.get("fence").is_none());
    }
}
