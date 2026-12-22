//! Process-wide configuration the host passes in through environment variables
//! (03-contracts.md §3.1).
//!
//! | variable | meaning | required |
//! |---|---|---|
//! | `MT_MODULE_ID` | module id, equal to `module.json`'s `id` | yes |
//! | `MT_GEN` | monotonically increasing generation | yes |
//! | `MT_SOCKET` | UDS path to listen on, `/run/mediatree/<id>/<gen>.sock` | yes for the UDS runner |
//! | `MT_HOST_SOCKET` | host address for `/internal/*` calls | only for the host client |
//! | `MT_INTERNAL_TOKEN` | 32 random bytes as hex (03 §3.1) | yes |
//! | `MT_DATA_DIR` / `MT_MEDIA_ROOT` / `MT_DB_PATH` / `MT_RUNTIME_DB_PATH` | paths | passed through |
//! | `MT_LOG_FORMAT` | `json` for one JSON object per line | no (defaults to text) |
//!
//! # Why a struct instead of reading `std::env` at the call site
//!
//! Environment is process-global mutable state that a test cannot isolate without
//! a lock, and 06 red line 4 forbids exactly that shape of shared state. Reading it
//! **once**, at start-up, into a plain struct means:
//!
//! * tests construct [`ModuleContext`] directly (no `set_var`, no serial tests),
//! * two modules in one process can have different ids, sockets and tokens,
//! * a missing variable is reported with its name instead of a panic in a handler.
//!
//! [`ModuleContext::from_env`] is the only function in this crate that touches the
//! process environment.
//!
//! # Log format
//!
//! `MT_LOG_FORMAT=json` selects [`LogFormat::Json`], which [`crate::logging::init`]
//! turns into `tracing_subscriber`'s JSON formatter. Anything else — including an
//! unset variable — is [`LogFormat::Text`], because a developer running a module by
//! hand should get readable output without setting a variable, and the host always
//! sets `json` in a container (03 §3.1: "日志写到 stdout，由 host 统一聚合").

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::token::{InternalToken, TokenError};

/// How logs are rendered on stdout (03 §3.1, `MT_LOG_FORMAT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFormat {
    /// Human-readable, one line per event. The default.
    #[default]
    Text,
    /// One JSON object per line, for the host's aggregator.
    Json,
}

impl LogFormat {
    /// Parses `MT_LOG_FORMAT`. Case-insensitive; anything unknown is `text`.
    #[must_use]
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(text) if text.eq_ignore_ascii_case("json") => LogFormat::Json,
            _ => LogFormat::Text,
        }
    }

    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            LogFormat::Text => "text",
            LogFormat::Json => "json",
        }
    }
}

impl fmt::Display for LogFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Why the environment did not describe a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextError {
    /// A required variable was missing or empty.
    Missing {
        /// The variable's name, as the host spells it.
        variable: &'static str,
    },
    /// `MT_GEN` was present but not a non-negative integer.
    InvalidGeneration {
        /// What was found.
        found: String,
    },
    /// `MT_INTERNAL_TOKEN` was present but malformed.
    InvalidToken(TokenError),
    /// A path variable was present but not absolute.
    RelativePath {
        /// The variable's name.
        variable: &'static str,
        /// What was found.
        found: String,
    },
}

impl fmt::Display for ContextError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContextError::Missing { variable } => write!(
                formatter,
                "{variable} is not set; the host must export it before starting a module (03-contracts.md section 3.1)"
            ),
            ContextError::InvalidGeneration { found } => write!(
                formatter,
                "MT_GEN must be a non-negative integer, found `{found}` (03-contracts.md section 3.1)"
            ),
            ContextError::InvalidToken(error) => write!(formatter, "{error}"),
            ContextError::RelativePath { variable, found } => write!(
                formatter,
                "{variable} must be an absolute path, found `{found}` (03-contracts.md section 3.1)"
            ),
        }
    }
}

impl std::error::Error for ContextError {}

