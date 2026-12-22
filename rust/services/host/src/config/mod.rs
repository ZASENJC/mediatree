//! `config.json` and the effective settings.
//!
//! Load order follows Python: defaults, then the deployment's environment variables,
//! then the persisted file. Everything written goes through [`ConfigFile::update`],
//! which replaces the file before the new values become visible.

use std::path::{Path, PathBuf};

use mt_store::pyjson::{py_json_dumps_indent2, Value as PyValue};
use serde_json::{json, Map, Value};

mod account;
mod environment;
mod patch;

pub use account::{browser_db_has_library, AuthState};
pub use environment::Environment;
pub use patch::{patched, PatchError};

/// The ten persisted keys, in the order Python writes them.
pub const PERSISTED_KEYS: [&str; 10] = [
    "javdb_base_url",
    "tmdb_access_token",
    "scrape_concurrency_per_library",
    "scrape_global_concurrency",
    "scraper_api_concurrency",
    "scraper_http_timeout",
    "update_check_enabled",
    "update_check_interval_hours",
    "auth_user",
    "auth_password_hash",
];

/// First sentence of every refusal to start over `config.json` (DIFF-006).
pub const CORRUPT_CONFIG_MESSAGE: &str = "配置文件 config.json 无法读取或解析失败，host 拒绝启动。\
为了防止管理员账号被静默重置（安全问题 F-05），host 不会退化成“未配置管理员”。\
请修复该文件，或用备份中的 config.json 覆盖后重试。";

/// Why `config.json` could not be read or written.
#[derive(Debug)]
pub enum ConfigError {
    /// Present but unreadable.
    Unreadable {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        detail: String,
    },
    /// Not a JSON object.
    Malformed {
        /// The file.
        path: PathBuf,
        /// What the parser said.
        detail: String,
    },
    /// A known field holds the wrong type.
    WrongType {
        /// The file.
        path: PathBuf,
        /// The field.
        key: &'static str,
        /// The expected type, in Chinese.
        expected: &'static str,
    },
    /// The new contents could not be written; the old file is still in place.
    CannotWrite {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        detail: String,
    },
}

impl ConfigError {
    /// The operator-facing text.
    #[must_use]
    pub fn message(&self) -> String {
        let (path, reason) = match self {
            ConfigError::Unreadable { path, detail } => (path, format!("读取失败：{detail}")),
            ConfigError::Malformed { path, detail } => (path, format!("JSON 解析失败：{detail}")),
            ConfigError::WrongType {
                path,
                key,
                expected,
            } => (path, format!("字段 `{key}` 不是{expected}")),
            ConfigError::CannotWrite { path, detail } => {
                return format!(
                    "无法写入配置文件 {}：{detail}。修改未保存，继续使用原来的配置。\
                     请检查数据目录的权限和剩余空间。",
                    path.display()
                )
            }
        };
        format!(
            "{CORRUPT_CONFIG_MESSAGE}（文件：{}；原因：{reason}）",
            path.display()
        )
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ConfigError {}

/// The persisted settings.
#[derive(Clone, PartialEq)]
pub struct Config {
    /// Javdatabase site address.
    pub javdb_base_url: String,
    /// TMDB read access token.
    pub tmdb_access_token: String,
    /// Concurrent scrapes inside one library.
    pub scrape_concurrency_per_library: i64,
    /// Concurrent scrapes overall.
    pub scrape_global_concurrency: i64,
    /// Concurrent requests per data source.
    pub scraper_api_concurrency: i64,
    /// Seconds before a scraper request gives up.
    pub scraper_http_timeout: f64,
    /// Whether to look for new versions.
    pub update_check_enabled: bool,
    /// Hours between two looks.
    pub update_check_interval_hours: i64,
    /// Administrator name.
    pub auth_user: String,
    /// Administrator password hash.
    pub auth_password_hash: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            javdb_base_url: "https://www.javdatabase.com".to_string(),
            tmdb_access_token: String::new(),
            scrape_concurrency_per_library: 8,
            scrape_global_concurrency: 16,
            scraper_api_concurrency: 8,
            scraper_http_timeout: 10.0,
            update_check_enabled: true,
            update_check_interval_hours: 24,
            auth_user: String::new(),
            auth_password_hash: String::new(),
        }
    }
}

/// Values stay out: two of the fields are secrets and this ends up in `{:?}` of the state.
impl std::fmt::Debug for Config {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Config(..)")
    }
}

impl Config {
    /// Shows a secret the way the settings page displays it.
    #[must_use]
    pub fn mask_sensitive(value: &str) -> String {
        let characters: Vec<char> = value.chars().collect();
        let part = |range: std::ops::Range<usize>| characters[range].iter().collect::<String>();
        match characters.len() {
            0 => String::new(),
            short @ 1..=8 => format!("{}***", part(0..short.min(2))),
            long => format!("{}***{}", part(0..4), part(long - 4..long)),
        }
    }

