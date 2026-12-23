use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use contracts::manifest::is_sensitive;
use mt_net::{without_credentials, Client, Hosts, Source, Transport};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::time::{timeout_at, Instant};

use crate::budget::{Budget, Reservation};
use crate::cache::{Cache, Clock, Quota};
use crate::engine::{sandbox, Engine};
use crate::host::{Settings, Shared, State};
use crate::limits::Limits;
use crate::log::CallLog;
use crate::single_flight::SingleFlight;
use crate::{Manifest, PluginError, WIT_PACKAGE, WIT_WORLD};

/// The user's limit on each request, in seconds. The runner reads it for every plugin.
pub const TIMEOUT_KEY: &str = "scraper_http_timeout";

/// What a plugin process is given at startup.
#[derive(Debug)]
pub struct RunnerConfig {
    pub manifest: Manifest,
    pub wasm: Vec<u8>,
    /// From the host's installation record, never from the plugin itself.
    pub source: Source,
    /// Shared by the processes of all plugins: each caches in a directory of its own below it,
    /// and uploaded ones share their memory limit through it. `None` disables both.
    pub cache_dir: Option<PathBuf>,
    pub transport: Arc<dyn Transport>,
    pub clock: Arc<dyn Clock>,
}

/// The caller's situation, handed to the plugin with every call.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(default)]
pub struct ScrapeContext {
    pub scraper_name: String,
    /// Skips cache reads and request merging, not cache writes.
    pub bypass_cache: bool,
    pub library_root: String,
    pub media_type_hint: Option<String>,
}

impl Default for ScrapeContext {
    fn default() -> Self {
        Self {
            scraper_name: "unknown".to_string(),
            bypass_cache: false,
            library_root: String::new(),
            media_type_hint: None,
        }
    }
}

/// One call, in the shape the wire format uses.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Operation {
    Search {
        #[serde(default)]
        query: String,
        media_type: Option<String>,
        #[serde(default = "ten")]
        limit: u32,
    },
    Detail {
        #[serde(default)]
        source_id: String,
        media_type: Option<String>,
    },
    Resolve {
        input: ResolveInput,
    },
    Episodes {
        #[serde(default)]
        source_id: String,
        #[serde(default = "one")]
        season: i32,
    },
    Extras {
        #[serde(default)]
        kind: String,
        #[serde(default = "empty_object")]
        args_json: String,
    },
}

fn ten() -> u32 {
    10
}

fn one() -> i32 {
    1
}

fn empty_object() -> String {
    "{}".to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Deserialize)]
pub struct ResolveInput {
    #[serde(default)]
    pub mode: ResolveMode,
    pub search_name: String,
    pub clean_title: Option<String>,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub candidate_names: Vec<String>,
    pub movie_json: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResolveMode {
    Full,
    #[default]
    TitleSearch,
}

/// What the plugin is and the limits in force, for logs and the plugin manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Description {
    pub id: String,
    pub version: Option<String>,
    pub wit: &'static str,
    pub world: &'static str,
    pub builtin: bool,
    pub net_allowlist: Vec<String>,
    pub net_from_config: Vec<String>,
    pub min_interval_ms: u64,
    pub memory_limit_bytes: u64,
    pub call_timeout_ms: u64,
    pub max_concurrency: u32,
    pub max_cache_ttl_secs: u64,
    pub config_keys: Vec<String>,
}

/// Two calls are the same only if nothing the plugin can see differs.
type CallKey = (u64, ScrapeContext, Operation);

/// Hosts one plugin.
pub struct PluginRunner {
    manifest: Manifest,
    source: Source,
    engine: Arc<Engine>,
    shared: Arc<Shared>,
    settings: Mutex<Arc<Settings>>,
    slots: Arc<Semaphore>,
    /// Uploaded plugins only, so that they cannot hold up the built-in ones.
    budget: Option<Arc<Budget>>,
    calls: SingleFlight<CallKey, Result<Arc<RawValue>, PluginError>>,
}

impl std::fmt::Debug for PluginRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PluginRunner")
            .field(&self.describe())
            .finish()
    }
}

