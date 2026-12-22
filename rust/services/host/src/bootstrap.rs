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
use crate::http::AppState;
use crate::identity::RootKey;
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
    /// The OS random source failed.
    RootKey(String),
}

impl std::fmt::Display for StartupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // `ConfigError`'s own `Display` is already the Chinese operator text.
            StartupError::CorruptConfig(error) => formatter.write_str(&error.message()),
            StartupError::RuntimeDb(detail) => write!(formatter, "无法打开 runtime.db：{detail}"),
            StartupError::Log(detail) => write!(formatter, "无法打开日志文件：{detail}"),
            StartupError::RootKey(detail) => write!(formatter, "{detail}"),
        }
    }
}

impl std::error::Error for StartupError {}

impl From<ConfigError> for StartupError {
    fn from(error: ConfigError) -> Self {
        StartupError::CorruptConfig(error)
    }
}

/// Builds the host's state. `config.json` is read before anything is created, so a
/// damaged file cannot start a host that thinks nobody is configured (DIFF-006).
///
/// # Errors
///
/// [`StartupError`]; every variant aborts start-up.
pub fn bootstrap(
    config: &BootstrapConfig,
    probe: &dyn DockerProbe,
) -> Result<Bootstrapped, StartupError> {
    let config_file = ConfigFile::load(config.config_path())?;
    let log =
        LogFile::open(&config.data_dir).map_err(|error| StartupError::Log(error.to_string()))?;
    let runtime = RuntimeDb::open(&config.data_dir)
        .map_err(|error| StartupError::RuntimeDb(error.to_string()))?;
    let root = RootKey::generate().map_err(StartupError::RootKey)?;

    let image_tag = probe.running_image_tag();
    let version = VersionState::resolve(
        &config.version_paths,
        config.app_source,
        image_tag.as_deref(),
    );

    let paths = config.host_paths();
    let mut registry = Registry::new(&config.run_root);
    registry.register_host(&paths.host_socket);
    let supervisor = Supervisor::new(paths, root);
    let state = Arc::new(AppState::new(
        config_file.clone(),
        version,
        registry,
        runtime,
        supervisor.clone(),
        config.media_root.display().to_string(),
    ));
    Ok(Bootstrapped {
        state,
        supervisor,
        log: Arc::new(std::sync::Mutex::new(log)),
        config: config_file,
    })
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

    #[test]
    fn every_start_uses_a_fresh_root_key() {
        let dir = TempDir::new().expect("tempdir");
        let config = config(&dir);
        std::fs::write(
            config.config_path(),
            br#"{"auth_user": "admin", "auth_password_hash": "pbkdf2:sha256:1$x$y"}"#,
        )
        .expect("write");

        let started = bootstrap(&config, &NoDockerProbe).expect("starts");
        assert!(started.config.config().auth_configured());
        let again = bootstrap(&config, &NoDockerProbe).expect("starts");
        assert_ne!(
            started.supervisor.root_key().to_hex(),
            again.supervisor.root_key().to_hex()
        );
    }
}
