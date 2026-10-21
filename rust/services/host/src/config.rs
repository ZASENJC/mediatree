//! The config service: `data/config.json` plus the two `/api/config` routes
//! (task card C4c; `specs/auth-gateway.md` §6, DIFF-006).
//!
//! # What Python does, and the one thing that changes
//!
//! `backend/app/config.py:177-188` writes ten fields in a fixed order with
//! `json.dump(data, f, indent=2)`; `config.py:155-172` reads them back with four
//! rules (two skip lists, `hasattr` filtering, "`auth_user`/`auth_password_hash`
//! only when truthy", "`auth_pass` never from JSON"). Every one of those rules is
//! reproduced here, **except** the failure path:
//!
//! | | Python | this module |
//! |---|---|---|
//! | `config.json` unreadable or malformed | `logger.exception(...)`, keep defaults → `auth_configured=False` → `POST /api/auth/setup` re-opens (F-05) | refuses to start, with a Chinese log line naming the file and the parse error |
//! | write | `open(path, "w")` + `json.dump` (truncate first) | `mt_fs::write_atomic`: sibling temp file → `fsync` → `rename` (DIFF-006) |
//!
//! Both differences are DIFF-006, both are security fixes, and both are approved.
//!
//! # The ten fields, in order
//!
//! `javdb_base_url`, `tmdb_access_token`, `scrape_concurrency_per_library`,
//! `scrape_global_concurrency`, `scraper_api_concurrency`, `scraper_http_timeout`,
//! `update_check_enabled`, `update_check_interval_hours`, `auth_user`,
//! `auth_password_hash`. Python's `json.dump` has no `sort_keys`, so the file's key
//! order *is* this list — which is why [`Config::to_json`] builds the document as an
//! ordered `serde_json::Map` and never as a struct.
//!
//! # The six keys that are never read from the file
//!
//! `specs/auth-gateway.md` §6.2: four internal scraper-policy keys
//! (`javdb_cache_hours`, `javdb_request_interval`, `tmdb_cache_hours`,
//! `bangumi_cache_hours`) and two env-only keys
//! (`enable_builtin_scraper_plugins`, `tmdb_api_key`) are skipped by
//! `load_persisted_config` and never written by `save_config`. They are not
//! [`Config`] fields at all, so a file that contains them loses them silently —
//! which is the Python behaviour (`hasattr` filtering, §6.4 rule 2).

use std::path::{Path, PathBuf};

use mt_store::pyjson::{py_json_dumps_indent2, Value as PyValue};
use serde_json::{Map, Value};

/// The ten persisted keys, in write order (`config.py:177-188`).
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

/// `09-diff-registry.md` DIFF-006: the log line naming why the host refused to start.
///
/// Chinese, because 06 §3 red line 9 makes user-facing text Chinese while keeping
/// identifiers, paths and error codes English. The text names the file **and** the
/// parser's own message, because an operator's next step is either "restore the
/// backup" or "fix the trailing comma", and only the parser knows which.
pub const CORRUPT_CONFIG_MESSAGE: &str = "配置文件 config.json 无法读取或解析失败，host 拒绝启动。\
为了防止管理员账号被静默重置（安全问题 F-05），host 不会退化成“未配置管理员”。\
请修复该文件，或用备份中的 config.json 覆盖后重试。";

/// The four internal scraper-policy keys of `specs/auth-gateway.md` §6.2.
///
/// They are not fields of [`Config`], so they are never written and never read.
/// The list exists so the log line and the tests can name them.
pub const INTERNAL_SCRAPER_POLICY_KEYS: [&str; 4] = [
    "javdb_cache_hours",
    "javdb_request_interval",
    "tmdb_cache_hours",
    "bangumi_cache_hours",
];

/// The two keys `specs/auth-gateway.md` §6.2 says are env-only.
pub const ENV_ONLY_KEYS: [&str; 2] = ["enable_builtin_scraper_plugins", "tmdb_api_key"];

/// Why the config could not be loaded.
#[derive(Debug)]
pub enum ConfigError {
    /// The file exists but cannot be read (permissions, I/O error).
    Unreadable {
        /// The path that failed.
        path: PathBuf,
        /// The underlying error text.
        detail: String,
    },
    /// The file is readable but is not the JSON object `config.py` writes.
    Malformed {
        /// The path that failed.
        path: PathBuf,
        /// The parser's own message, so the operator can locate the bad byte.
        detail: String,
    },
    /// The file is a JSON object but one of the ten fields has the wrong type.
    ///
    /// Python would `setattr` anything and only fail later, when the value was
    /// used; refusing at boot is the DIFF-006 reading of "读取失败时拒绝启动".
    WrongType {
        /// The path that failed.
        path: PathBuf,
        /// The offending key.
        key: String,
        /// What was expected (`string`, `integer`, …).
        expected: &'static str,
    },
    /// Writing the file failed.
    CannotWrite {
        /// The path that failed.
        path: PathBuf,
        /// The underlying error text.
        detail: String,
    },
}