/// Everything the host told the module at start-up (03 §3.1).
///
/// Constructed by [`ModuleContext::from_env`] in a real process, or field by field
/// in a test. Cloning is cheap enough (a handful of `String`s) and the runner needs
/// two copies (one for the router, one for the caller), so it is `Clone`.
#[derive(Debug, Clone)]
pub struct ModuleContext {
    /// `MT_MODULE_ID`, equal to `module.json`'s `id`.
    pub module_id: String,
    /// `MT_GEN`, the generation number.
    pub generation: u64,
    /// `MT_SOCKET`, where the UDS runner listens. `None` for an in-process mount
    /// when the host did not set it.
    pub socket: Option<PathBuf>,
    /// `MT_HOST_SOCKET`, where the module calls `/internal/*` (03 §3.4).
    pub host_socket: Option<PathBuf>,
    /// `MT_STORAGED_SOCKET`：唯一写者 storaged 的 socket。
    pub storaged_socket: Option<PathBuf>,
    /// `MT_INTERNAL_TOKEN` (03 §3.2).
    pub internal_token: InternalToken,
    /// `MT_DATA_DIR`.
    pub data_dir: Option<PathBuf>,
    /// `MT_MEDIA_ROOT`.
    pub media_root: Option<PathBuf>,
    /// `MT_DB_PATH`.
    pub db_path: Option<PathBuf>,
    /// `MT_RUNTIME_DB_PATH`.
    pub runtime_db_path: Option<PathBuf>,
    /// `MT_LOG_FORMAT`.
    pub log_format: LogFormat,
    /// Per-call timeout for the host's `/internal/*` API.
    ///
    /// Not an environment variable in 03 §3.1: it is a module-side client policy,
    /// kept on the context so a test can shorten it.
    pub internal_timeout: Option<Duration>,
}

impl ModuleContext {
    /// Reads the documented variables exactly once.
    ///
    /// # Errors
    ///
    /// * [`ContextError::Missing`] for `MT_MODULE_ID`, `MT_GEN`, `MT_INTERNAL_TOKEN`.
    /// * [`ContextError::InvalidGeneration`] / [`ContextError::InvalidToken`].
    /// * [`ContextError::RelativePath`] for any of the four path variables.
    ///
    /// `MT_SOCKET` and `MT_HOST_SOCKET` are optional so the in-process mount works
    /// in a test without inventing paths; the UDS runner requires `MT_SOCKET` and
    /// says so itself.
    pub fn from_env() -> Result<Self, ContextError> {
        Self::from_lookup(|variable| std::env::var(variable).ok())
    }

    /// The testable half of [`ModuleContext::from_env`]: every lookup goes through
    /// `lookup`, so a test supplies a map instead of mutating the process
    /// environment (06 red line 4).
    ///
    /// # Errors
    ///
    /// Same as [`ModuleContext::from_env`].
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ContextError> {
        let module_id = required(&lookup, "MT_MODULE_ID")?;
        let generation = {
            let raw = required(&lookup, "MT_GEN")?;
            raw.parse::<u64>()
                .map_err(|_| ContextError::InvalidGeneration { found: raw.clone() })?
        };
        let internal_token = InternalToken::parse(&required(&lookup, "MT_INTERNAL_TOKEN")?)
            .map_err(ContextError::InvalidToken)?;
        Ok(Self {
            module_id,
            generation,
            socket: path(&lookup, "MT_SOCKET")?,
            host_socket: path(&lookup, "MT_HOST_SOCKET")?,
            storaged_socket: path(&lookup, "MT_STORAGED_SOCKET")?,
            internal_token,
            data_dir: path(&lookup, "MT_DATA_DIR")?,
            media_root: path(&lookup, "MT_MEDIA_ROOT")?,
            db_path: path(&lookup, "MT_DB_PATH")?,
            runtime_db_path: path(&lookup, "MT_RUNTIME_DB_PATH")?,
            log_format: LogFormat::parse(lookup("MT_LOG_FORMAT").as_deref()),
            internal_timeout: None,
        })
    }

