//! Builds the host's state from its environment and data directory.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use crate::application::Application;
use crate::capabilities::Registry;
use crate::config::{browser_db_has_library, AuthState, ConfigError, ConfigFile, Environment};
use crate::events::EventLog;
use crate::http::AppState;
use crate::identity::RootKey;
use crate::launcher::Places;
use crate::logs::{note, LogFile, LogLevel};
use crate::plugins::Plugins;
use crate::runtime_db::{RuntimeDb, ADMIN_CONFIGURED, DAMAGED_DB_FILE, RUNTIME_DB_FILE};
use crate::supervisor::{HostPaths, Supervisor};
use crate::tasks::Tasks;
use crate::version::{CurrentSource, VersionState};

/// What the host learns from its environment.
#[derive(Debug, Clone)]
pub struct BootstrapConfig {
    /// `MT_DATA_DIR` / `DATA_DIR`, default `./data`.
    pub data_dir: PathBuf,
    /// Settings given as environment variables.
    pub environment: Environment,
    /// The socket directory; [`crate::run_dir::DEFAULT`] unless `MT_RUN_ROOT` names one.
    pub run_root: Option<PathBuf>,
    /// `MT_LISTEN`, where the gateway listens; every address on `PORT` when it is not set.
    pub listen: SocketAddr,
    /// The application of the image.
    pub base_dir: PathBuf,
    /// The application to run.
    pub app_dir: PathBuf,
    /// Which of the two kinds that is.
    pub app_source: CurrentSource,
}

/// Where the launcher finds the data directory and the application of the image. The names
/// of the variables are those of the Python image, so existing compose files keep working.
///
/// # Errors
///
/// [`StartupError::Environment`] when a relative path cannot be resolved.
pub fn places() -> Result<Places, StartupError> {
    let data_dir = directory("MT_DATA_DIR")?
        .or(directory("DATA_DIR")?)
        .map_or_else(|| absolute(PathBuf::from("data")), Ok)?;
    let base_dir = directory("MEDIATREE_BASE_DIR")?;
    let base_dir = base_dir.unwrap_or_else(|| PathBuf::from("/opt/mediatree/base"));
    Ok(Places { data_dir, base_dir })
}

fn listen(variable: impl Fn(&str) -> Option<String>) -> Result<SocketAddr, StartupError> {
    // Compose files pass an unset variable on as an empty one.
    let set = |name| variable(name).filter(|value| !value.trim().is_empty());
    let invalid = |reason: &str| StartupError::Environment(reason.to_string());
    if let Some(address) = set("MT_LISTEN") {
        let address = address.trim().parse();
        return address.map_err(|_| {
            invalid("环境变量 MT_LISTEN 不是有效的监听地址，应为“IP:端口”，例如 127.0.0.1:27580。")
        });
    }
    let port = set("PORT").map_or(Ok(80), |port| port.trim().parse::<u16>());
    let port = port.map_err(|_| invalid("环境变量 PORT 不是有效的端口。"))?;
    Ok(SocketAddr::from(([0, 0, 0, 0], port)))
}