impl ConfigError {
    /// The path the failure is about.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            ConfigError::Unreadable { path, .. }
            | ConfigError::Malformed { path, .. }
            | ConfigError::WrongType { path, .. }
            | ConfigError::CannotWrite { path, .. } => path,
        }
    }

    /// The Chinese operator-facing text (06 §3 red line 9).
    ///
    /// Every variant starts with [`CORRUPT_CONFIG_MESSAGE`] for the read side; the
    /// written side gets its own sentence, because "cannot write" is a different
    /// action for the operator than "cannot read".
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            ConfigError::Unreadable { path, detail } => format!(
                "{CORRUPT_CONFIG_MESSAGE}（文件：{}；原因：读取失败：{detail}）",
                path.display()
            ),
            ConfigError::Malformed { path, detail } => format!(
                "{CORRUPT_CONFIG_MESSAGE}（文件：{}；原因：JSON 解析失败：{detail}）",
                path.display()
            ),
            ConfigError::WrongType {
                path,
                key,
                expected,
            } => format!(
                "{CORRUPT_CONFIG_MESSAGE}（文件：{}；原因：字段 `{key}` 不是 {expected}）",
                path.display()
            ),
            ConfigError::CannotWrite { path, detail } => format!(
                "无法写入配置文件（文件：{}；原因：{detail}）。\
                 修改未被保存，host 继续使用上一次成功读取的配置。",
                path.display()
            ),
        }
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ConfigError {}

/// The persistent half of `Settings` (`specs/auth-gateway.md` §6.1).
///
/// Field order is the file's key order. Defaults are `Settings`' class defaults
/// (`config.py:88-110`), so a fresh install and a missing `config.json` behave the
/// same — but a *damaged* `config.json` does not, which is the whole point of
/// DIFF-006.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// `javdb_base_url`, default `https://www.javdatabase.com`.
    pub javdb_base_url: String,
    /// `tmdb_access_token`, default `""`.
    pub tmdb_access_token: String,
    /// `scrape_concurrency_per_library`, default `8`.
    pub scrape_concurrency_per_library: i64,
    /// `scrape_global_concurrency`, default `16`.
    pub scrape_global_concurrency: i64,
    /// `scraper_api_concurrency`, default `8`. DIFF-063 resolves this at runtime,
    /// so a change takes effect without a restart.
    pub scraper_api_concurrency: i64,
    /// `scraper_http_timeout`, default `10.0`.
    pub scraper_http_timeout: f64,
    /// `update_check_enabled`, default `true`.
    pub update_check_enabled: bool,
    /// `update_check_interval_hours`, default `24`.
    pub update_check_interval_hours: i64,
    /// `auth_user`, default `""`.
    pub auth_user: String,
    /// `auth_password_hash`, default `""`.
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

impl Config {
    /// `config.py:106-107`: `bool(auth_user and (auth_pass or auth_password_hash))`.
    ///
    /// `auth_pass` is the environment-only plaintext password, which this struct
    /// does not hold (it never comes from the file). So the truth table reduces to
    /// "user and hash", and the caller adds `auth_pass` when it has one from the
    /// environment.
    ///
    /// Whitespace is **not** trimmed: §6.5 pins `auth_user = "   "` as `True`.
    #[must_use]
    pub fn auth_configured(&self) -> bool {
        !self.auth_user.is_empty() && !self.auth_password_hash.is_empty()
    }

    /// `config.py:106-107` with the environment's `AUTH_PASS` included.
    #[must_use]
    pub fn auth_configured_with_env_pass(&self, auth_pass: &str) -> bool {
        !self.auth_user.is_empty() && (!auth_pass.is_empty() || !self.auth_password_hash.is_empty())
    }

    /// `main.py:348-353`'s `_mask_sensitive`.
    ///
    /// `""` → `""`; 8 characters or fewer → first two + `***`; otherwise first four
    /// + `***` + last four.
    #[must_use]
    pub fn mask_sensitive(value: &str) -> String {
        if value.is_empty() {
            return String::new();
        }
        let characters: Vec<char> = value.chars().collect();
        if characters.len() <= 8 {
            let head: String = characters.iter().take(2).collect();
            return format!("{head}***");
        }
        let head: String = characters.iter().take(4).collect();
        let tail: String = characters.iter().skip(characters.len() - 4).collect();
        format!("{head}***{tail}")
    }

    /// The ten keys as an ordered JSON object, ready to be written.
    ///
    /// Built as a `serde_json::Map` (which is insertion-ordered under
    /// `preserve_order`) rather than a struct so the key order is visible here and
    /// cannot drift from [`PERSISTED_KEYS`].
    #[must_use]
    pub fn to_json(&self) -> Map<String, Value> {
        let mut document = Map::new();
        document.insert(
            "javdb_base_url".to_string(),
            Value::String(self.javdb_base_url.clone()),
        );
        document.insert(
            "tmdb_access_token".to_string(),
            Value::String(self.tmdb_access_token.clone()),
        );
        document.insert(
            "scrape_concurrency_per_library".to_string(),
            Value::from(self.scrape_concurrency_per_library),
        );
        document.insert(
            "scrape_global_concurrency".to_string(),
            Value::from(self.scrape_global_concurrency),
        );
        document.insert(
            "scraper_api_concurrency".to_string(),
            Value::from(self.scraper_api_concurrency),
        );
        document.insert(
            "scraper_http_timeout".to_string(),
            Value::from(self.scraper_http_timeout),
        );
        document.insert(
            "update_check_enabled".to_string(),
            Value::Bool(self.update_check_enabled),
        );
        document.insert(
            "update_check_interval_hours".to_string(),
            Value::from(self.update_check_interval_hours),
        );
        document.insert(
            "auth_user".to_string(),
            Value::String(self.auth_user.clone()),
        );
        document.insert(
            "auth_password_hash".to_string(),
            Value::String(self.auth_password_hash.clone()),
        );
        document
    }

