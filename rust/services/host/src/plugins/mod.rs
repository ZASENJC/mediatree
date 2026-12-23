//! Scraper plugins: which are installed, which are switched on, and their runner processes.
//!
//! The metadata module decides; the host carries it out and remembers the last decision
//! for the next start.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contracts::events::EventType;
use contracts::manifest::is_sensitive;
use contracts::ModuleManifest;
use mt_fs::{read_capped, Contained, Root};
use mt_proc::Pool;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map};
use tokio::sync::Mutex;

use crate::application::{subdirectories, Application};
use crate::capabilities::Registry;
use crate::events::EventLog;
use crate::http::lock;
use crate::lifecycle::Policy;
use crate::supervisor::{Command, ModuleSpec, Supervisor};
use crate::version::weight;

mod install;

/// The `host_facts` entry holding the last decision for every plugin.
const REMEMBERED: &str = "plugins";
/// `data/plugins/cache/` belongs to the runners.
const RESERVED: &str = "cache";
/// Below `data/plugins/`: where the metadata module unpacks uploads.
const STAGING: &str = ".staging";
/// Below a plugin's directory: the version being replaced.
const REPLACED: &str = ".replaced";
const MAX_DOCUMENT: usize = 1024 * 1024;
/// The configuration key every runner reads for itself.
const REQUEST_TIMEOUT: &str = "scraper_http_timeout";

/// Why a plugin command failed.
#[derive(Debug, PartialEq, Eq)]
pub enum PluginError {
    /// No such plugin, or not in that version.
    NotFound(String),
    /// Its files cannot be used.
    Invalid(String),
    /// The host could not carry it out.
    Failed(String),
}

/// One installed plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginStatus {
    /// The scraper name, as in `scraper.<name>@1`.
    pub name: String,
    /// The module id of its runner.
    pub module: String,
    /// Shipped with the application rather than installed by the user.
    pub builtin: bool,
    /// Whether it is switched on.
    pub enabled: bool,
    /// The version in use, or the one `enable` would use.
    pub version: String,
    /// Every installed version, newest first.
    pub versions: Vec<String>,
    /// The runner's lifecycle state; absent while switched off.
    pub state: Option<&'static str>,
    /// Why it does not run, when it should.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Choice {
    enabled: bool,
    /// The chosen version of a user-installed plugin.
    #[serde(default)]
    version: Option<String>,
}

type Choices = BTreeMap<String, Choice>;

/// The parts of `plugin.json` the host acts on; the runner enforces the rest.
#[derive(Deserialize)]
struct Document {
    id: String,
    kind: Option<String>,
    entry: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    config_keys: Vec<String>,
    #[serde(default)]
    permissions: Permissions,
}

#[derive(Default, Deserialize)]
struct Permissions {
    #[serde(default)]
    net: Vec<String>,
}

/// A plugin's files.
#[derive(Debug, Clone)]
struct Package {
    name: String,
    builtin: bool,
    /// Version and directory, newest first. A built-in one has a single entry.
    versions: Vec<(String, PathBuf)>,
}

/// The installed plugins and their runner processes.
#[derive(Debug)]
pub struct Plugins {
    application: Application,
    installed: PathBuf,
    /// Whether built-in plugins run until told otherwise.
    builtin_by_default: bool,
    supervisor: Supervisor,
    registry: Arc<std::sync::Mutex<Registry>>,
    events: EventLog,
    /// Where covers may come from besides the fixed sites. Apart from `choices`, because a
    /// starting runner asks for its configuration while the command that started it goes on.
    image_hosts: std::sync::Mutex<BTreeSet<String>>,
    /// Held for the whole of a command, so two never interleave.
    choices: Mutex<Choices>,
    /// Trial starts of uploaded plugins, one at a time.
    checks: Pool,
}

impl Plugins {
    /// Looks after the plugins of `application` and those in `data_dir`.
    #[must_use]
    pub fn new(
        application: Application,
        data_dir: &Path,
        builtin_by_default: bool,
        supervisor: Supervisor,
        registry: Arc<std::sync::Mutex<Registry>>,
        events: EventLog,
    ) -> Self {
        let remembered = lock(events.runtime()).fact(REMEMBERED).ok().flatten();
        let choices = remembered
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let plugins = Self {
            application,
            installed: data_dir.join("plugins"),
            builtin_by_default,
            supervisor,
            registry,
            events,
            image_hosts: std::sync::Mutex::default(),
            choices: Mutex::new(choices),
            checks: Pool::new(1),
        };
        plugins.clear_staging();
        plugins
    }

