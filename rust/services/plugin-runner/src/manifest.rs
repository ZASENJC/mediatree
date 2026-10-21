//! Plugin manifest: the policy the host enforces for one plugin.
//!
//! Shape follows `03-contracts.md` section 2 (`ModuleManifest`) for the fields a
//! Wasm plugin actually needs. The contract-owner crate (`contracts`) owns the
//! full manifest type; until a `wasm-plugin` variant exists there, this module
//! carries the subset and the loader that the runner reads at startup. Anything
//! the host *enforces* is deliberately a field here rather than a constant, so a
//! per-plugin relaxation (still reviewed) needs no code change.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

/// Default Wasm linear-memory ceiling per store (02-architecture.md section 7).
pub const DEFAULT_MEMORY_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
/// Default wall-clock/fuel budget for one exported call (02 section 7).
pub const DEFAULT_CALL_DEADLINE: Duration = Duration::from_secs(30);
/// Default concurrent calls per plugin process (02 section 7).
pub const DEFAULT_MAX_CONCURRENCY: u32 = 4;
/// Default response-body ceiling for one `http-fetch` (02 section 7).
pub const DEFAULT_MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
/// Default cache TTL when the manifest does not cap it.
pub const DEFAULT_MAX_CACHE_TTL_SECS: u64 = 168 * 60 * 60;

/// Parsed `plugin.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    /// Manifest schema version; only `1` is understood.
    #[serde(default = "default_schema")]
    pub schema: u32,
    /// Stable plugin id, e.g. `tmdb`. Also the single-flight namespace.
    pub id: String,
    /// Always `wasm-plugin` for the entry point this host runs.
    #[serde(default)]
    pub kind: Option<String>,
    /// Application package version (ADR-009: a module/plugin has no version of
    /// its own).
    #[serde(default)]
    pub version: Option<String>,
    /// Path to the component, relative to the manifest's directory.
    pub entry: String,
    #[serde(default)]
    pub permissions: Permissions,
    /// Config keys this plugin may read through `config-get`.
    #[serde(default)]
    pub config_keys: Vec<String>,
    #[serde(default)]
    pub cache: CachePolicy,
    #[serde(default)]
    pub net: NetPolicy,
    #[serde(default)]
    pub resources: ResourcePolicy,
}

fn default_schema() -> u32 {
    1
}

/// Capability grants. `fs` / `exec` are recorded for audit only: a Wasm plugin
/// has no filesystem or process import at all (ADR-008), so they can only ever
/// be empty in a manifest the host accepts.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub net: Vec<String>,
    #[serde(default)]
    pub fs: Vec<String>,
    #[serde(default)]
    pub exec: Vec<String>,
}

/// Cache limits enforced by the host (`cache-put`).
#[derive(Debug, Clone, Deserialize)]
pub struct CachePolicy {
    /// Upper bound for a caller-supplied TTL. B4: TMDB / Bangumi 168 h,
    /// Javdatabase 24 h.
    #[serde(default = "default_max_cache_ttl_secs")]
    pub max_ttl_secs: u64,
}

fn default_max_cache_ttl_secs() -> u64 {
    DEFAULT_MAX_CACHE_TTL_SECS
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            max_ttl_secs: default_max_cache_ttl_secs(),
        }
    }
}

/// Host-side network policy for one plugin.
#[derive(Debug, Clone, Deserialize)]
pub struct NetPolicy {
    /// Minimum spacing between two outbound requests from this plugin.
    ///
    /// B5 Q1: Javdatabase's 3 s is "start-to-start", measured from the moment a
    /// request is *initiated*, enforced by one lock plus one monotonic
    /// timestamp. It is an internal policy value, not a user setting, and the
    /// plugin must not sleep itself — the host does the waiting.
    #[serde(default)]
    pub min_interval_ms: u64,
    /// Per-request timeout ceiling; a plugin cannot ask for more.
    #[serde(default = "default_request_timeout_ms")]
    pub timeout_ms: u64,
    /// Response body ceiling for one request.
    #[serde(default = "default_max_response_bytes")]
    pub max_response_bytes: u64,
    /// Maximum redirect hops the host will follow.
    #[serde(default = "default_max_redirects")]
    pub max_redirects: u32,
}

fn default_request_timeout_ms() -> u64 {
    30_000
}

fn default_max_response_bytes() -> u64 {
    DEFAULT_MAX_RESPONSE_BYTES
}

fn default_max_redirects() -> u32 {
    5
}

impl Default for NetPolicy {
    fn default() -> Self {
        Self {
            min_interval_ms: 0,
            timeout_ms: default_request_timeout_ms(),
            max_response_bytes: default_max_response_bytes(),
            max_redirects: default_max_redirects(),
        }
    }
}