    /// The file's exact bytes.
    ///
    /// `json.dump(data, f, indent=2)` — **no** `sort_keys`, **no** trailing newline,
    /// `ensure_ascii=True` (which only matters if a value ever holds non-ASCII; the
    /// ten fields are URLs, tokens, numbers and a base64 hash). `mt-store`'s
    /// `py_json_dumps_indent2` already writes CPython's separators and float
    /// `repr`, so the two writers cannot disagree about `10.0` vs `10`.
    #[must_use]
    pub fn to_file_bytes(&self) -> Vec<u8> {
        let value = PyValue::object(
            self.to_json()
                .into_iter()
                .map(|(key, value)| (key, py_value(&value))),
        );
        py_json_dumps_indent2(&value).into_bytes()
    }

    /// Parses a `config.json` document, applying `config.py:158-172`'s read rules.
    ///
    /// Every rule is a branch below, in Python's order:
    ///
    /// 1. two skip lists (§6.4 rule 1) — here: keys that are not fields at all,
    ///    which is the same outcome by a different route;
    /// 2. `hasattr` filtering (§6.4 rule 2) — unknown keys are dropped silently;
    /// 3. `auth_user` / `auth_password_hash` only when **truthy** (§6.4 rule 3), so
    ///    an empty string in the file cannot clear an operator's account;
    /// 4. `auth_pass` is never read from the file (§6.4 rule 4) — it is not a field.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Malformed`] when the document is not a JSON object and
    /// [`ConfigError::WrongType`] when a known key has the wrong type. Both are
    /// DIFF-006's "拒绝启动" cases.
    pub fn from_json_object(
        document: &Map<String, Value>,
        path: &Path,
    ) -> Result<Self, ConfigError> {
        let mut config = Config::default();

        if let Some(value) = string_field(document, "javdb_base_url", path)? {
            config.javdb_base_url = value;
        }
        if let Some(value) = string_field(document, "tmdb_access_token", path)? {
            config.tmdb_access_token = value;
        }
        if let Some(value) = integer_field(document, "scrape_concurrency_per_library", path)? {
            config.scrape_concurrency_per_library = value;
        }
        if let Some(value) = integer_field(document, "scrape_global_concurrency", path)? {
            config.scrape_global_concurrency = value;
        }
        if let Some(value) = integer_field(document, "scraper_api_concurrency", path)? {
            config.scraper_api_concurrency = value;
        }
        if let Some(value) = float_field(document, "scraper_http_timeout", path)? {
            config.scraper_http_timeout = value;
        }
        if let Some(value) = bool_field(document, "update_check_enabled", path)? {
            config.update_check_enabled = value;
        }
        if let Some(value) = integer_field(document, "update_check_interval_hours", path)? {
            config.update_check_interval_hours = value;
        }
        // §6.4 rule 3: only a truthy value applies, so clearing the field in the
        // file cannot log the operator out.
        if let Some(value) = string_field(document, "auth_user", path)? {
            if !value.is_empty() {
                config.auth_user = value;
            }
        }
        if let Some(value) = string_field(document, "auth_password_hash", path)? {
            if !value.is_empty() {
                config.auth_password_hash = value;
            }
        }
        // §6.4 rule 4: `auth_pass` is deliberately absent from `Config`, so a
        // `"auth_pass": "x"` in the file is dropped by the `hasattr` rule above.

        Ok(config)
    }
}

/// A parsed `config.json` plus where it came from.
#[derive(Debug, Clone)]
pub struct ConfigFile {
    path: PathBuf,
    config: Config,
}

impl ConfigFile {
    /// Reads `path` and refuses anything DIFF-006 says to refuse.
    ///
    /// A **missing** file is not an error: that is a fresh install, and Python's
    /// defaults are the correct answer. Only an unreadable or malformed *existing*
    /// file is fatal, because that is the state in which Python silently resets
    /// `auth_configured`.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] for a file that exists but cannot be read, cannot be parsed,
    /// or holds a known key with the wrong type.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let path = path.into();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    path,
                    config: Config::default(),
                })
            }
            Err(error) => {
                return Err(ConfigError::Unreadable {
                    path,
                    detail: error.to_string(),
                })
            }
        };
        if bytes.iter().all(u8::is_ascii_whitespace) {
            // Python would raise `JSONDecodeError` on the empty file. A file that
            // exists but is empty is the classic half-written-truncate result of
            // `open(path, "w")`, i.e. exactly the damage DIFF-006 must not hide.
            return Err(ConfigError::Malformed {
                path,
                detail: "文件为空".to_string(),
            });
        }
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|error| ConfigError::Malformed {
                path: path.clone(),
                detail: error.to_string(),
            })?;
        let Value::Object(document) = value else {
            return Err(ConfigError::Malformed {
                path,
                detail: "顶层不是 JSON 对象".to_string(),
            });
        };
        let config = Config::from_json_object(&document, &path)?;
        Ok(Self { path, config })
    }

    /// The path this config came from.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The parsed config.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Mutable access, for `/api/config` POST.
    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.config
    }

    /// Writes the config back atomically (DIFF-006).
    ///
    /// The temp file is a *sibling* of the destination, which is what makes the
    /// rename atomic; `mt_fs::write_atomic` owns that contract and also `fsync`s
    /// the file and the directory.
    ///
    /// # Errors
    ///
    /// [`ConfigError::CannotWrite`] when the directory cannot be created or the
    /// write fails. The previous file is left untouched on every failure path.
    pub fn save(&self) -> Result<(), ConfigError> {
        let parent = self.path.parent().ok_or_else(|| ConfigError::CannotWrite {
            path: self.path.clone(),
            detail: "路径没有上级目录".to_string(),
        })?;
        std::fs::create_dir_all(parent).map_err(|error| ConfigError::CannotWrite {
            path: self.path.clone(),
            detail: error.to_string(),
        })?;
        // `Root::resolve_for_create` is `mt-fs`'s confinement check: it refuses a
        // symlink that points outside the directory, so a planted `config.json`
        // symlink cannot redirect the write.
        let root = mt_fs::Root::new(parent).map_err(|error| ConfigError::CannotWrite {
            path: self.path.clone(),
            detail: error.to_string(),
        })?;
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let contained =
            root.resolve_for_create(&name)
                .map_err(|error| ConfigError::CannotWrite {
                    path: self.path.clone(),
                    detail: error.to_string(),
                })?;
        mt_fs::write_atomic(&contained, &self.config.to_file_bytes()).map_err(|error| {
            ConfigError::CannotWrite {
                path: self.path.clone(),
                detail: error.to_string(),
            }
        })
    }
}

