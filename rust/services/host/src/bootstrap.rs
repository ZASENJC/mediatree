//! Builds the host's state from its environment and data directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::application::Application;
use crate::capabilities::Registry;
use crate::config::{browser_db_has_library, AuthState, ConfigError, ConfigFile, Environment};
use crate::events::EventLog;
use crate::http::AppState;
use crate::identity::RootKey;
use crate::logs::LogFile;
use crate::plugins::Plugins;
use crate::runtime_db::{RuntimeDb, ADMIN_CONFIGURED};
use crate::supervisor::{HostPaths, Supervisor};
use crate::tasks::Tasks;
use crate::version::{CurrentSource, DockerProbe, VersionPaths, VersionState};

/// What the host learns from its environment.
#[derive(Debug, Clone)]
pub struct BootstrapConfig {
    /// `MT_DATA_DIR` / `DATA_DIR`, default `./data`.
    pub data_dir: PathBuf,
    /// Settings given as environment variables.
    pub environment: Environment,
    /// The socket directory; [`crate::run_dir::DEFAULT`] unless `MT_RUN_ROOT` names one.
    pub run_root: Option<PathBuf>,
    /// `PORT`, where the gateway listens.
    pub port: u16,
    /// Files whose first line is the version (see [`VersionPaths`]).
    pub version_paths: VersionPaths,
    /// `MEDIATREE_APP_SOURCE`, when the container's entrypoint set it.
    pub app_source: Option<CurrentSource>,
}

impl BootstrapConfig {
    /// Reads the environment, applying the container's defaults.
    ///
    /// The names are those of the Python image, so existing compose files keep working.
    ///
    /// # Errors
    ///
    /// [`StartupError::Environment`] when a variable's value cannot be used.
    pub fn from_env() -> Result<Self, StartupError> {
        let variables = std::env::vars_os().filter_map(|(name, value)| {
            Some((name.into_string().ok()?, value.into_string().ok()?))
        });
        let environment =
            Environment::from_variables(variables).map_err(StartupError::Environment)?;
        let data_dir = directory("MT_DATA_DIR")?
            .or(directory("DATA_DIR")?)
            .map_or_else(|| absolute(PathBuf::from("data")), Ok)?;
        let base_dir = directory("MEDIATREE_BASE_DIR")?
            .unwrap_or_else(|| PathBuf::from("/opt/mediatree/base"));
        let app_dir = directory("MEDIATREE_APP_DIR")?.unwrap_or_else(|| base_dir.clone());
        let port = match std::env::var("PORT") {
            Ok(port) if !port.trim().is_empty() => port.trim().parse().map_err(|_| {
                StartupError::Environment("环境变量 PORT 不是有效的端口。".to_string())
            })?,
            _ => 80,
        };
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
        Ok(Self {
            version_paths: VersionPaths::new(
                version_file,
                base_dir,
                app_dir,
                data_dir.join("releases"),
            ),
            run_root: directory("MT_RUN_ROOT")?,
            port,
            app_source: std::env::var("MEDIATREE_APP_SOURCE")
                .ok()
                .and_then(|value| CurrentSource::parse(&value)),
            data_dir,
            environment,
        })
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
        if let Some(run_root) = &self.run_root {
            paths = paths.with_run_root(run_root);
        }
        paths.media_root = PathBuf::from(&self.environment.media_root);
        paths
    }
}

/// A directory named by an environment variable, unless it is unset or empty.
fn directory(name: &str) -> Result<Option<PathBuf>, StartupError> {
    match std::env::var_os(name).filter(|value| !value.is_empty()) {
        Some(value) => absolute(PathBuf::from(value)).map(Some),
        None => Ok(None),
    }
}

/// Children run in their own working directory, so no path may depend on the host's.
fn absolute(path: PathBuf) -> Result<PathBuf, StartupError> {
    std::path::absolute(&path).map_err(|error| {
        StartupError::Environment(format!("无法确定 {} 的位置：{error}", path.display()))
    })
}

/// Everything a running host owns.
#[derive(Debug, Clone)]
pub struct Bootstrapped {
    /// The router's shared state.
    pub state: Arc<AppState>,
    /// The supervisor, kept separately so `main` can await `shutdown()`.
    pub supervisor: Supervisor,
    /// The log file, kept so `main` can flush a final line.
    pub log: Arc<std::sync::Mutex<LogFile>>,
}