    /// Every installed plugin, by name.
    pub async fn list(&self) -> Vec<PluginStatus> {
        let choices = self.choices.lock().await;
        let mut plugins = Vec::new();
        for package in self.packages() {
            plugins.push(self.describe(&package, &choices).await);
        }
        plugins
    }

    /// Starts everything that is switched on. Returns the module ids and what went wrong.
    pub async fn start_enabled(&self) -> (Vec<String>, Vec<String>) {
        let choices = self.choices.lock().await;
        self.allow_image_hosts(&choices);
        let mut started = Vec::new();
        let mut problems = Vec::new();
        for package in self.packages() {
            let choice = self.choice(&package, &choices);
            if !choice.enabled {
                continue;
            }
            match self.resume(&package, choice.version.as_deref()).await {
                Ok(()) => started.push(module_id(&package.name)),
                Err(error) => problems.push(format!("插件 {}：{}", package.name, error.text())),
            }
        }
        (started, problems)
    }

    /// Switches a plugin on, in `version` or else the newest one.
    ///
    /// # Errors
    ///
    /// [`PluginError`]; the earlier state is kept.
    pub async fn enable(
        &self,
        name: &str,
        version: Option<&str>,
    ) -> Result<PluginStatus, PluginError> {
        let mut choices = self.choices.lock().await;
        let package = self.package(name)?;
        self.run(&package, version).await?;
        let version = package
            .version(version)
            .filter(|_| !package.builtin)
            .map(|(version, _)| version.clone());
        let choice = Choice {
            enabled: true,
            version,
        };
        choices.insert(name.to_string(), choice);
        self.remember(&choices)?;
        Ok(self.describe(&package, &choices).await)
    }

    /// Switches a plugin off and ends its process.
    ///
    /// # Errors
    ///
    /// [`PluginError`].
    pub async fn disable(&self, name: &str) -> Result<PluginStatus, PluginError> {
        let mut choices = self.choices.lock().await;
        let package = self.package(name)?;
        self.end(name).await;
        choices.insert(name.to_string(), Choice::default());
        self.remember(&choices)?;
        Ok(self.describe(&package, &choices).await)
    }

    /// Takes note of an installation, an update or a removal. An enabled plugin restarts
    /// with the new files; one that is gone is stopped and forgotten (`None`).
    ///
    /// # Errors
    ///
    /// [`PluginError`].
    pub async fn refresh(
        &self,
        name: &str,
        version: Option<&str>,
    ) -> Result<Option<PluginStatus>, PluginError> {
        let mut choices = self.choices.lock().await;
        let Ok(package) = self.package(name) else {
            self.end(name).await;
            choices.remove(name);
            self.remember(&choices)?;
            return Ok(None);
        };
        let mut choice = self.choice(&package, &choices);
        if choice.enabled {
            self.end(name).await;
            if let Err(error) = self.run(&package, version).await {
                // Back to the version that worked, if it is still there.
                self.end(name).await;
                let _ = self.resume(&package, choice.version.as_deref()).await;
                return Err(error);
            }
            choice.version = package
                .version(version)
                .filter(|_| !package.builtin)
                .map(|(version, _)| version.clone());
            choices.insert(name.to_string(), choice);
            self.remember(&choices)?;
        }
        Ok(Some(self.describe(&package, &choices).await))
    }

    fn choice(&self, package: &Package, choices: &Choices) -> Choice {
        let default = || Choice {
            enabled: package.builtin && self.builtin_by_default,
            version: None,
        };
        let mut choice = choices.get(&package.name).cloned().unwrap_or_else(default);
        // A version that was removed from disk gives way to the newest one.
        choice.version = choice
            .version
            .filter(|version| package.version(Some(version)).is_some());
        choice
    }

    fn remember(&self, choices: &Choices) -> Result<(), PluginError> {
        self.allow_image_hosts(choices);
        let text = serde_json::to_string(choices).unwrap_or_default();
        lock(self.events.runtime())
            .set_fact(REMEMBERED, &text)
            .map_err(|error| PluginError::Failed(format!("无法保存插件状态：{error}")))
    }

    /// The sites that the uploaded plugins in use state in `permissions.net`.
    #[must_use]
    pub fn image_hosts(&self) -> BTreeSet<String> {
        lock(&self.image_hosts).clone()
    }