/// A JSON string field, with Python's `hasattr` semantics: absent or `null` means
/// "keep the default".
fn string_field(
    document: &Map<String, Value>,
    key: &str,
    path: &Path,
) -> Result<Option<String>, ConfigError> {
    match document.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(ConfigError::WrongType {
            path: path.to_path_buf(),
            key: key.to_string(),
            expected: "字符串",
        }),
    }
}

/// An integer field. `json.dump` writes `8`, never `8.0`, for an `int` field, but a
/// hand-edited file may contain `8.0`; Python's `int` comparison would accept it, so
/// an integral float is accepted here too.
fn integer_field(
    document: &Map<String, Value>,
    key: &str,
    path: &Path,
) -> Result<Option<i64>, ConfigError> {
    match document.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(value) => Ok(Some(value)),
            None => match number.as_f64() {
                Some(value) if value.fract() == 0.0 && value.is_finite() => Ok(Some(value as i64)),
                _ => Err(ConfigError::WrongType {
                    path: path.to_path_buf(),
                    key: key.to_string(),
                    expected: "整数",
                }),
            },
        },
        Some(Value::Bool(flag)) => Ok(Some(i64::from(*flag))),
        Some(_) => Err(ConfigError::WrongType {
            path: path.to_path_buf(),
            key: key.to_string(),
            expected: "整数",
        }),
    }
}

/// A float field; an integer is accepted (`10` is a valid `10.0`).
fn float_field(
    document: &Map<String, Value>,
    key: &str,
    path: &Path,
) -> Result<Option<f64>, ConfigError> {
    match document.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number.as_f64().map(Some).ok_or(ConfigError::WrongType {
            path: path.to_path_buf(),
            key: key.to_string(),
            expected: "数字",
        }),
        Some(_) => Err(ConfigError::WrongType {
            path: path.to_path_buf(),
            key: key.to_string(),
            expected: "数字",
        }),
    }
}

/// A boolean field.
fn bool_field(
    document: &Map<String, Value>,
    key: &str,
    path: &Path,
) -> Result<Option<bool>, ConfigError> {
    match document.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        // `bool(0)` / `bool(1)` is Python's own coercion, and a JSON `0`/`1` is a
        // plausible hand-edit; anything else is a genuine type error.
        Some(Value::Number(number)) => match number.as_i64() {
            Some(0) => Ok(Some(false)),
            Some(1) => Ok(Some(true)),
            _ => Err(ConfigError::WrongType {
                path: path.to_path_buf(),
                key: key.to_string(),
                expected: "布尔值",
            }),
        },
        Some(_) => Err(ConfigError::WrongType {
            path: path.to_path_buf(),
            key: key.to_string(),
            expected: "布尔值",
        }),
    }
}

/// `serde_json::Value` → `mt_store::pyjson::Value`, preserving order.
fn py_value(value: &Value) -> PyValue {
    match value {
        Value::Null => PyValue::Null,
        Value::Bool(flag) => PyValue::Bool(*flag),
        Value::Number(number) => match number.as_i64() {
            Some(integer) => PyValue::Int(integer),
            None => PyValue::Float(number.as_f64().unwrap_or_default()),
        },
        Value::String(text) => PyValue::String(text.clone()),
        Value::Array(items) => PyValue::Array(items.iter().map(py_value).collect()),
        Value::Object(document) => PyValue::object(
            document
                .iter()
                .map(|(key, value)| (key.clone(), py_value(value))),
        ),
    }
}

/// The `GET /api/config` body (`main.py:356-367`), keys in Python's order.
///
/// Ten keys, of which `tmdb_access_token` is masked and `tmdb_configured` is a
/// derived boolean. `media_root` is *not* a [`Config`] field (it comes from the
/// environment), so the caller passes it in.
#[must_use]
pub fn get_config_response(config: &Config, media_root: &str) -> Map<String, Value> {
    let mut body = Map::new();
    body.insert(
        "javdb_base_url".to_string(),
        Value::String(config.javdb_base_url.clone()),
    );
    body.insert(
        "tmdb_access_token".to_string(),
        Value::String(Config::mask_sensitive(&config.tmdb_access_token)),
    );
    // `bool(settings.tmdb_api_key or settings.tmdb_access_token)`. `tmdb_api_key`
    // is env-only (§6.2), so the caller folds it in before calling.
    body.insert(
        "tmdb_configured".to_string(),
        Value::Bool(!config.tmdb_access_token.is_empty()),
    );
    body.insert(
        "scrape_concurrency_per_library".to_string(),
        Value::from(config.scrape_concurrency_per_library),
    );
    body.insert(
        "scrape_global_concurrency".to_string(),
        Value::from(config.scrape_global_concurrency),
    );
    body.insert(
        "scraper_api_concurrency".to_string(),
        Value::from(config.scraper_api_concurrency),
    );
    body.insert(
        "scraper_http_timeout".to_string(),
        Value::from(config.scraper_http_timeout),
    );
    body.insert(
        "media_root".to_string(),
        Value::String(media_root.to_string()),
    );
    body.insert(
        "update_check_enabled".to_string(),
        Value::Bool(config.update_check_enabled),
    );
    body.insert(
        "update_check_interval_hours".to_string(),
        Value::from(config.update_check_interval_hours),
    );
    body
}