    /// The document as persisted, keys in [`PERSISTED_KEYS`] order.
    #[must_use]
    pub fn to_json(&self) -> Map<String, Value> {
        let document = json!({
            "javdb_base_url": self.javdb_base_url,
            "tmdb_access_token": self.tmdb_access_token,
            "scrape_concurrency_per_library": self.scrape_concurrency_per_library,
            "scrape_global_concurrency": self.scrape_global_concurrency,
            "scraper_api_concurrency": self.scraper_api_concurrency,
            "scraper_http_timeout": self.scraper_http_timeout,
            "update_check_enabled": self.update_check_enabled,
            "update_check_interval_hours": self.update_check_interval_hours,
            "auth_user": self.auth_user,
            "auth_password_hash": self.auth_password_hash,
        });
        match document {
            Value::Object(document) => document,
            _ => Map::new(),
        }
    }

    /// The bytes `json.dump(data, f, indent=2)` would produce.
    #[must_use]
    pub fn to_file_bytes(&self) -> Vec<u8> {
        let fields = self.to_json().into_iter().map(|(key, value)| {
            let value = match value {
                Value::Bool(flag) => PyValue::Bool(flag),
                Value::Number(number) => number.as_i64().map_or_else(
                    || PyValue::Float(number.as_f64().unwrap_or_default()),
                    PyValue::Int,
                ),
                Value::String(text) => PyValue::String(text),
                _ => PyValue::Null,
            };
            (key, value)
        });
        py_json_dumps_indent2(&PyValue::object(fields)).into_bytes()
    }

    /// Overlays the fields present in `document`. Unknown keys are ignored.
    fn overlay(&mut self, document: &Map<String, Value>, path: &Path) -> Result<(), ConfigError> {
        let field = |key: &'static str| (key, document.get(key).filter(|value| !value.is_null()));
        let wrong = |key, expected| ConfigError::WrongType {
            path: path.to_path_buf(),
            key,
            expected,
        };
        for (target, (key, value)) in [
            (&mut self.javdb_base_url, field("javdb_base_url")),
            (&mut self.tmdb_access_token, field("tmdb_access_token")),
            (&mut self.auth_password_hash, field("auth_password_hash")),
        ] {
            if let Some(value) = value {
                *target = value
                    .as_str()
                    .ok_or_else(|| wrong(key, "字符串"))?
                    .to_string();
            }
        }
        // An empty name in the file does not hide the one from the environment.
        if let (key, Some(value)) = field("auth_user") {
            let name = value.as_str().ok_or_else(|| wrong(key, "字符串"))?;
            if !name.is_empty() {
                self.auth_user = name.to_string();
            }
        }
        for (target, (key, value)) in [
            (
                &mut self.scrape_concurrency_per_library,
                field("scrape_concurrency_per_library"),
            ),
            (
                &mut self.scrape_global_concurrency,
                field("scrape_global_concurrency"),
            ),
            (
                &mut self.scraper_api_concurrency,
                field("scraper_api_concurrency"),
            ),
            (
                &mut self.update_check_interval_hours,
                field("update_check_interval_hours"),
            ),
        ] {
            if let Some(value) = value {
                *target = whole_number(value).ok_or_else(|| wrong(key, "整数"))?;
            }
        }
        if let (key, Some(value)) = field("scraper_http_timeout") {
            self.scraper_http_timeout = value.as_f64().ok_or_else(|| wrong(key, "数字"))?;
        }
        if let (key, Some(value)) = field("update_check_enabled") {
            self.update_check_enabled = match value {
                Value::Bool(flag) => *flag,
                other => whole_number(other).ok_or_else(|| wrong(key, "布尔值"))? != 0,
            };
        }
        Ok(())
    }
}

/// A JSON value that Python would treat as an integer without conversion.
fn whole_number(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number.as_i64().or_else(|| {
            let float = number.as_f64()?;
            (float.fract() == 0.0 && float.abs() < 1e15).then_some(float as i64)
        }),
        _ => None,
    }
}

/// `config.json` together with the settings in effect.
#[derive(Debug)]
pub struct ConfigFile {
    path: PathBuf,
    environment: Environment,
    config: Config,
    account_on_disk: bool,
    revision: u64,
}