/// Why the host refused to start.
#[derive(Debug)]
pub enum StartupError {
    /// **DIFF-006**: `config.json` exists but cannot be read or parsed. The process
    /// must exit; it must not fall back to "no administrator configured".
    CorruptConfig(ConfigError),
    /// An environment variable holds an unusable value.
    Environment(String),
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
            StartupError::Environment(detail) | StartupError::RootKey(detail) => {
                formatter.write_str(detail)
            }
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
    let config_file = ConfigFile::load_with(config.config_path(), config.environment.clone())?;
    let log =
        LogFile::open(&config.data_dir).map_err(|error| StartupError::Log(error.to_string()))?;
    let runtime = RuntimeDb::open(&config.data_dir)
        .map_err(|error| StartupError::RuntimeDb(error.to_string()))?;
    let had_admin = had_admin(config, &config_file, &runtime)?;
    let root = RootKey::generate().map_err(StartupError::RootKey)?;

    let runtime = Arc::new(std::sync::Mutex::new(runtime));
    let tasks = Tasks::open(Arc::clone(&runtime))
        .map_err(|error| StartupError::RuntimeDb(error.to_string()))?;

    let image_tag = probe.running_image_tag();
    let version = VersionState::resolve(
        &config.version_paths,
        config.app_source,
        image_tag.as_deref(),
    );

    let paths = config.host_paths();
    let mut registry = Registry::new(&paths.run_root);
    registry.register_host(&paths.host_socket);
    registry.pin_socket("storaged", &paths.storaged_socket);
    let capabilities = Arc::new(std::sync::Mutex::new(registry));
    let supervisor = Supervisor::new(paths, root);
    let plugins = Plugins::new(
        Application::new(&config.version_paths.app_dir),
        &config.data_dir,
        config.environment.enable_builtin_scraper_plugins,
        supervisor.clone(),
        Arc::clone(&capabilities),
        Arc::clone(&runtime),
    );
    let state = Arc::new(AppState {
        config: std::sync::Mutex::new(config_file),
        version,
        capabilities,
        plugins,
        events: EventLog::new(Arc::clone(&runtime)),
        runtime,
        tasks,
        supervisor: supervisor.clone(),
        had_admin,
    });
    Ok(Bootstrapped {
        state,
        supervisor,
        log: Arc::new(std::sync::Mutex::new(log)),
    })
}

/// Whether an administrator or a library ever existed here, remembering an administrator
/// who exists now.
fn had_admin(
    config: &BootstrapConfig,
    config_file: &ConfigFile,
    runtime: &RuntimeDb,
) -> Result<bool, StartupError> {
    let failed =
        |error: crate::runtime_db::RuntimeDbError| StartupError::RuntimeDb(error.to_string());
    if runtime.fact(ADMIN_CONFIGURED).map_err(failed)?.is_some() {
        return Ok(true);
    }
    if AuthState::of(config_file, true) != AuthState::Lost {
        runtime.set_fact(ADMIN_CONFIGURED, "1").map_err(failed)?;
        return Ok(true);
    }
    Ok(browser_db_has_library(&config.data_dir.join("browser.db")))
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
            run_root: Some(dir.path().join("run")),
            port: 0,
            app_source: Some(CurrentSource::Base),
            data_dir: data_dir.clone(),
            environment: Environment::default(),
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
        assert!(!started.state.had_admin);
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
        assert!(started.state.had_admin);
        let again = bootstrap(&config, &NoDockerProbe).expect("starts");
        assert_ne!(
            started.supervisor.root_key().to_hex(),
            again.supervisor.root_key().to_hex()
        );
    }

    /// Losing `config.json` must not reopen first-run setup.
    #[test]
    fn an_administrator_is_remembered_after_the_file_is_gone() {
        let dir = TempDir::new().expect("tempdir");
        let config = config(&dir);
        let account = br#"{"auth_user": "admin", "auth_password_hash": "h"}"#;
        std::fs::write(config.config_path(), account).expect("write");
        drop(bootstrap(&config, &NoDockerProbe).expect("starts"));
        std::fs::remove_file(config.config_path()).expect("remove");
        let started = bootstrap(&config, &NoDockerProbe).expect("starts");
        let file = started.state.config.lock().expect("config");
        assert_eq!(
            AuthState::of(&file, started.state.had_admin),
            AuthState::Lost
        );
    }
}