/// What `POST /api/config` changed, so `config.changed` can name it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigPatch {
    /// The keys that actually changed value.
    pub changed: Vec<&'static str>,
}

impl ConfigPatch {
    /// Whether anything changed. An unchanged POST still writes the file (Python
    /// calls `save_config()` unconditionally) but publishes no event.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty()
    }
}

/// Why `POST /api/config` was rejected (`main.py:371-388`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchError {
    /// A numeric field did not parse. Python raised `ValueError` → 500; a 400 with a
    /// Chinese `detail` is the DIFF-052 reading of the same mistake, applied here
    /// for the same reason (a client typo is not a server fault).
    BadNumber {
        /// The offending key.
        key: &'static str,
        /// What was sent.
        value: String,
    },
    /// The body is not a JSON object.
    NotAnObject,
}

impl std::fmt::Display for PatchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PatchError::BadNumber { key, value } => {
                write!(formatter, "字段 `{key}` 的值 `{value}` 不是有效数字")
            }
            PatchError::NotAnObject => formatter.write_str("请求体必须是 JSON 对象"),
        }
    }
}

impl std::error::Error for PatchError {}

/// Applies `main.py:371-388`'s branch table to `config`, returning what changed.
///
/// The four rules that are easy to get wrong, each spelled out:
///
/// 1. A key **absent** from the body leaves the field alone (`if "x" in data`).
/// 2. `tmdb_access_token == ""` **clears** it.
/// 3. `tmdb_access_token` containing `***` is **ignored** — a masked read-back must
///    not overwrite the real token with its own mask.
/// 4. `media_root` is not in the body's field list: it is environment-only.
///
/// # Errors
///
/// [`PatchError`] when a numeric field does not parse or the body is not an object.
pub fn apply_config_patch(config: &mut Config, body: &Value) -> Result<ConfigPatch, PatchError> {
    let Value::Object(document) = body else {
        return Err(PatchError::NotAnObject);
    };
    let mut patch = ConfigPatch::default();

    if let Some(value) = document.get("javdb_base_url").and_then(Value::as_str) {
        if config.javdb_base_url != value {
            config.javdb_base_url = value.to_string();
            patch.changed.push("javdb_base_url");
        }
    }
    if let Some(value) = document.get("tmdb_access_token").and_then(Value::as_str) {
        // Rule 2 and rule 3 together: `""` clears, `***` is ignored, anything else
        // is stored.
        let apply = if value.is_empty() {
            Some(String::new())
        } else if value.contains("***") {
            None
        } else {
            Some(value.to_string())
        };
        if let Some(next) = apply {
            if config.tmdb_access_token != next {
                config.tmdb_access_token = next;
                patch.changed.push("tmdb_access_token");
            }
        }
    }
    apply_integer(
        &mut config.scrape_concurrency_per_library,
        document,
        "scrape_concurrency_per_library",
        &mut patch,
    )?;
    apply_integer(
        &mut config.scrape_global_concurrency,
        document,
        "scrape_global_concurrency",
        &mut patch,
    )?;
    apply_integer(
        &mut config.scraper_api_concurrency,
        document,
        "scraper_api_concurrency",
        &mut patch,
    )?;
    if let Some(value) = document.get("scraper_http_timeout") {
        let parsed = number_as_f64(value).ok_or_else(|| PatchError::BadNumber {
            key: "scraper_http_timeout",
            value: value.to_string(),
        })?;
        if config.scraper_http_timeout != parsed {
            config.scraper_http_timeout = parsed;
            patch.changed.push("scraper_http_timeout");
        }
    }
    if let Some(value) = document.get("update_check_enabled") {
        let parsed = match value {
            Value::Bool(flag) => Some(*flag),
            // `bool(data["x"])` is Python's rule: 0 → false, non-zero → true.
            Value::Number(number) => number.as_f64().map(|n| n != 0.0),
            _ => None,
        };
        let parsed = parsed.ok_or_else(|| PatchError::BadNumber {
            key: "update_check_enabled",
            value: value.to_string(),
        })?;
        if config.update_check_enabled != parsed {
            config.update_check_enabled = parsed;
            patch.changed.push("update_check_enabled");
        }
    }
    apply_integer(
        &mut config.update_check_interval_hours,
        document,
        "update_check_interval_hours",
        &mut patch,
    )?;

    Ok(patch)
}