    fn allow_image_hosts(&self, choices: &Choices) {
        let packages = self.packages().into_iter();
        let hosts = packages.filter(|package| !package.builtin).map(|package| {
            let choice = self.choice(&package, choices);
            let chosen = package.version(choice.version.as_deref());
            let document = chosen
                .filter(|_| choice.enabled)
                .and_then(|(_, dir)| document(&package.name, dir).ok());
            document.map_or_else(Vec::new, |document| document.permissions.net)
        });
        let hosts: BTreeSet<String> = hosts.flatten().collect();
        let earlier = std::mem::replace(&mut *lock(&self.image_hosts), hosts.clone());
        if earlier != hosts {
            // Where this fails, saving the choice does too, and the user is told.
            let _ = self
                .events
                .publish_own(EventType::ConfigChanged, "", Map::new());
        }
    }

    /// Tells the supervisor about the plugin's runner. Returns the module id and whether a
    /// running one is out of date.
    async fn declare(
        &self,
        package: &Package,
        version: Option<&str>,
    ) -> Result<(String, bool), PluginError> {
        let spec = self.spec(package, version)?;
        let module = spec.id().to_string();
        {
            let mut registry = lock(&self.registry);
            if !registry.is_registered(&module) {
                registry
                    .register_manifest(&spec.manifest)
                    .map_err(|error| PluginError::Invalid(error.to_string()))?;
            }
        }
        let status = self.supervisor.status(&module).await;
        let running = status.is_some_and(|status| status.state.is_running());
        let current = self.supervisor.spec(&module).await;
        let outdated = running && current.is_some_and(|current| current.env != spec.env);
        self.supervisor.declare(spec).await;
        Ok((module, outdated))
    }

    async fn run(&self, package: &Package, version: Option<&str>) -> Result<(), PluginError> {
        let (module, outdated) = self.declare(package, version).await?;
        let command = if outdated {
            Command::Restart { module }
        } else {
            Command::Enable { module }
        };
        let started = self.supervisor.apply_command(command).await;
        started.map_err(|error| PluginError::Failed(error.to_string()))?;
        Ok(())
    }

    async fn resume(&self, package: &Package, version: Option<&str>) -> Result<(), PluginError> {
        let (module, _) = self.declare(package, version).await?;
        let resumed = self.supervisor.resume(&module).await;
        resumed.map_err(|error| PluginError::Failed(error.to_string()))
    }

    async fn end(&self, name: &str) {
        let module = module_id(name);
        self.supervisor.remove(&module).await;
        lock(&self.registry).unregister(&module);
    }

    async fn describe(&self, package: &Package, choices: &Choices) -> PluginStatus {
        let choice = self.choice(package, choices);
        let module = module_id(&package.name);
        let running = self.supervisor.status(&module).await;
        let chosen = package.version(choice.version.as_deref());
        PluginStatus {
            name: package.name.clone(),
            builtin: package.builtin,
            enabled: choice.enabled,
            version: chosen
                .map(|(version, _)| version.clone())
                .unwrap_or_default(),
            versions: package.versions.iter().map(|(v, _)| v.clone()).collect(),
            error: match &running {
                Some(status) => status.last_error.clone(),
                None if choice.enabled => self
                    .spec(package, choice.version.as_deref())
                    .err()
                    .map(|error| error.text().to_string()),
                None => None,
            },
            state: running.map(|status| status.state.as_str()),
            module,
        }
    }

    fn package(&self, name: &str) -> Result<Package, PluginError> {
        self.packages()
            .into_iter()
            .find(|package| package.name == name)
            .ok_or_else(|| PluginError::NotFound(format!("没有安装插件 {name}")))
    }

    /// Reads the directories. A built-in plugin hides an installed one of the same name.
    fn packages(&self) -> Vec<Package> {
        let builtin = self.application.plugins_dir();
        let names: BTreeSet<String> = subdirectories(&builtin)
            .into_iter()
            .chain(subdirectories(&self.installed))
            .filter(|name| is_plugin_name(name) && name != RESERVED)
            .collect();
        let mut packages = Vec::new();
        for name in names {
            let shipped = builtin.join(&name);
            let is_builtin = shipped.join("plugin.json").is_file();
            let versions = if is_builtin {
                let version = document(&name, &shipped).map(|found| found.version);
                vec![(version.unwrap_or_default(), shipped)]
            } else {
                let dir = self.installed.join(&name);
                let mut versions: Vec<(String, PathBuf)> = subdirectories(&dir)
                    .into_iter()
                    .map(|version| (version.clone(), dir.join(version)))
                    .filter(|(_, dir)| dir.join("plugin.json").is_file())
                    .collect();
                versions.sort_by_key(|(version, _)| std::cmp::Reverse(weight(version)));
                versions
            };
            if !versions.is_empty() {
                packages.push(Package {
                    name,
                    builtin: is_builtin,
                    versions,
                });
            }
        }
        packages
    }

