use std::path::Path;

use mt_fs::{read_capped, Root};
use mt_net::{Hosts, Policy, Source, MAX_BODY};
use serde::Deserialize;
use std::time::Duration;

const MAX_MANIFEST: usize = 1024 * 1024;
const MAX_COMPONENT: usize = 64 * 1024 * 1024;

/// The policy one plugin runs under, read from its `plugin.json`.
///
/// Limits a manifest leaves out take the defaults of `02-architecture.md` §7; larger
/// requests are cut to the ceilings in [`Manifest::clamp`].
#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    #[serde(default = "schema")]
    pub schema: u32,
    pub id: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    /// The component, relative to the manifest.
    pub entry: String,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub config_keys: Vec<String>,
    #[serde(default)]
    pub cache: CachePolicy,
    #[serde(default)]
    pub net: NetPolicy,
    #[serde(default)]
    pub resources: ResourcePolicy,
}

fn schema() -> u32 {
    1
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Permissions {
    pub net: Vec<String>,
    /// Config keys holding a web address whose host is allowed too. Built-in plugins only.
    pub net_from_config: Vec<String>,
    pub fs: Vec<serde_json::Value>,
    pub exec: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct CachePolicy {
    pub max_ttl_secs: u64,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            max_ttl_secs: 7 * 24 * 60 * 60,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct NetPolicy {
    pub min_interval_ms: u64,
    pub timeout_ms: u64,
    pub max_response_bytes: u64,
    pub max_redirects: u32,
}

impl Default for NetPolicy {
    fn default() -> Self {
        Self {
            min_interval_ms: 0,
            timeout_ms: 60_000,
            max_response_bytes: MAX_BODY,
            max_redirects: 5,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ResourcePolicy {
    pub memory_bytes: u64,
    pub call_timeout_ms: u64,
    pub max_concurrency: u32,
}

impl Default for ResourcePolicy {
    fn default() -> Self {
        Self {
            memory_bytes: 64 * 1024 * 1024,
            call_timeout_ms: 30_000,
            max_concurrency: 4,
        }
    }
}

/// Why a manifest was refused; shown to the user in the plugin manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    Read(String),
    Json(String),
    Schema(u32),
    Id(String),
    Entry(String),
    Kind(String),
    FsOrExec,
    NetHost(String),
    NetFromConfig(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(reason) => write!(f, "无法读取插件文件：{reason}"),
            Self::Json(reason) => write!(f, "插件清单不是合法 JSON：{reason}"),
            Self::Schema(found) => write!(f, "插件清单 schema={found}，本宿主只支持 schema=1"),
            Self::Id(id) => write!(f, "插件 id `{id}` 无效"),
            Self::Entry(entry) => write!(f, "插件入口 `{entry}` 不在插件目录内，拒绝加载"),
            Self::Kind(kind) => write!(
                f,
                "插件类型 `{kind}` 不是 wasm-plugin，需要迁移到 Wasm 插件"
            ),
            Self::FsOrExec => {
                f.write_str("Wasm 插件不支持 permissions.fs / permissions.exec，请从清单中移除")
            }
            Self::NetHost(host) => write!(
                f,
                "permissions.net 中的主机 `{host}` 无效，请写具体网站的域名，例如 api.example.com"
            ),
            Self::NetFromConfig(key) => write!(
                f,
                "permissions.net_from_config 中的 `{key}` 没有写进 config_keys"
            ),
        }
    }
}

impl std::error::Error for ManifestError {}

impl Manifest {
    /// Parses and checks a manifest, cutting its limits to the host's ceilings.
    ///
    /// # Errors
    ///
    /// When the manifest is malformed or asks for something a Wasm plugin cannot have.
    pub fn from_json(text: &[u8]) -> Result<Self, ManifestError> {
        let mut manifest: Self =
            serde_json::from_slice(text).map_err(|error| ManifestError::Json(error.to_string()))?;
        manifest.validate()?;
        manifest.clamp();
        Ok(manifest)
    }

    /// Reads a manifest and the component it names, both confined to the manifest's
    /// directory. `component` replaces the named file, for development.
    ///
    /// # Errors
    ///
    /// When either file cannot be read, or the manifest is refused.
    pub fn open(path: &Path, component: Option<&Path>) -> Result<(Self, Vec<u8>), ManifestError> {
        let read = |path: &Path, limit| {
            let failed =
                |error: String| ManifestError::Read(format!("{}：{error}", path.display()));
            let directory = path.parent().unwrap_or(Path::new("."));
            let root = Root::new(directory).map_err(|error| failed(error.to_string()))?;
            let name = path.file_name().unwrap_or_default();
            let file = root
                .resolve_path(&root.as_path().join(name))
                .map_err(|error| failed(error.to_string()))?;
            read_capped(&file, limit).map_err(|error| failed(error.to_string()))
        };
        let manifest = Self::from_json(&read(path, MAX_MANIFEST)?)?;
        if let Some(component) = component {
            return Ok((manifest, read(component, MAX_COMPONENT)?));
        }
        let entry = || ManifestError::Entry(manifest.entry.clone());
        let wasm = Root::new(path.parent().unwrap_or(Path::new(".")))
            .and_then(|root| root.resolve_existing(&manifest.entry))
            .map_err(|_| entry())
            .and_then(|file| {
                read_capped(&file, MAX_COMPONENT)
                    .map_err(|error| ManifestError::Read(format!("{}：{error}", manifest.entry)))
            })?;
        Ok((manifest, wasm))
    }

    fn validate(&self) -> Result<(), ManifestError> {
        if self.schema != 1 {
            return Err(ManifestError::Schema(self.schema));
        }
        check_id(&self.id)?;
        if self
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "wasm-plugin")
        {
            return Err(ManifestError::Kind(self.kind.clone().unwrap_or_default()));
        }
        if !self.permissions.fs.is_empty() || !self.permissions.exec.is_empty() {
            return Err(ManifestError::FsOrExec);
        }
        for host in &self.permissions.net {
            Hosts::new([host]).map_err(|_| ManifestError::NetHost(host.clone()))?;
        }
        for key in &self.permissions.net_from_config {
            if !self.config_keys.contains(key) {
                return Err(ManifestError::NetFromConfig(key.clone()));
            }
        }
        Ok(())
    }

    /// The most any manifest gets, however large the numbers it states.
    fn clamp(&mut self) {
        let Self { net, resources, .. } = self;
        net.min_interval_ms = net.min_interval_ms.min(60_000);
        net.timeout_ms = net.timeout_ms.clamp(1, 60_000);
        net.max_response_bytes = net.max_response_bytes.min(MAX_BODY);
        net.max_redirects = net.max_redirects.min(20);
        resources.memory_bytes = resources.memory_bytes.min(256 * 1024 * 1024);
        resources.call_timeout_ms = resources.call_timeout_ms.clamp(1, 120_000);
        resources.max_concurrency = resources.max_concurrency.clamp(1, 16);
        self.cache.max_ttl_secs = self.cache.max_ttl_secs.min(30 * 24 * 60 * 60);
    }

    /// Replaces the id with the one the host installed the plugin under.
    ///
    /// # Errors
    ///
    /// When `id` cannot name a directory.
    pub fn set_id(&mut self, id: String) -> Result<(), ManifestError> {
        check_id(&id)?;
        self.id = id;
        Ok(())
    }

    pub(crate) fn policy(&self, source: Source, hosts: Hosts) -> Policy {
        Policy {
            source,
            hosts,
            min_interval: Duration::from_millis(self.net.min_interval_ms),
            timeout: Duration::from_millis(self.net.timeout_ms),
            max_body: self.net.max_response_bytes,
            max_redirects: self.net.max_redirects,
        }
    }
}

/// The id names the plugin's cache directory.
fn check_id(id: &str) -> Result<(), ManifestError> {
    let valid = id.len() <= 64
        && id.starts_with(|first: char| first.is_ascii_lowercase())
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte)
        });
    if valid {
        Ok(())
    } else {
        Err(ManifestError::Id(id.to_string()))
    }
}