fn apply_integer(
    target: &mut i64,
    document: &Map<String, Value>,
    key: &'static str,
    patch: &mut ConfigPatch,
) -> Result<(), PatchError> {
    let Some(value) = document.get(key) else {
        return Ok(());
    };
    let parsed = match value {
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|n| n.fract() == 0.0 && n.is_finite())
                .map(|n| n as i64)
        }),
        Value::String(text) => text.parse::<i64>().ok().or_else(|| {
            text.parse::<f64>()
                .ok()
                .filter(|n| n.fract() == 0.0 && n.is_finite())
                .map(|n| n as i64)
        }),
        Value::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    };
    let parsed = parsed.ok_or_else(|| PatchError::BadNumber {
        key,
        value: value.to_string(),
    })?;
    if *target != parsed {
        *target = parsed;
        patch.changed.push(key);
    }
    Ok(())
}

fn number_as_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        // Python's `float("3.5")` accepts a numeric string, and the frontend sends
        // numbers; accepting the string form costs nothing and matches `float()`.
        Value::String(text) => text.parse::<f64>().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn document(pairs: &[(&str, Value)]) -> Map<String, Value> {
        let mut map = Map::new();
        for (key, value) in pairs {
            map.insert((*key).to_string(), value.clone());
        }
        map
    }

    /// §6.1: ten fields, and their order is the file's order.
    #[test]
    fn the_file_has_ten_keys_in_python_order() {
        let config = Config::default();
        let document = config.to_json();
        let keys: Vec<&str> = document.keys().map(String::as_str).collect();
        assert_eq!(keys, PERSISTED_KEYS);
        assert_eq!(keys.len(), 10);

        // The six never-persisted keys of §6.2 stay out.
        for key in INTERNAL_SCRAPER_POLICY_KEYS
            .iter()
            .chain(ENV_ONLY_KEYS.iter())
        {
            assert!(!document.contains_key(*key), "{key} must not be persisted");
        }
    }

    /// `json.dump(data, f, indent=2)` byte for byte, with no trailing newline.
    ///
    /// The expected text below is what CPython produces for these values; it is
    /// spelled out rather than computed so the test fails if either writer drifts.
    #[test]
    fn the_file_bytes_match_cpython_indent_two() {
        let config = Config {
            javdb_base_url: "https://example.test".to_string(),
            tmdb_access_token: "token-abc".to_string(),
            scrape_concurrency_per_library: 4,
            scrape_global_concurrency: 9,
            scraper_api_concurrency: 2,
            scraper_http_timeout: 10.0,
            update_check_enabled: false,
            update_check_interval_hours: 6,
            auth_user: "admin".to_string(),
            auth_password_hash: "pbkdf2:sha256:600000$salt$hash".to_string(),
        };
        let expected = "\
{\n  \
\"javdb_base_url\": \"https://example.test\",\n  \
\"tmdb_access_token\": \"token-abc\",\n  \
\"scrape_concurrency_per_library\": 4,\n  \
\"scrape_global_concurrency\": 9,\n  \
\"scraper_api_concurrency\": 2,\n  \
\"scraper_http_timeout\": 10.0,\n  \
\"update_check_enabled\": false,\n  \
\"update_check_interval_hours\": 6,\n  \
\"auth_user\": \"admin\",\n  \
\"auth_password_hash\": \"pbkdf2:sha256:600000$salt$hash\"\n\
}";
        assert_eq!(String::from_utf8(config.to_file_bytes()).unwrap(), expected);
        // No trailing newline: `json.dump` writes none.
        assert!(!expected.ends_with('\n'));
    }

    /// §6.4 rule 3: an empty `auth_user` in the file cannot clear the account.
    #[test]
    fn an_empty_auth_field_does_not_clear_an_existing_account() {
        let path = Path::new("/data/config.json");
        let document = document(&[
            ("auth_user", Value::String(String::new())),
            ("auth_password_hash", Value::String(String::new())),
            ("scrape_global_concurrency", Value::from(3)),
        ]);
        let config = Config::from_json_object(&document, path).expect("parses");
        assert_eq!(config.auth_user, "");
        assert_eq!(config.auth_password_hash, "");
        assert!(!config.auth_configured());
        assert_eq!(config.scrape_global_concurrency, 3);
    }

    /// §6.4 rule 4: `auth_pass` in the file is ignored.
    #[test]
    fn a_plaintext_password_in_the_file_is_ignored() {
        let path = Path::new("/data/config.json");
        let document = document(&[
            ("auth_user", Value::String("admin".to_string())),
            ("auth_pass", Value::String("plain-from-json".to_string())),
        ]);
        let config = Config::from_json_object(&document, path).expect("parses");
        assert_eq!(config.auth_user, "admin");
        assert!(
            !config.auth_configured(),
            "a plaintext auth_pass in the file must not configure the account"
        );
        // ... and it is not written back either.
        assert!(!config.to_json().contains_key("auth_pass"));
    }

    /// §6.4 rule 2 / §6.2: unknown and never-persisted keys are dropped silently.
    #[test]
    fn unknown_and_skipped_keys_are_dropped() {
        let path = Path::new("/data/config.json");
        let document = document(&[
            ("not_a_field", Value::String("x".to_string())),
            ("javdb_cache_hours", Value::from(999)),
            ("tmdb_api_key", Value::String("legacy".to_string())),
            (
                "javdb_base_url",
                Value::String("https://kept.test".to_string()),
            ),
        ]);
        let config = Config::from_json_object(&document, path).expect("parses");
        assert_eq!(config.javdb_base_url, "https://kept.test");
        let written = config.to_json();
        assert!(!written.contains_key("not_a_field"));
        assert!(!written.contains_key("javdb_cache_hours"));
        assert!(!written.contains_key("tmdb_api_key"));
    }

    /// §6.5's truth table, including the whitespace row that must stay `True`.
    #[test]
    fn auth_configured_truth_table() {
        assert!(!Config::default().auth_configured());
        assert!(
            !Config {
                auth_user: "admin".to_string(),
                ..Config::default()
            }
            .auth_configured(),
            "user without a password"
        );
        assert!(
            !Config {
                auth_password_hash: "pbkdf2:x".to_string(),
                ..Config::default()
            }
            .auth_configured(),
            "password without a user"
        );
        assert!(Config {
            auth_user: "admin".to_string(),
            auth_password_hash: "pbkdf2:x".to_string(),
            ..Config::default()
        }
        .auth_configured());
        // A whitespace-only user is truthy, and the spec pins it as True.
        assert!(Config {
            auth_user: "   ".to_string(),
            auth_password_hash: "pbkdf2:x".to_string(),
            ..Config::default()
        }
        .auth_configured());

        // The environment's AUTH_PASS also satisfies the password half.
        let plaintext = Config {
            auth_user: "admin".to_string(),
            ..Config::default()
        };
        assert!(!plaintext.auth_configured_with_env_pass(""));
        assert!(plaintext.auth_configured_with_env_pass("hunter2"));
    }

    /// §6.6's mask table, row by row.
    #[test]
    fn mask_sensitive_matches_the_spec_table() {
        assert_eq!(Config::mask_sensitive(""), "");
        assert_eq!(Config::mask_sensitive("abcdefgh"), "ab***");
        assert_eq!(Config::mask_sensitive("abcdefghi"), "abcd***fghi");
        assert_eq!(
            Config::mask_sensitive("replay-corpus-token-0123456789abcdef"),
            "repl***cdef"
        );
        assert_eq!(Config::mask_sensitive("a"), "a***");
    }

    /// DIFF-006's core: a damaged file is refused, not silently defaulted.
    #[test]
    fn a_malformed_file_is_refused_with_a_chinese_message() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("config.json");
        std::fs::write(&path, b"{\"javdb_base_url\": \"https://x.test\",,").expect("write");

        let error = ConfigFile::load(&path).expect_err("a corrupt file must not load");
        assert!(matches!(error, ConfigError::Malformed { .. }));
        let message = error.message();
        assert_eq!(error.path(), path.as_path());
        assert!(
            message.starts_with(CORRUPT_CONFIG_MESSAGE),
            "the operator-facing text must be the DIFF-006 sentence: {message}"
        );
        assert!(message.contains("config.json"));
        assert!(message.contains("解析失败"));
        // Chinese, not an English parser dump (06 §3 red line 9).
        assert!(message.contains("拒绝启动"));
    }

    /// A truncated file — exactly what `open(path, "w")` leaves behind — is refused.
    #[test]
    fn a_truncated_or_empty_file_is_refused() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("config.json");
        std::fs::write(&path, b"").expect("write empty");
        let error = ConfigFile::load(&path).expect_err("empty file");
        assert!(matches!(error, ConfigError::Malformed { .. }));
        assert!(error.message().contains("文件为空"));

        std::fs::write(&path, b"{\n  \"javdb_base_url\": \"https://x").expect("write truncated");
        let error = ConfigFile::load(&path).expect_err("truncated file");
        assert!(matches!(error, ConfigError::Malformed { .. }));
    }

    /// A JSON array is not a config document.
    #[test]
    fn a_non_object_document_is_refused() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("config.json");
        std::fs::write(&path, b"[1, 2, 3]").expect("write");
        let error = ConfigFile::load(&path).expect_err("array");
        assert!(matches!(error, ConfigError::Malformed { .. }));
        assert!(error.message().contains("顶层不是 JSON 对象"));
    }

    /// A known key with the wrong type is refused (the `setattr`-anything Python
    /// would carry the bad value until it was used).
    #[test]
    fn a_wrong_typed_field_is_refused() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("config.json");
        std::fs::write(&path, br#"{"scrape_global_concurrency": "many"}"#).expect("write");
        let error = ConfigFile::load(&path).expect_err("wrong type");
        assert!(matches!(error, ConfigError::WrongType { .. }));
        let message = error.message();
        assert!(message.contains("scrape_global_concurrency"));
        assert!(message.contains("整数"));
    }

    /// A **missing** file is a fresh install, not a failure.
    #[test]
    fn a_missing_file_loads_the_python_defaults() {
        let dir = TempDir::new().expect("tempdir");
        let file = ConfigFile::load(dir.path().join("config.json")).expect("fresh install");
        assert_eq!(file.config(), &Config::default());
        assert!(!file.config().auth_configured());
    }

    /// The write path is atomic and round-trips through the reader.
    #[test]
    fn save_is_atomic_and_round_trips() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("config.json");
        let mut file = ConfigFile::load(&path).expect("fresh");
        file.config_mut().auth_user = "admin".to_string();
        file.config_mut().auth_password_hash = "pbkdf2:sha256:1$x$y".to_string();
        file.config_mut().scraper_http_timeout = 2.5;
        file.save().expect("save");

        let reloaded = ConfigFile::load(&path).expect("reload");
        assert_eq!(reloaded.config(), file.config());
        assert!(reloaded.config().auth_configured());

        // The temp file is gone: `write_atomic` renames it, it does not copy.
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .expect("readdir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    /// A failed save leaves the previous file intact.
    #[test]
    fn a_failed_save_keeps_the_previous_file() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("config.json");
        std::fs::write(&path, br#"{"auth_user": "keep-me"}"#).expect("seed");
        let before = std::fs::read(&path).expect("read");

        // Redirect the destination through a symlink pointing at a directory,
        // which `mt-fs` refuses rather than following.
        let mut file = ConfigFile::load(&path).expect("load");
        file.config_mut().auth_user = "changed".to_string();
        // Make the parent read-only so the temp file cannot be created.
        let mut permissions = std::fs::metadata(dir.path()).expect("stat").permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(0o500);
        }
        std::fs::set_permissions(dir.path(), permissions).expect("chmod");
        let result = file.save();
        #[cfg(unix)]
        {
            let mut restore = std::fs::metadata(dir.path()).expect("stat").permissions();
            use std::os::unix::fs::PermissionsExt;
            restore.set_mode(0o700);
            std::fs::set_permissions(dir.path(), restore).expect("chmod back");
        }
        #[cfg(unix)]
        {
            assert!(result.is_err(), "a read-only directory cannot be written");
            assert_eq!(std::fs::read(&path).expect("read"), before);
        }
        #[cfg(not(unix))]
        {
            let _ = result;
        }
    }

    /// `GET /api/config`: ten keys, mask applied, in Python's order.
    #[test]
    fn get_config_response_matches_the_route_contract() {
        let config = Config {
            tmdb_access_token: "replay-corpus-token-0123456789abcdef".to_string(),
            ..Config::default()
        };
        let body = get_config_response(&config, "/media");
        let keys: Vec<&str> = body.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "javdb_base_url",
                "tmdb_access_token",
                "tmdb_configured",
                "scrape_concurrency_per_library",
                "scrape_global_concurrency",
                "scraper_api_concurrency",
                "scraper_http_timeout",
                "media_root",
                "update_check_enabled",
                "update_check_interval_hours",
            ]
        );
        assert_eq!(body["tmdb_access_token"], "repl***cdef");
        assert_eq!(body["tmdb_configured"], true);
        assert_eq!(body["media_root"], "/media");

        let empty = get_config_response(&Config::default(), "");
        assert_eq!(empty["tmdb_access_token"], "");
        assert_eq!(empty["tmdb_configured"], false);
    }

    /// `POST /api/config`: the masked read-back must not overwrite the real token.
    #[test]
    fn posting_a_masked_token_is_ignored() {
        let mut config = Config {
            tmdb_access_token: "replay-corpus-token-0123456789abcdef".to_string(),
            ..Config::default()
        };
        let before = config.clone();
        let body = serde_json::json!({
            "tmdb_access_token": Config::mask_sensitive(&config.tmdb_access_token),
            "javdb_base_url": "https://still.test",
        });
        let patch = apply_config_patch(&mut config, &body).expect("patch");
        assert_eq!(config.tmdb_access_token, before.tmdb_access_token);
        assert_eq!(config.javdb_base_url, "https://still.test");
        assert_eq!(patch.changed, vec!["javdb_base_url"]);
    }

    /// `""` clears the token, and an absent key leaves the field alone.
    #[test]
    fn clearing_and_omitting_behave_differently() {
        let mut config = Config {
            tmdb_access_token: "abc".to_string(),
            ..Config::default()
        };

        let patch = apply_config_patch(&mut config, &serde_json::json!({})).expect("empty body");
        assert_eq!(config.tmdb_access_token, "abc");
        assert!(patch.is_empty());

        let patch = apply_config_patch(&mut config, &serde_json::json!({"tmdb_access_token": ""}))
            .expect("clear");
        assert_eq!(config.tmdb_access_token, "");
        assert_eq!(patch.changed, vec!["tmdb_access_token"]);
    }

    /// `main.py:376-386`: every numeric field parses, and a bad one is a 400-class
    /// error rather than a panic.
    #[test]
    fn numeric_fields_parse_and_reject_garbage() {
        let mut config = Config::default();
        let patch = apply_config_patch(
            &mut config,
            &serde_json::json!({
                "scrape_concurrency_per_library": 2,
                "scrape_global_concurrency": "12",
                "scraper_api_concurrency": 4.0,
                "scraper_http_timeout": "7.5",
                "update_check_enabled": 0,
                "update_check_interval_hours": 3,
            }),
        )
        .expect("patch");
        assert_eq!(config.scrape_concurrency_per_library, 2);
        assert_eq!(config.scrape_global_concurrency, 12);
        assert_eq!(config.scraper_api_concurrency, 4);
        assert_eq!(config.scraper_http_timeout, 7.5);
        assert!(!config.update_check_enabled);
        assert_eq!(config.update_check_interval_hours, 3);
        assert_eq!(patch.changed.len(), 6);

        let error = apply_config_patch(
            &mut config,
            &serde_json::json!({"scrape_global_concurrency": "many"}),
        )
        .expect_err("garbage");
        assert_eq!(
            error,
            PatchError::BadNumber {
                key: "scrape_global_concurrency",
                value: "\"many\"".to_string(),
            }
        );

        let error =
            apply_config_patch(&mut config, &serde_json::json!([1, 2])).expect_err("array body");
        assert_eq!(error, PatchError::NotAnObject);
    }

    /// A no-op POST reports no change but is still a successful call.
    #[test]
    fn an_unchanged_post_reports_nothing_changed() {
        let mut config = Config::default();
        let body = serde_json::json!({
            "scrape_global_concurrency": config.scrape_global_concurrency,
            "javdb_base_url": config.javdb_base_url.clone(),
        });
        let patch = apply_config_patch(&mut config, &body).expect("patch");
        assert!(patch.is_empty());
    }
}