    /// Builds a context for tests and for the in-process runner, bypassing the
    /// environment entirely.
    #[must_use]
    pub fn new(
        module_id: impl Into<String>,
        generation: u64,
        internal_token: InternalToken,
    ) -> Self {
        Self {
            module_id: module_id.into(),
            generation,
            socket: None,
            host_socket: None,
            storaged_socket: None,
            internal_token,
            data_dir: None,
            media_root: None,
            db_path: None,
            runtime_db_path: None,
            log_format: LogFormat::Text,
            internal_timeout: None,
        }
    }

    /// Sets `MT_SOCKET`.
    #[must_use]
    pub fn with_socket(mut self, socket: impl Into<PathBuf>) -> Self {
        self.socket = Some(socket.into());
        self
    }

    /// Sets `MT_HOST_SOCKET`, which the config watcher needs.
    #[must_use]
    pub fn with_host_socket(mut self, socket: impl Into<PathBuf>) -> Self {
        self.host_socket = Some(socket.into());
        self
    }

    /// 设置 storaged 的 socket。
    #[must_use]
    pub fn with_storaged_socket(mut self, socket: impl Into<PathBuf>) -> Self {
        self.storaged_socket = Some(socket.into());
        self
    }

    /// Sets `MT_LOG_FORMAT`.
    #[must_use]
    pub fn with_log_format(mut self, format: LogFormat) -> Self {
        self.log_format = format;
        self
    }

    /// Sets the host API timeout.
    #[must_use]
    pub fn with_internal_timeout(mut self, timeout: Duration) -> Self {
        self.internal_timeout = Some(timeout);
        self
    }

    /// Sets the four path variables in one call.
    #[must_use]
    pub fn with_paths(mut self, paths: ModulePaths) -> Self {
        self.data_dir = paths.data_dir;
        self.media_root = paths.media_root;
        self.db_path = paths.db_path;
        self.runtime_db_path = paths.runtime_db_path;
        self
    }

    /// `<module-id>@<gen>` — the `source` field of an event and the `caller` field
    /// of a log line (03 §5).
    #[must_use]
    pub fn identity(&self) -> String {
        format!("{}@{}", self.module_id, self.generation)
    }

    /// The socket path, as a `&Path`.
    ///
    /// # Errors
    ///
    /// [`ContextError::Missing`] `MT_SOCKET` when the host did not provide one and
    /// the caller asked for the standalone runner.
    pub fn socket_path(&self) -> Result<&Path, ContextError> {
        self.socket.as_deref().ok_or(ContextError::Missing {
            variable: "MT_SOCKET",
        })
    }
}

/// The four path variables, grouped so `with_paths` reads as one call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModulePaths {
    /// `MT_DATA_DIR`.
    pub data_dir: Option<PathBuf>,
    /// `MT_MEDIA_ROOT`.
    pub media_root: Option<PathBuf>,
    /// `MT_DB_PATH`.
    pub db_path: Option<PathBuf>,
    /// `MT_RUNTIME_DB_PATH`.
    pub runtime_db_path: Option<PathBuf>,
}