impl PluginRunner {
    /// Compiles the plugin and instantiates it once, so a plugin that cannot serve a call
    /// never reports ready.
    ///
    /// # Errors
    ///
    /// When the component does not fit this host or cannot start within its limits.
    pub async fn load(config: RunnerConfig) -> Result<Self, PluginError> {
        let manifest = config.manifest;
        if config.source != Source::Builtin && !manifest.permissions.net_from_config.is_empty() {
            return Err(PluginError::Manifest(
                "permissions.net_from_config 只供内置插件使用，拒绝加载".to_string(),
            ));
        }
        let hosts = Hosts::new(&manifest.permissions.net)
            .map_err(|error| PluginError::Manifest(error.to_string()))?;
        let budget = (config.source != Source::Builtin).then(|| {
            // No plugin id starts with a dot.
            let directory = config.cache_dir.as_ref().map(|root| root.join(".memory"));
            Arc::new(Budget::new(directory))
        });
        let cache = config
            .cache_dir
            .map(|root| {
                Cache::open(
                    &root.join(&manifest.id),
                    Quota::default(),
                    config.clock.now(),
                )
            })
            .transpose()
            .map_err(|error| PluginError::Load(format!("无法打开插件缓存：{error}")))?;
        let runner = Self {
            engine: Arc::new(Engine::compile(&config.wasm)?),
            shared: Arc::new(Shared {
                cache,
                max_ttl_secs: manifest.cache.max_ttl_secs,
                clock: config.clock,
            }),
            settings: Mutex::new(Arc::new(Settings {
                version: 0,
                config: BTreeMap::new(),
                timeout: request_timeout(None),
                client: Client::new(config.transport, manifest.policy(config.source, hosts)),
            })),
            slots: Arc::new(Semaphore::new(manifest.resources.max_concurrency as usize)),
            budget,
            calls: SingleFlight::new(),
            source: config.source,
            manifest,
        };
        let deadline = deadline(&runner.manifest);
        let _memory = reserve(runner.budget.as_deref(), &runner.manifest, deadline).await?;
        let (shared, settings) = (&runner.shared, runner.settings());
        let state = new_state(&runner.manifest, shared, settings, true, deadline);
        runner.engine.check(state).await?;
        Ok(runner)
    }

    /// [`Self::call_json`], parsed.
    ///
    /// # Errors
    ///
    /// As [`Self::call_json`].
    pub async fn call(
        &self,
        context: &ScrapeContext,
        operation: Operation,
    ) -> Result<Value, PluginError> {
        let json = self.call_json(context, operation).await?;
        serde_json::from_str(json.get())
            .map_err(|error| PluginError::Trapped(format!("无法转换插件返回值：{error}")))
    }

    /// Runs one call, merged with an identical one already running, and returns its answer
    /// as text: parsed, an answer can take many times the memory.
    ///
    /// Dropping the future stops the call unless another caller still waits for it.
    ///
    /// # Errors
    ///
    /// When the plugin reports an error, breaks a limit or traps.
    pub async fn call_json(
        &self,
        context: &ScrapeContext,
        operation: Operation,
    ) -> Result<Arc<RawValue>, PluginError> {
        let settings = self.settings();
        let key =
            (!context.bypass_cache).then(|| (settings.version, context.clone(), operation.clone()));
        let work = || {
            let (engine, shared) = (Arc::clone(&self.engine), Arc::clone(&self.shared));
            let (slots, manifest) = (Arc::clone(&self.slots), self.manifest.clone());
            let (budget, context) = (self.budget.clone(), context.clone());
            async move {
                let _slot = slots.acquire_owned().await;
                let deadline = deadline(&manifest);
                let _memory = reserve(budget.as_deref(), &manifest, deadline).await?;
                let bypass_cache = context.bypass_cache;
                let state = new_state(&manifest, &shared, settings, bypass_cache, deadline);
                let answer = engine.call(state, &context, operation).await?;
                Ok(Arc::from(answer))
            }
        };
        self.calls
            .run(key, work)
            .await
            .unwrap_or_else(|| Err(PluginError::Trapped("插件调用意外中断".to_string())))
    }

    /// Replaces the configuration, keeping only the keys this plugin may read. Calls already
    /// running keep the configuration they started with.
    pub fn set_config(&self, values: BTreeMap<String, String>) {
        let timeout = request_timeout(values.get(TIMEOUT_KEY));
        let config: BTreeMap<_, _> = values
            .into_iter()
            .filter(|(key, _)| self.manifest.config_keys.contains(key))
            // The user's own credentials belong to the plugins that ship with the application.
            .filter(|(key, _)| self.source == Source::Builtin || !is_sensitive(key))
            .map(|(key, value)| match without_credentials(&value) {
                Some(stripped) if self.source != Source::Builtin => (key, stripped),
                _ => (key, value),
            })
            .collect();
        let mut settings = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
        if settings.config == config && settings.timeout == timeout {
            return;
        }
        *settings = Arc::new(Settings {
            version: settings.version + 1,
            client: settings.client.with_hosts(self.hosts(&config)),
            config,
            timeout,
        });
    }