    fn spec(&self, package: &Package, version: Option<&str>) -> Result<ModuleSpec, PluginError> {
        let name = &package.name;
        let invalid = |reason: String| PluginError::Invalid(format!("插件 {name} 无效：{reason}"));
        let (version, dir) = package.version(version).ok_or_else(|| {
            PluginError::NotFound(format!(
                "插件 {name} 没有安装版本 {}",
                version.unwrap_or("")
            ))
        })?;
        let mut document = document(name, dir).map_err(invalid)?;
        if !package.builtin {
            // It never gets a credential, even if it asks for one.
            document.config_keys.retain(|key| !is_sensitive(key));
        }
        if !document
            .config_keys
            .iter()
            .any(|key| key == REQUEST_TIMEOUT)
        {
            document.config_keys.push(REQUEST_TIMEOUT.to_string());
        }
        let wasm = program(dir, &document.entry).map_err(invalid)?;
        let manifest = runner_manifest(name, version, &document.config_keys).map_err(invalid)?;
        let runner = self.application.plugin_runner();
        let spec = ModuleSpec::new(manifest, runner, Policy::Supervised)
            .with_env("MT_PLUGIN_ID", name)
            .with_env(
                "MT_PLUGIN_MANIFEST",
                dir.join("plugin.json").to_string_lossy(),
            )
            .with_env("MT_PLUGIN_WASM", wasm.as_path().to_string_lossy());
        Ok(if package.builtin {
            spec.with_env("MT_PLUGIN_ORIGIN", "builtin")
        } else {
            spec
        })
    }
}

impl Package {
    /// The requested version. Without a request, or for a built-in plugin, the newest.
    fn version(&self, requested: Option<&str>) -> Option<&(String, PathBuf)> {
        match requested {
            Some(requested) if !self.builtin => self
                .versions
                .iter()
                .find(|(version, _)| version == requested),
            _ => self.versions.first(),
        }
    }
}

impl PluginError {
    /// The user-facing text.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::NotFound(text) | Self::Invalid(text) | Self::Failed(text) => text,
        }
    }
}

fn module_id(name: &str) -> String {
    format!("plugin-{name}")
}

/// What a capability name allows, which also keeps the name safe as a path segment.
fn is_plugin_name(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Reads and checks the `plugin.json` of the plugin `name`.
fn document(name: &str, dir: &Path) -> Result<Document, String> {
    let unreadable = |error: &dyn std::fmt::Display| format!("无法读取 plugin.json：{error}");
    let file = Root::new(dir)
        .and_then(|root| root.resolve_existing("plugin.json"))
        .map_err(|error| unreadable(&error))?;
    let bytes = read_capped(&file, MAX_DOCUMENT).map_err(|error| unreadable(&error))?;
    let document: Document =
        serde_json::from_slice(&bytes).map_err(|error| format!("plugin.json 格式不对：{error}"))?;
    if document.id != name {
        return Err(format!("清单里的 id 是 {}", document.id));
    }
    match document.kind.as_deref() {
        None | Some("wasm-plugin") => Ok(document),
        Some(kind) => Err(format!("不支持的类型 {kind}")),
    }
}

/// The component, which must not lie outside `dir`.
fn program(dir: &Path, entry: &str) -> Result<Contained, String> {
    Root::new(dir)
        .and_then(|root| root.resolve_existing(entry))
        .ok()
        .filter(|program| program.open().is_ok())
        .ok_or_else(|| format!("入口文件 {entry} 不存在，或不在插件目录里"))
}

/// The module manifest of the runner process that hosts one plugin.
fn runner_manifest(
    name: &str,
    version: &str,
    config_keys: &[String],
) -> Result<ModuleManifest, String> {
    let manifest = json!({
        "schema": 1, "id": module_id(name), "kind": "wasm-plugin", "version": version,
        "platform": ["linux-amd64", "linux-arm64", "darwin-amd64", "darwin-arm64"],
        "entry": "bin/mt-plugin-runner",
        "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
        "provides": [format!("scraper.{name}@1")],
        "requires": [{ "cap": "config.read@1" }],
        "routes": [],
        "events": { "publish": [], "subscribe": [] },
        "storage": { "read": {}, "commands": [] },
        "permissions": { "fs": [], "net": [], "exec": [] },
        "config_keys": config_keys, "state_version": 1,
        "resources": { "rss_soft_mb": 256 },
        // The plugin is compiled when it starts, which takes a slow machine a while. One that
        // cannot start exits at once.
        "health": { "ready_timeout_ms": 120000 },
        "drain": { "mode": "requests", "timeout_ms": 30000 },
        "hot_swap": "restart-only", "files": [],
    });
    ModuleManifest::from_json(&manifest.to_string()).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests;