impl ConfigFile {
    /// Loads `path` over the defaults only.
    ///
    /// # Errors
    ///
    /// As [`ConfigFile::load_with`].
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        Self::load_with(path, Environment::default())
    }

    /// Loads `path` over the deployment's `environment`. A missing file is a fresh install.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] when the file exists but cannot be trusted.
    pub fn load_with(
        path: impl Into<PathBuf>,
        environment: Environment,
    ) -> Result<Self, ConfigError> {
        let path = path.into();
        let mut config = environment.settings.clone();
        let mut account_on_disk = false;
        match std::fs::read(&path) {
            Ok(bytes) => {
                let document = parse(&bytes).map_err(|detail| ConfigError::Malformed {
                    path: path.clone(),
                    detail,
                })?;
                config.overlay(&document, &path)?;
                account_on_disk = ["auth_user", "auth_password_hash"].iter().all(|key| {
                    let value = document.get(*key).and_then(Value::as_str);
                    value.is_some_and(|text| !text.is_empty())
                });
            }
            // A dangling symlink is a damaged installation, not a fresh one.
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && std::fs::symlink_metadata(&path).is_err() => {}
            Err(error) => {
                return Err(ConfigError::Unreadable {
                    path,
                    detail: error.to_string(),
                })
            }
        }
        Ok(Self {
            path,
            environment,
            config,
            account_on_disk,
            revision: 1,
        })
    }

    /// The file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The settings in effect.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The settings that only the deployment can change.
    #[must_use]
    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    /// Starts at 1 and grows with every write.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Writes `next` and, only once it is durable, makes it current.
    /// Returns whether any value changed.
    ///
    /// # Errors
    ///
    /// [`ConfigError::CannotWrite`]; the file and the settings are then unchanged.
    pub fn update(&mut self, next: Config) -> Result<bool, ConfigError> {
        write(&self.path, &next.to_file_bytes()).map_err(|error| ConfigError::CannotWrite {
            path: self.path.clone(),
            detail: error.to_string(),
        })?;
        let changed = next != self.config;
        self.account_on_disk = !next.auth_user.is_empty() && !next.auth_password_hash.is_empty();
        self.config = next;
        self.revision += 1;
        Ok(changed)
    }

    /// What `/internal/config` offers, before it is cut down to one module's manifest.
    #[must_use]
    pub fn internal_settings(&self) -> Map<String, Value> {
        let mut settings = self.config.to_json();
        let environment = &self.environment;
        for (key, value) in [
            ("tmdb_api_key", json!(environment.tmdb_api_key)),
            ("media_root", json!(environment.media_root)),
            ("data_dir", json!(self.path.parent())),
            ("scan_on_startup", json!(environment.scan_on_startup)),
            (
                "enable_builtin_scraper_plugins",
                json!(environment.enable_builtin_scraper_plugins),
            ),
        ] {
            settings.insert(key.to_string(), value);
        }
        settings
    }

    /// The `GET /api/config` body.
    #[must_use]
    pub fn public_settings(&self) -> Value {
        let config = &self.config;
        json!({
            "javdb_base_url": config.javdb_base_url,
            "tmdb_access_token": Config::mask_sensitive(&config.tmdb_access_token),
            "tmdb_configured": !config.tmdb_access_token.is_empty()
                || !self.environment.tmdb_api_key.is_empty(),
            "scrape_concurrency_per_library": config.scrape_concurrency_per_library,
            "scrape_global_concurrency": config.scrape_global_concurrency,
            "scraper_api_concurrency": config.scraper_api_concurrency,
            "scraper_http_timeout": config.scraper_http_timeout,
            "media_root": self.environment.media_root,
            "update_check_enabled": config.update_check_enabled,
            "update_check_interval_hours": config.update_check_interval_hours,
        })
    }
}

fn parse(bytes: &[u8]) -> Result<Map<String, Value>, String> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err("文件为空".to_string());
    }
    match serde_json::from_slice(bytes) {
        Ok(Value::Object(document)) => Ok(document),
        Ok(_) => Err("顶层不是 JSON 对象".to_string()),
        Err(error) => Err(error.to_string()),
    }
}

/// Replaces `path` atomically, keeping its mode; a new file is private to its owner.
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let invalid = |detail: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, detail);
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(invalid("路径没有上级目录".to_string()));
    };
    std::fs::create_dir_all(parent)?;
    let target = mt_fs::Root::new(parent)
        .and_then(|root| root.resolve_for_create(&name.to_string_lossy()))
        .map_err(|error| invalid(error.to_string()))?;
    let mode = std::fs::metadata(path).map_or(0o600, |old| old.permissions().mode() & 0o777);
    let replaced = mt_fs::write_atomic_with(&target, |file| {
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.write_all(bytes)
    });
    match replaced {
        // A `config.json` that is itself a bind mount cannot be renamed over.
        Err(error) if error.kind() == std::io::ErrorKind::ResourceBusy => {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path)?;
            file.write_all(bytes)?;
            file.sync_all()
        }
        other => other,
    }
}

#[cfg(test)]
mod tests;