/// Resource ceilings. Every field falls back to the 02 section 7 default.
#[derive(Debug, Clone, Deserialize)]
pub struct ResourcePolicy {
    #[serde(default = "default_memory_bytes")]
    pub memory_bytes: u64,
    #[serde(default = "default_call_timeout_ms")]
    pub call_timeout_ms: u64,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: u32,
}

fn default_memory_bytes() -> u64 {
    DEFAULT_MEMORY_LIMIT_BYTES
}

fn default_call_timeout_ms() -> u64 {
    DEFAULT_CALL_DEADLINE.as_millis() as u64
}

fn default_max_concurrency() -> u32 {
    DEFAULT_MAX_CONCURRENCY
}

impl Default for ResourcePolicy {
    fn default() -> Self {
        Self {
            memory_bytes: default_memory_bytes(),
            call_timeout_ms: default_call_timeout_ms(),
            max_concurrency: default_max_concurrency(),
        }
    }
}

/// Why a manifest was rejected. The messages are user-facing (Chinese), because
/// they surface in the plugin-management UI (ADR-012 / 06 section 3 rule 9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    Io(String),
    Json(String),
    UnsupportedSchema(u32),
    MissingId,
    MissingEntry,
    EscapingEntry(String),
    NonWasmPlugin(String),
    DeclaredFsOrExec,
    EmptyNetHost(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(f, "无法读取插件清单：{message}"),
            Self::Json(message) => write!(f, "插件清单不是合法 JSON：{message}"),
            Self::UnsupportedSchema(found) => {
                write!(f, "插件清单 schema={found}，本宿主只支持 schema=1")
            }
            Self::MissingId => write!(f, "插件清单缺少 id"),
            Self::MissingEntry => write!(f, "插件清单缺少 entry"),
            Self::EscapingEntry(entry) => {
                write!(f, "插件入口 `{entry}` 指向清单目录之外，拒绝加载")
            }
            Self::NonWasmPlugin(kind) => {
                write!(
                    f,
                    "插件类型 `{kind}` 不是 wasm-plugin，需要迁移到 Wasm 插件（DIFF-014）"
                )
            }
            Self::DeclaredFsOrExec => write!(
                f,
                "Wasm 插件不支持 permissions.fs / permissions.exec，请从清单中移除"
            ),
            Self::EmptyNetHost(host) => write!(f, "permissions.net 中的主机 `{host}` 无效"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl Manifest {
    /// Parse from JSON text. Validation happens in [`Manifest::validate`].
    pub fn from_json(text: &str) -> Result<Self, ManifestError> {
        serde_json::from_str(text).map_err(|error| ManifestError::Json(error.to_string()))
    }

    /// Read `plugin.json` from disk and validate it.
    pub fn load(path: &Path) -> Result<Self, ManifestError> {
        let text =
            std::fs::read_to_string(path).map_err(|error| ManifestError::Io(error.to_string()))?;
        let manifest = Self::from_json(&text)?;
        manifest.validate(path.parent())?;
        Ok(manifest)
    }

    /// Reject a manifest the host cannot honour. Everything checked here is a
    /// policy the host would otherwise have to trust the plugin for.
    pub fn validate(&self, base_dir: Option<&Path>) -> Result<(), ManifestError> {
        if self.schema != 1 {
            return Err(ManifestError::UnsupportedSchema(self.schema));
        }
        if self.id.trim().is_empty() {
            return Err(ManifestError::MissingId);
        }
        if self.entry.trim().is_empty() {
            return Err(ManifestError::MissingEntry);
        }
        if let Some(kind) = &self.kind {
            if kind != "wasm-plugin" {
                return Err(ManifestError::NonWasmPlugin(kind.clone()));
            }
        }
        // ADR-008: a plugin has no filesystem or process import, so a manifest
        // that asks for one is asking for something the host cannot grant. Fail
        // loudly instead of silently ignoring the grant.
        if !self.permissions.fs.is_empty() || !self.permissions.exec.is_empty() {
            return Err(ManifestError::DeclaredFsOrExec);
        }
        for host in &self.permissions.net {
            if normalize_host(host).is_none() {
                return Err(ManifestError::EmptyNetHost(host.clone()));
            }
        }
        // The entry must stay inside the plugin directory: `entry` is used to
        // open a file, so a `..` there would be a path-escape in the installer's
        // hands (06 section 6 rule 4).
        if self.entry.contains("..") || self.entry.starts_with('/') || self.entry.contains('\\') {
            return Err(ManifestError::EscapingEntry(self.entry.clone()));
        }
        if let Some(base) = base_dir {
            let resolved = base.join(&self.entry);
            if !resolved.starts_with(base) {
                return Err(ManifestError::EscapingEntry(self.entry.clone()));
            }
        }
        Ok(())
    }

    /// The allowlist as a set of normalized hosts.
    pub fn net_allowlist(&self) -> BTreeSet<String> {
        self.permissions
            .net
            .iter()
            .filter_map(|host| normalize_host(host))
            .collect()
    }

    /// Config keys the plugin may read, as a set.
    pub fn config_key_set(&self) -> BTreeSet<String> {
        self.config_keys.iter().cloned().collect()
    }
}

/// Normalize an allowlist entry to a lowercase host.
///
/// Accepts a bare host (`api.bgm.tv`), a host:port pair and a full URL
/// (`https://api.bgm.tv/`), because manifests are written by humans and a
/// scheme typo should not silently become "no hosts allowed".
pub fn normalize_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    // Strip userinfo if present (`user:pass@host`); we never authenticate via
    // URL for scraper APIs, but parsing it as part of the host would let
    // `evil.com@api.tmdb.org` pass as `api.tmdb.org`.
    let authority = match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    };
    let host = match authority.rsplit_once(':') {
        // Keep the port in the allowlist key: a plugin allowed for
        // `127.0.0.1:8080` must not reach `127.0.0.1:9090`.
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => {
            format!("{}:{}", host.trim().to_ascii_lowercase(), port)
        }
        _ => authority.trim().to_ascii_lowercase(),
    };
    if host.is_empty() {
        return None;
    }
    Some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(json: &str) -> Result<Manifest, ManifestError> {
        let manifest = Manifest::from_json(json)?;
        manifest.validate(None)?;
        Ok(manifest)
    }

    #[test]
    fn minimal_manifest_defaults_match_the_architecture_doc() {
        let manifest = manifest(r#"{"id":"demo","entry":"demo.wasm"}"#).expect("valid");
        assert_eq!(manifest.resources.memory_bytes, 64 * 1024 * 1024);
        assert_eq!(manifest.resources.call_timeout_ms, 30_000);
        assert_eq!(manifest.resources.max_concurrency, 4);
        assert_eq!(manifest.cache.max_ttl_secs, 168 * 60 * 60);
        assert_eq!(manifest.net.max_response_bytes, 8 * 1024 * 1024);
        assert_eq!(manifest.net.min_interval_ms, 0);
    }

    #[test]
    fn javdatabase_style_manifest_keeps_its_three_second_spacing() {
        let manifest = manifest(
            r#"{
                "id": "javdatabase",
                "entry": "javdatabase.wasm",
                "permissions": { "net": ["www.javdatabase.com"] },
                "cache": { "max_ttl_secs": 86400 },
                "net": { "min_interval_ms": 3000 }
            }"#,
        )
        .expect("valid");
        assert_eq!(manifest.net.min_interval_ms, 3000);
        assert_eq!(manifest.cache.max_ttl_secs, 86_400);
        assert!(manifest.net_allowlist().contains("www.javdatabase.com"));
    }

    #[test]
    fn manifest_rejects_a_non_wasm_plugin() {
        let error = manifest(r#"{"id":"legacy","kind":"python-plugin","entry":"plugin.py"}"#)
            .expect_err("rejected");
        assert!(matches!(error, ManifestError::NonWasmPlugin(_)));
        assert!(error.to_string().contains("需要迁移到 Wasm 插件"));
    }

    #[test]
    fn manifest_rejects_fs_and_exec_grants() {
        let error =
            manifest(r#"{"id":"demo","entry":"d.wasm","permissions":{"fs":["$MEDIA_ROOT"]}}"#)
                .expect_err("rejected");
        assert_eq!(error, ManifestError::DeclaredFsOrExec);
    }

    #[test]
    fn manifest_rejects_an_escaping_entry() {
        let error = manifest(r#"{"id":"demo","entry":"../evil.wasm"}"#).expect_err("rejected");
        assert!(matches!(error, ManifestError::EscapingEntry(_)));
    }

    #[test]
    fn host_normalization_accepts_urls_ports_and_rejects_userinfo_spoofs() {
        assert_eq!(normalize_host("api.bgm.tv").as_deref(), Some("api.bgm.tv"));
        assert_eq!(
            normalize_host("https://API.TMDB.org/3/search").as_deref(),
            Some("api.tmdb.org")
        );
        assert_eq!(
            normalize_host("127.0.0.1:8080").as_deref(),
            Some("127.0.0.1:8080")
        );
        // `evil.com@api.tmdb.org` must resolve to api.tmdb.org (the real host),
        // not to evil.com.
        assert_eq!(
            normalize_host("https://evil.com@api.tmdb.org/x").as_deref(),
            Some("api.tmdb.org")
        );
        assert_eq!(normalize_host("   "), None);
    }
}