impl BootstrapConfig {
    /// Reads the environment, applying the container's defaults.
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
        let Places { data_dir, base_dir } = places()?;
        let app_dir = directory("MEDIATREE_APP_DIR")?.unwrap_or_else(|| base_dir.clone());
        let app_source = match std::env::var("MEDIATREE_APP_SOURCE").as_deref() {
            Ok("app-package") => CurrentSource::AppPackage,
            _ => CurrentSource::Base,
        };
        Ok(Self {
            run_root: directory("MT_RUN_ROOT")?,
            listen: listen(|name| std::env::var(name).ok())?,
            base_dir,
            app_dir,
            app_source,
            data_dir,
            environment,
        })
    }

    /// The `config.json` path (`<data_dir>/config.json`).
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
pub fn bootstrap(config: &BootstrapConfig) -> Result<Bootstrapped, StartupError> {
    let config_file = ConfigFile::load_with(config.config_path(), config.environment.clone())?;
    let log =
        LogFile::open(&config.data_dir).map_err(|error| StartupError::Log(error.to_string()))?;
    let log = Arc::new(std::sync::Mutex::new(log));
    let (runtime, damage) = RuntimeDb::open_or_replace(&config.data_dir)
        .map_err(|error| StartupError::RuntimeDb(error.to_string()))?;
    if let Some(damage) = damage {
        let text = format!(
            "{RUNTIME_DB_FILE} 已损坏（{damage}），改名为 {DAMAGED_DB_FILE} 并重新建立。\
             影片库不受影响；模块和刮削插件的开关恢复默认，任务记录已清空。"
        );
        note(&log, LogLevel::Error, &text);
    }
    let had_admin = had_admin(config, &config_file, &runtime)?;
    let root = RootKey::generate().map_err(StartupError::RootKey)?;

    let runtime = Arc::new(std::sync::Mutex::new(runtime));
    let tasks = Tasks::open(Arc::clone(&runtime))
        .map_err(|error| StartupError::RuntimeDb(error.to_string()))?;

    let version = VersionState::read(&config.app_dir, &config.base_dir, config.app_source);
    let paths = config.host_paths();
    let mut registry = Registry::new(&paths.run_root);
    registry.register_host(&paths.host_socket);
    registry.pin_socket("storaged", &paths.storaged_socket);
    let capabilities = Arc::new(std::sync::Mutex::new(registry));
    let supervisor = Supervisor::new(paths, root);
    let events = EventLog::new(Arc::clone(&runtime));
    let plugins = Plugins::new(
        Application::new(&config.app_dir),
        &config.data_dir,
        config.environment.enable_builtin_scraper_plugins,
        supervisor.clone(),
        Arc::clone(&capabilities),
        events.clone(),
    );
    let state = Arc::new(AppState {
        config: std::sync::Mutex::new(config_file),
        version,
        capabilities,
        plugins,
        events,
        runtime,
        tasks,
        supervisor: supervisor.clone(),
        had_admin,
        restart: tokio::sync::Notify::new(),
    });
    Ok(Bootstrapped {
        state,
        supervisor,
        log,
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
    // The damaged database may have been the one that knew.
    let damaged = config.data_dir.join(DAMAGED_DB_FILE).exists();
    if damaged || AuthState::of(config_file, true) != AuthState::Lost {
        runtime.set_fact(ADMIN_CONFIGURED, "1").map_err(failed)?;
        return Ok(true);
    }
    Ok(browser_db_has_library(&config.data_dir.join("browser.db")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn config(dir: &TempDir) -> BootstrapConfig {
        let data_dir = dir.path().to_path_buf();
        BootstrapConfig {
            base_dir: dir.path().join("base"),
            app_dir: dir.path().join("app"),
            run_root: Some(dir.path().join("run")),
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            app_source: CurrentSource::Base,
            data_dir: data_dir.clone(),
            environment: Environment::default(),
        }
    }

    #[test]
    fn listens_on_every_address_unless_told_otherwise() {
        let listen = |set: &[(&str, &str)]| {
            let value = |name: &str| set.iter().find(|(key, _)| *key == name);
            let address = listen(|name| value(name).map(|(_, value)| (*value).to_string()));
            address.map(|address| address.to_string()).ok()
        };
        let expect = |set: &[(&str, &str)], expected: &str| {
            assert_eq!(listen(set).as_deref(), Some(expected), "{set:?}");
        };
        expect(&[], "0.0.0.0:80");
        expect(&[("PORT", " 27580 "), ("MT_LISTEN", "")], "0.0.0.0:27580");
        expect(
            &[("PORT", "80"), ("MT_LISTEN", "127.0.0.1:81")],
            "127.0.0.1:81",
        );
        expect(&[("PORT", ""), ("MT_LISTEN", "[::1]:81")], "[::1]:81");
        for (name, value) in [("PORT", "x"), ("PORT", "70000"), ("MT_LISTEN", "81")] {
            assert_eq!(listen(&[(name, value)]), None, "{name}={value}");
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

        let error = bootstrap(&config).expect_err("must refuse");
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
        let started = bootstrap(&config).expect("fresh install starts");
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

        let started = bootstrap(&config).expect("starts");
        assert!(started.state.had_admin);
        let again = bootstrap(&config).expect("starts");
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
        drop(bootstrap(&config).expect("starts"));
        std::fs::remove_file(config.config_path()).expect("remove");
        let started = bootstrap(&config).expect("starts");
        let file = started.state.config.lock().expect("config");
        assert_eq!(
            AuthState::of(&file, started.state.had_admin),
            AuthState::Lost
        );
    }
    /// The library does not depend on `runtime.db`, but first-run setup must stay closed.
    #[test]
    fn a_damaged_runtime_db_is_replaced_and_keeps_setup_closed() {
        type Damage = fn(&mut Vec<u8>);
        let damages: [(&str, Damage); 3] = [
            ("no database", |file| file.fill(0)),
            ("cut off", |file| file.truncate(file.len() / 2)),
            ("a lost page", |file| file[4096..8192].fill(0)),
        ];
        for (name, damage) in damages {
            let dir = TempDir::new().expect("tempdir");
            let config = config(&dir);
            let file = |name: &str| config.data_dir.join(name);
            drop(bootstrap(&config).expect("fresh install starts"));
            drop(bootstrap(&config).expect("starts again"));
            assert!(!file(DAMAGED_DB_FILE).exists());

            let mut bytes = std::fs::read(file(RUNTIME_DB_FILE)).expect("read");
            damage(&mut bytes);
            std::fs::write(file(RUNTIME_DB_FILE), &bytes).expect("write");
            let started = bootstrap(&config).unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(started.state.had_admin, "{name}");
            assert_eq!(std::fs::read(file(DAMAGED_DB_FILE)).expect("kept"), bytes);
            let log = std::fs::read_to_string(file("logs/mediatree.log")).expect("log");
            assert!(log.contains("runtime.db 已损坏"), "{name}: {log}");
            drop(started);

            // The power fails before the new database is written.
            std::fs::remove_file(file(RUNTIME_DB_FILE)).expect("remove");
            assert!(bootstrap(&config).expect("starts").state.had_admin);
            std::fs::remove_file(file(DAMAGED_DB_FILE)).expect("remove");
            assert!(bootstrap(&config).expect("starts").state.had_admin);
        }
    }
}