fn required(
    lookup: &impl Fn(&str) -> Option<String>,
    variable: &'static str,
) -> Result<String, ContextError> {
    match lookup(variable) {
        Some(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(ContextError::Missing { variable }),
    }
}

/// Reads an optional path variable and requires it to be absolute.
///
/// Absolute-only is not pedantry: a relative path is resolved against the working
/// directory, which the container entrypoint changes (05 §6), so a relative
/// `MT_SOCKET` would silently put the socket somewhere the gateway does not look.
fn path(
    lookup: &impl Fn(&str) -> Option<String>,
    variable: &'static str,
) -> Result<Option<PathBuf>, ContextError> {
    let Some(value) = lookup(variable) else {
        return Ok(None);
    };
    if value.trim().is_empty() {
        return Ok(None);
    }
    let candidate = PathBuf::from(&value);
    if !candidate.is_absolute() {
        return Err(ContextError::RelativePath {
            variable,
            found: value,
        });
    }
    Ok(Some(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn lookup_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |variable| map.get(variable).cloned()
    }

    fn full_environment() -> Vec<(&'static str, String)> {
        vec![
            ("MT_MODULE_ID", "catalog".to_string()),
            ("MT_GEN", "7".to_string()),
            ("MT_TOKEN_PLACEHOLDER", String::new()),
            ("MT_SOCKET", "/run/mediatree/catalog/7.sock".to_string()),
            ("MT_HOST_SOCKET", "/run/mediatree/host.sock".to_string()),
            ("MT_INTERNAL_TOKEN", TOKEN.to_string()),
            ("MT_DATA_DIR", "/app/data".to_string()),
            ("MT_MEDIA_ROOT", "/media".to_string()),
            ("MT_DB_PATH", "/app/data/browser.db".to_string()),
            ("MT_RUNTIME_DB_PATH", "/app/data/runtime.db".to_string()),
            ("MT_LOG_FORMAT", "json".to_string()),
        ]
    }

    #[test]
    fn parses_a_full_environment() {
        let pairs = full_environment();
        let borrowed: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .filter(|(key, _)| *key != "MT_TOKEN_PLACEHOLDER")
            .collect();
        let context = ModuleContext::from_lookup(lookup_from(&borrowed)).expect("valid");
        assert_eq!(context.module_id, "catalog");
        assert_eq!(context.generation, 7);
        assert_eq!(context.identity(), "catalog@7");
        assert_eq!(
            context.socket.as_deref(),
            Some(Path::new("/run/mediatree/catalog/7.sock"))
        );
        assert_eq!(
            context.host_socket.as_deref(),
            Some(Path::new("/run/mediatree/host.sock"))
        );
        assert_eq!(context.internal_token.expose(), TOKEN);
        assert_eq!(context.data_dir.as_deref(), Some(Path::new("/app/data")));
        assert_eq!(context.media_root.as_deref(), Some(Path::new("/media")));
        assert_eq!(
            context.db_path.as_deref(),
            Some(Path::new("/app/data/browser.db"))
        );
        assert_eq!(
            context.runtime_db_path.as_deref(),
            Some(Path::new("/app/data/runtime.db"))
        );
        assert_eq!(context.log_format, LogFormat::Json);
        assert_eq!(
            context.socket_path().expect("present"),
            Path::new("/run/mediatree/catalog/7.sock")
        );
    }

    #[test]
    fn only_three_variables_are_mandatory() {
        let pairs = lookup_from(&[
            ("MT_MODULE_ID", "catalog"),
            ("MT_GEN", "1"),
            ("MT_INTERNAL_TOKEN", TOKEN),
        ]);
        let context = ModuleContext::from_lookup(pairs).expect("the paths are optional");
        assert_eq!(context.socket, None);
        assert_eq!(context.log_format, LogFormat::Text);
        assert_eq!(
            context.socket_path(),
            Err(ContextError::Missing {
                variable: "MT_SOCKET"
            })
        );
    }

    #[test]
    fn missing_and_empty_required_variables_are_rejected_by_name() {
        for variable in ["MT_MODULE_ID", "MT_GEN", "MT_INTERNAL_TOKEN"] {
            let pairs: Vec<(&str, &str)> = [
                ("MT_MODULE_ID", "catalog"),
                ("MT_GEN", "1"),
                ("MT_INTERNAL_TOKEN", TOKEN),
            ]
            .into_iter()
            .filter(|(key, _)| *key != variable)
            .collect();
            assert_eq!(
                ModuleContext::from_lookup(lookup_from(&pairs)).err(),
                Some(ContextError::Missing { variable }),
                "{variable} must be required"
            );
        }
        // Whitespace counts as missing: an empty token would authenticate everyone.
        assert_eq!(
            ModuleContext::from_lookup(lookup_from(&[
                ("MT_MODULE_ID", "catalog"),
                ("MT_GEN", "1"),
                ("MT_INTERNAL_TOKEN", "   "),
            ]))
            .err(),
            Some(ContextError::Missing {
                variable: "MT_INTERNAL_TOKEN"
            })
        );
    }

    #[test]
    fn a_malformed_generation_or_token_is_rejected() {
        let context = ModuleContext::from_lookup(lookup_from(&[
            ("MT_MODULE_ID", "catalog"),
            ("MT_GEN", "seven"),
            ("MT_INTERNAL_TOKEN", TOKEN),
        ]));
        assert_eq!(
            context.err(),
            Some(ContextError::InvalidGeneration {
                found: "seven".to_string()
            })
        );
        let context = ModuleContext::from_lookup(lookup_from(&[
            ("MT_MODULE_ID", "catalog"),
            ("MT_GEN", "-1"),
            ("MT_INTERNAL_TOKEN", TOKEN),
        ]));
        assert!(matches!(
            context,
            Err(ContextError::InvalidGeneration { .. })
        ));

        let context = ModuleContext::from_lookup(lookup_from(&[
            ("MT_MODULE_ID", "catalog"),
            ("MT_GEN", "1"),
            ("MT_INTERNAL_TOKEN", "short"),
        ]));
        assert!(matches!(
            context,
            Err(ContextError::InvalidToken(TokenError::BadLength { .. }))
        ));
    }

    #[test]
    fn relative_paths_are_rejected() {
        let context = ModuleContext::from_lookup(lookup_from(&[
            ("MT_MODULE_ID", "catalog"),
            ("MT_GEN", "1"),
            ("MT_INTERNAL_TOKEN", TOKEN),
            ("MT_SOCKET", "run/mediatree/1.sock"),
        ]));
        assert_eq!(
            context.err(),
            Some(ContextError::RelativePath {
                variable: "MT_SOCKET",
                found: "run/mediatree/1.sock".to_string()
            })
        );
    }

    #[test]
    fn log_format_parsing_is_lenient_but_explicit() {
        assert_eq!(LogFormat::parse(Some("json")), LogFormat::Json);
        assert_eq!(LogFormat::parse(Some("JSON")), LogFormat::Json);
        assert_eq!(LogFormat::parse(Some(" json ")), LogFormat::Json);
        assert_eq!(LogFormat::parse(Some("text")), LogFormat::Text);
        assert_eq!(LogFormat::parse(Some("")), LogFormat::Text);
        assert_eq!(LogFormat::parse(None), LogFormat::Text);
        assert_eq!(LogFormat::default(), LogFormat::Text);
        assert_eq!(LogFormat::Json.to_string(), "json");
    }

    #[test]
    fn builders_fill_in_what_the_host_would_have_set() {
        let token = InternalToken::parse(TOKEN).expect("valid");
        let context = ModuleContext::new("catalog", 3, token)
            .with_socket("/tmp/x.sock")
            .with_host_socket("/tmp/host.sock")
            .with_log_format(LogFormat::Json)
            .with_paths(ModulePaths {
                data_dir: Some(PathBuf::from("/app/data")),
                ..ModulePaths::default()
            });
        assert_eq!(context.identity(), "catalog@3");
        assert_eq!(context.socket.as_deref(), Some(Path::new("/tmp/x.sock")));
        assert_eq!(
            context.host_socket.as_deref(),
            Some(Path::new("/tmp/host.sock"))
        );
        assert_eq!(context.log_format, LogFormat::Json);
        assert_eq!(context.data_dir.as_deref(), Some(Path::new("/app/data")));
        assert_eq!(context.media_root, None);
    }

    #[test]
    fn debug_never_prints_the_token() {
        let pairs = lookup_from(&[
            ("MT_MODULE_ID", "catalog"),
            ("MT_GEN", "1"),
            ("MT_INTERNAL_TOKEN", TOKEN),
        ]);
        let context = ModuleContext::from_lookup(pairs).expect("valid");
        let text = format!("{context:?}");
        assert!(
            !text.contains(TOKEN),
            "ModuleContext Debug leaked the token: {text}"
        );
        assert!(text.contains("redacted"), "{text}");
    }
}