    /// The manifest's hosts and the ones the user configured.
    fn hosts(&self, config: &BTreeMap<String, String>) -> Hosts {
        let permissions = &self.manifest.permissions;
        let mut hosts = Hosts::new(&permissions.net).unwrap_or_default();
        for key in &permissions.net_from_config {
            let Some(address) = config.get(key) else {
                continue;
            };
            match hosts.clone().with_host_of(address) {
                Ok(extended) => hosts = extended,
                Err(_) => tracing::warn!(
                    plugin = %self.manifest.id,
                    "配置项 {key} 不是有效的 http 或 https 网址，已忽略"
                ),
            }
        }
        hosts
    }

    fn settings(&self) -> Arc<Settings> {
        Arc::clone(&self.settings.lock().unwrap_or_else(PoisonError::into_inner))
    }

    #[must_use]
    pub fn describe(&self) -> Description {
        let Manifest {
            net,
            resources,
            cache,
            ..
        } = &self.manifest;
        let mut net_allowlist = self.manifest.permissions.net.clone();
        net_allowlist.sort();
        Description {
            id: self.manifest.id.clone(),
            version: self.manifest.version.clone(),
            wit: WIT_PACKAGE,
            world: WIT_WORLD,
            builtin: self.source == Source::Builtin,
            net_allowlist,
            net_from_config: self.manifest.permissions.net_from_config.clone(),
            min_interval_ms: net.min_interval_ms,
            memory_limit_bytes: resources.memory_bytes,
            call_timeout_ms: resources.call_timeout_ms,
            max_concurrency: resources.max_concurrency,
            max_cache_ttl_secs: cache.max_ttl_secs,
            config_keys: self.manifest.config_keys.clone(),
        }
    }
}

/// 10 seconds unless set, and kept between 1 and 60: Python takes any number, but at 0 every
/// request fails, and beyond a minute a call runs out of time first.
fn request_timeout(setting: Option<&String>) -> Duration {
    let seconds = setting.and_then(|text| text.parse::<f64>().ok());
    let seconds = seconds.filter(|it| it.is_finite()).unwrap_or(10.0);
    Duration::from_secs_f64(seconds.clamp(1.0, 60.0))
}

fn deadline(manifest: &Manifest) -> Instant {
    Instant::now() + Duration::from_millis(manifest.resources.call_timeout_ms)
}

/// Waits for the memory an uploaded plugin's call may use.
async fn reserve(
    budget: Option<&Budget>,
    manifest: &Manifest,
    deadline: Instant,
) -> Result<Option<Reservation>, PluginError> {
    let Some(budget) = budget else {
        return Ok(None);
    };
    match timeout_at(deadline, budget.reserve(manifest.resources.memory_bytes)).await {
        Ok(Ok(reservation)) => Ok(Some(reservation)),
        Ok(Err(error)) => Err(PluginError::ResourceExhausted(format!(
            "无法登记插件占用的内存：{error}"
        ))),
        Err(_) => Err(PluginError::ResourceExhausted(
            "上传的插件占用内存过多，等待超过了时限，请稍后重试".to_string(),
        )),
    }
}

/// A fresh store's data.
fn new_state(
    manifest: &Manifest,
    shared: &Arc<Shared>,
    settings: Arc<Settings>,
    bypass_cache: bool,
    deadline: Instant,
) -> State {
    let (wasi, table) = sandbox();
    State {
        limits: Limits::new(usize::try_from(manifest.resources.memory_bytes).unwrap_or(usize::MAX)),
        wasi,
        table,
        shared: Arc::clone(shared),
        settings,
        bypass_cache,
        deadline,
        log: CallLog::new(manifest.id.clone()),
        failure: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DIFF-143
    #[test]
    fn the_timeout_of_a_request_stays_within_reason() {
        for (setting, expected) in [
            (None, 10.0),
            (Some("5"), 5.0),
            (Some("2.5"), 2.5),
            (Some("0"), 1.0),
            (Some("-3"), 1.0),
            (Some("600"), 60.0),
            (Some("soon"), 10.0),
            (Some("nan"), 10.0),
            (Some("inf"), 10.0),
        ] {
            let timeout = request_timeout(setting.map(str::to_owned).as_ref());
            assert_eq!(timeout, Duration::from_secs_f64(expected), "{setting:?}");
        }
    }
}
