//! The Wasmtime host: instantiates the component per call and enforces every
//! resource rule in `02-architecture.md` section 7.
//!
//! ## Why one store per call
//!
//! "memory 64 MiB, one call 30 s, 4 concurrent calls" are all *per-call*
//! budgets, and a fresh [`Store`] per call is what makes them enforceable:
//!
//! * `StoreLimits` is installed on the store, so the ceiling belongs to one call
//!   rather than to the process — four concurrent calls cannot pool their budget,
//!   and a trapped call cannot poison memory another call reuses.
//! * `set_fuel` / `set_epoch_deadline` are per store, so the 30 s budget starts
//!   when the call does.
//! * A trap (out of memory, out of fuel, epoch deadline) kills only that store.
//!
//! Compilation is *not* repeated: the [`Engine`] and [`Component`] are built once
//! per plugin process, so a call pays for an instantiation, not a compilation.
//!
//! ## Why the call path is synchronous
//!
//! The WIT exports are synchronous (`search: func(...)`, no `async`), so Wasmtime
//! needs a synchronous store to call them, and a synchronous store cannot `await`
//! inside a host import. The 30 s wall clock therefore uses Wasmtime's **epoch**
//! mechanism (a ticker thread bumps the engine epoch; each store gets a deadline
//! in ticks), and HTTP uses `reqwest`'s blocking client. Both limits stay hard: a
//! plugin that spins is interrupted at the next loop back-edge, and one that
//! allocates past 64 MiB traps.
//!
//! Calls run on `spawn_blocking`, which keeps a blocking call from stalling the
//! async runtime that enforces the concurrency limit.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::bindings::{self, guest_exports, host_imports, value_types};
use crate::cache::{self, CacheStore, CachedValue, Clock, SystemClock};
use crate::json;
use crate::manifest::{Manifest, ManifestError};
use crate::net::{self, HttpRequest, HttpResponse, NetPolicy, ReqwestTransport, Transport};
use crate::singleflight::SingleFlight;

/// How often the epoch ticker fires. 20 ticks per second gives a 50 ms
/// resolution on the 30 s deadline — far finer than a caller cares about and
/// cheap enough to leave running.
const EPOCH_TICK: Duration = Duration::from_millis(50);

/// Fuel granted per millisecond of the time budget (defence in depth).
///
/// Fuel counts instructions, not seconds, so it cannot express "30 s" on its own —
/// and it must never be the guard that fires for ordinary slow code, because that
/// would silently turn the 30 s wall-clock budget into a fraction of it. The epoch
/// deadline is the real limit; fuel is a backstop for a pathological guest whose
/// instruction stream would outrun the epoch check.
///
/// The multiplier is **calibrated against this guest, not guessed**: a tight
/// `loop { n += 1 }` burns ~1.4 × 10⁷ fuel per millisecond on the development
/// machine (measured: 5 × 10⁹ fuel exhausted in ~370 ms). 2 × 10⁸ fuel/ms is a
/// ~14× margin over that, so a bounded call never runs out before its deadline,
/// while a 30 s budget still fits comfortably in a `u64`
/// (30 000 × 2 × 10⁸ = 6 × 10¹²). `tests/resources.rs`
/// (`the_epoch_deadline_is_what_stops_a_runaway_call`) pins the property that
/// matters: the wall clock, not fuel, ends a runaway call.
const FUEL_PER_MILLISECOND: u64 = 200_000_000;

/// Why a call failed, in the categories the caller has to distinguish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginError {
    /// The manifest was rejected (bad JSON, non-wasm plugin, escaping entry).
    Manifest(String),
    /// The component could not be compiled, linked or instantiated.
    Load(String),
    /// Out of memory, out of fuel, or past the 30 s epoch deadline.
    ResourceExhausted(String),
    /// The guest returned `scrape-error`.
    Scrape { code: String, message: String },
    /// The guest trapped for another reason, or the host failed.
    Trapped(String),
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Manifest(message) | Self::Load(message) => f.write_str(message),
            Self::ResourceExhausted(message) => write!(f, "插件资源超限：{message}"),
            Self::Scrape { code, message } => write!(f, "插件返回错误 {code}：{message}"),
            Self::Trapped(message) => write!(f, "插件调用失败：{message}"),
        }
    }
}

impl std::error::Error for PluginError {}

impl From<ManifestError> for PluginError {
    fn from(error: ManifestError) -> Self {
        Self::Manifest(error.to_string())
    }
}

impl From<wasmtime::Error> for PluginError {
    fn from(error: wasmtime::Error) -> Self {
        Self::Trapped(error_chain(&error))
    }
}

/// Render a Wasmtime error **with its cause chain**.
///
/// `Display` alone gives only the outermost frame ("error while executing at wasm
/// backtrace: …"), which hides the reason a caller has to act on — a resource
/// limit, a missing import, a malformed component. Anyhow's alternate `Display`
/// joins the chain with `: `, which is what the classify step below matches on
/// and what the log line should carry.
fn error_chain(error: &wasmtime::Error) -> String {
    format!("{error:#}")
}

/// Shorthand for `map_err` call sites that hand a Wasmtime error to
/// [`PluginError::Trapped`].
fn trap(error: wasmtime::Error) -> PluginError {
    PluginError::Trapped(error_chain(&error))
}

/// Everything the caller configures before a plugin process starts.
pub struct RunnerConfig {
    pub manifest: Manifest,
    /// Compiled component bytes (a `.wasm` file's contents).
    pub wasm: Vec<u8>,
    /// Directory for the on-disk cache; `None` uses the in-memory store.
    pub cache_dir: Option<std::path::PathBuf>,
    /// Config values the plugin may read. Values whose key is not in the
    /// manifest's `config_keys` are dropped by [`PluginRunner::load`].
    pub config: BTreeMap<String, String>,
    /// Override the transport (tests use a scripted one).
    pub transport: Option<Arc<dyn Transport>>,
    /// Override the clock (tests move time to check TTL).
    pub clock: Option<Arc<dyn Clock>>,
    /// Override the cache store (tests inspect rows directly).
    pub cache_store: Option<Arc<dyn CacheStore>>,
}

impl std::fmt::Debug for RunnerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerConfig")
            .field("id", &self.manifest.id)
            .field("wasm_bytes", &self.wasm.len())
            .field("cache_dir", &self.cache_dir)
            .field("config_keys", &self.manifest.config_keys)
            .finish()
    }
}

/// What the runner exposes about itself, for the startup log and for
/// `/api/scraper-plugins` (E10c).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDescription {
    pub id: String,
    pub version: Option<String>,
    pub net_allowlist: Vec<String>,
    pub min_interval_ms: u64,
    pub memory_limit_bytes: u64,
    pub call_timeout_ms: u64,
    pub max_concurrency: u32,
    pub max_cache_ttl_secs: u64,
    pub config_keys: Vec<String>,
}

/// One per-call context, mirroring WIT `scrape-context`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrapeContext {
    pub scraper_name: String,
    /// `true` skips the cache **read** and the single-flight merge; writes still
    /// happen (B4).
    pub bypass_cache: bool,
    pub library_root: String,
    pub media_type_hint: Option<String>,
}

impl ScrapeContext {
    pub fn new(scraper_name: impl Into<String>) -> Self {
        Self {
            scraper_name: scraper_name.into(),
            bypass_cache: false,
            library_root: String::new(),
            media_type_hint: None,
        }
    }

    pub fn with_bypass(mut self, bypass: bool) -> Self {
        self.bypass_cache = bypass;
        self
    }

    pub fn with_library_root(mut self, root: impl Into<String>) -> Self {
        self.library_root = root.into();
        self
    }

    fn to_wit(&self) -> value_types::ScrapeContext {
        value_types::ScrapeContext {
            scraper_name: self.scraper_name.clone(),
            bypass_cache: self.bypass_cache,
            library_root: self.library_root.clone(),
            media_type_hint: self.media_type_hint.clone(),
        }
    }
}

/// Input of `resolve`, mirroring WIT `resolve-input`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveInput {
    pub mode: ResolveMode,
    pub search_name: String,
    pub clean_title: Option<String>,
    pub code: String,
    pub candidate_names: Vec<String>,
    pub movie_json: Option<String>,
}

impl ResolveInput {
    /// A `title-search` input: what metadata has after local parsing.
    pub fn title_search(search_name: impl Into<String>, code: impl Into<String>) -> Self {
        Self {
            mode: ResolveMode::TitleSearch,
            search_name: search_name.into(),
            clean_title: None,
            code: code.into(),
            candidate_names: Vec::new(),
            movie_json: None,
        }
    }

    fn to_wit(&self) -> value_types::ResolveInput {
        value_types::ResolveInput {
            mode: match self.mode {
                ResolveMode::Full => value_types::ResolveMode::Full,
                ResolveMode::TitleSearch => value_types::ResolveMode::TitleSearch,
            },
            search_name: self.search_name.clone(),
            clean_title: self.clean_title.clone(),
            code: self.code.clone(),
            candidate_names: self.candidate_names.clone(),
            movie_json: self.movie_json.clone(),
        }
    }

    fn key(&self) -> String {
        let mode = match self.mode {
            ResolveMode::Full => "full",
            ResolveMode::TitleSearch => "title-search",
        };
        format!("resolve:{mode}:{}:{}", self.search_name, self.code)
    }
}

/// WIT `resolve-mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    Full,
    TitleSearch,
}

/// What one `cache-put` did — the distinction B4's eight-value table is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachePutOutcome {
    /// A real row was written.
    Stored,
    /// The payload counted as empty, so the row was deleted.
    Deleted,
}

// --------------------------------------------------------------------------- //
// store data
// --------------------------------------------------------------------------- //

/// The store data: limits, the WASI surface, and the current call's flags.
///
/// Nothing here is process-global state (06 red line 4): the runner owns one
/// instance per call, and everything shared is an `Arc` handle the runner holds.
struct PluginState {
    limits: StoreLimits,
    wasi: WasiCtx,
    table: ResourceTable,
    /// `scrape-context.bypass-cache` of the current call. `cache-get` reads it;
    /// `cache-put` deliberately does not.
    bypass_cache: bool,
    shared: Arc<Shared>,
}

impl WasiView for PluginState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// The capability set shared by every call of one plugin process.
struct Shared {
    id: String,
    net: NetPolicy,
    transport: Arc<dyn Transport>,
    cache: Arc<dyn CacheStore>,
    clock: Arc<dyn Clock>,
    /// Already narrowed to the manifest's `config_keys`.
    config: BTreeMap<String, String>,
    max_cache_ttl_secs: u64,
    call_timeout: Duration,
    /// Records each `cache-put` outcome so a test (and a metric) can tell a write
    /// from a DELETE without reaching into the cache.
    cache_puts: Mutex<Vec<CachePutOutcome>>,
}

impl Shared {
    fn remember_put(&self, outcome: CachePutOutcome) {
        self.cache_puts
            .lock()
            .expect("cache-put log poisoned")
            .push(outcome);
    }
}

// --------------------------------------------------------------------------- //
// host imports
// --------------------------------------------------------------------------- //

impl host_imports::Host for PluginState {
    fn http_fetch(
        &mut self,
        req: host_imports::HttpRequest,
    ) -> Result<host_imports::HttpResponse, String> {
        let shared = Arc::clone(&self.shared);
        let request = HttpRequest {
            method: req.method,
            url: req.url,
            headers: req.headers,
            body: req.body,
            timeout: Duration::from_millis(u64::from(req.timeout_ms)),
        };
        // Reject before the request leaves the process: a blocked host is not
        // even resolved via DNS.
        shared
            .net
            .check_url(&request.url)
            .map_err(|error| error.0.clone())?;
        let response: HttpResponse =
            net::fetch_with_policy(&shared.net, shared.transport.as_ref(), &request)
                .map_err(|error| error.0)?;
        Ok(host_imports::HttpResponse {
            status: response.status,
            headers: response.headers,
            body: response.body,
        })
    }

    /// With `bypass-cache` this returns `none` **without touching storage** —
    /// the thing B4 pinned (`database.py:1407-1408`).
    fn cache_get(&mut self, key: String) -> Option<String> {
        if self.bypass_cache {
            return None;
        }
        let shared = &self.shared;
        match shared.cache.get(&key) {
            Ok(Some(entry)) => {
                if entry.is_expired(shared.clock.now_unix()) {
                    let _ = shared.cache.delete(&key);
                    None
                } else {
                    Some(entry.value)
                }
            }
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(plugin = %shared.id, %error, "cache-get failed; treating as a miss");
                None
            }
        }
    }

    /// Always writes, including under `bypass-cache`. An empty payload becomes a
    /// DELETE ("空结果不缓存" is a delete, not a skipped write), and `""` / `0` /
    /// `false` are **not** empty.
    fn cache_put(&mut self, key: String, value: String, ttl_secs: u32) {
        let shared = &self.shared;
        if cache::is_empty_payload(&value) {
            if let Err(error) = shared.cache.delete(&key) {
                tracing::warn!(plugin = %shared.id, %error, "cache-put delete failed");
            }
            shared.remember_put(CachePutOutcome::Deleted);
            return;
        }
        let entry = CachedValue {
            value,
            stored_at: shared.clock.now_unix(),
            ttl_secs: cache::clamp_ttl(ttl_secs, shared.max_cache_ttl_secs),
        };
        match shared.cache.put(&key, entry) {
            Ok(()) => shared.remember_put(CachePutOutcome::Stored),
            Err(error) => tracing::warn!(plugin = %shared.id, %error, "cache-put write failed"),
        }
    }

    fn log(&mut self, level: u8, message: String) {
        let plugin = self.shared.id.clone();
        // Truncated: one plugin must not be able to flood the shared log file
        // (02 section 5 keeps a single rotated file for the whole app).
        let message: String = message.chars().take(2000).collect();
        match level {
            0 => tracing::trace!(plugin = %plugin, "{message}"),
            1 => tracing::debug!(plugin = %plugin, "{message}"),
            2 => tracing::info!(plugin = %plugin, "{message}"),
            3 => tracing::warn!(plugin = %plugin, "{message}"),
            _ => tracing::error!(plugin = %plugin, "{message}"),
        }
    }

    /// Only the manifest's `config_keys` are readable; anything else is `none`.
    fn config_get(&mut self, key: String) -> Option<String> {
        match self.shared.config.get(&key) {
            Some(value) => Some(value.clone()),
            None => {
                tracing::debug!(
                    plugin = %self.shared.id,
                    key = %key,
                    "config-get for a key outside config_keys; returning none"
                );
                None
            }
        }
    }

    fn now_unix(&mut self) -> u64 {
        self.shared.clock.now_unix()
    }
}

impl value_types::Host for PluginState {}

// --------------------------------------------------------------------------- //
// the runner
// --------------------------------------------------------------------------- //

/// Hosts one `mediatree:scraper@1` component.
pub struct PluginRunner {
    engine: Engine,
    component: Component,
    manifest: Manifest,
    shared: Arc<Shared>,
    /// Concurrency limit (`resources.max_concurrency`, default 4).
    slots: Arc<tokio::sync::Semaphore>,
    /// Single-flight table; one per plugin process.
    inflight: Arc<SingleFlight>,
    /// How many times a guest export was actually entered. Single-flight merging
    /// shows up here as "two callers, one entry", which is the observable the
    /// acceptance test uses (`tests/single_flight.rs`).
    guest_calls: AtomicU64,
    ticker_stop: Arc<AtomicBool>,
    ticker: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for PluginRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginRunner")
            .field("describe", &self.describe())
            .finish()
    }
}

impl PluginRunner {
    /// Compile the component and build the host.
    ///
    /// Fails loudly on a manifest the host cannot honour — 06 section 6 rule 4
    /// says a grant is never silently ignored.
    pub fn load(config: RunnerConfig) -> Result<Arc<Self>, PluginError> {
        let RunnerConfig {
            manifest,
            wasm,
            cache_dir,
            config: config_values,
            transport,
            clock,
            cache_store,
        } = config;
        manifest.validate(None)?;

        // Only declared keys survive, so a `config_get` bug cannot leak a value
        // the manifest never asked for.
        let allowed = manifest.config_key_set();
        let config: BTreeMap<String, String> = config_values
            .into_iter()
            .filter(|(key, _)| allowed.contains(key))
            .collect();

        let cache: Arc<dyn CacheStore> = match (cache_store, cache_dir) {
            (Some(store), _) => store,
            (None, Some(dir)) => {
                Arc::new(cache::FileCacheStore::open(dir).map_err(PluginError::Load)?)
            }
            (None, None) => Arc::new(cache::MemoryCacheStore::new()),
        };

        let transport: Arc<dyn Transport> = match transport {
            Some(transport) => transport,
            None => Arc::new(ReqwestTransport::new().map_err(PluginError::Load)?),
        };

        let mut wasmtime_config = Config::new();
        wasmtime_config.wasm_component_model(true);
        // Both time guards on: fuel for instruction-heavy code that never yields,
        // epoch for wall-clock time.
        wasmtime_config.consume_fuel(true);
        wasmtime_config.epoch_interruption(true);
        // Smaller attack surface. Threads are off because the WIT contract has no
        // concurrency in it and shared memory would escape the per-store limits.
        wasmtime_config.wasm_threads(false);
        wasmtime_config.debug_info(false);
        wasmtime_config.coredump_on_trap(false);

        let engine =
            Engine::new(&wasmtime_config).map_err(|error| PluginError::Load(error.to_string()))?;
        let component = Component::new(&engine, &wasm)
            .map_err(|error| PluginError::Load(format!("无法编译插件组件：{error}")))?;

        let shared = Arc::new(Shared {
            id: manifest.id.clone(),
            net: NetPolicy::from_manifest(&manifest),
            transport,
            cache,
            clock: clock.unwrap_or_else(|| Arc::new(SystemClock)),
            config,
            max_cache_ttl_secs: manifest.cache.max_ttl_secs,
            call_timeout: Duration::from_millis(manifest.resources.call_timeout_ms),
            cache_puts: Mutex::new(Vec::new()),
        });

        let slots = Arc::new(tokio::sync::Semaphore::new(
            manifest.resources.max_concurrency.max(1) as usize,
        ));
        // Single-flight is namespaced by the plugin id (see singleflight.rs): two
        // plugins asking the same question never share an answer, which is one of
        // the two differences from Python's process-wide `_task_cache`.
        let inflight = Arc::new(SingleFlight::new(manifest.id.clone()));

        // One epoch ticker per plugin process. A tick is an atomic add; the
        // deadline lives in each store, so a plugin that never runs costs nothing
        // beyond the thread.
        let ticker_stop = Arc::new(AtomicBool::new(false));
        let ticker = {
            let engine = engine.clone();
            let stop = Arc::clone(&ticker_stop);
            std::thread::Builder::new()
                .name(format!("epoch-{}", manifest.id))
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(EPOCH_TICK);
                        engine.increment_epoch();
                    }
                })
                .map_err(|error| PluginError::Load(format!("无法启动 epoch 线程：{error}")))?
        };

        Ok(Arc::new(Self {
            engine,
            component,
            manifest,
            shared,
            slots,
            inflight,
            guest_calls: AtomicU64::new(0),
            ticker_stop,
            ticker: Some(ticker),
        }))
    }

    /// What this plugin is allowed to do, for the startup log and the API.
    pub fn describe(&self) -> PluginDescription {
        let mut allowlist = self
            .manifest
            .net_allowlist()
            .into_iter()
            .collect::<Vec<_>>();
        allowlist.sort();
        PluginDescription {
            id: self.manifest.id.clone(),
            version: self.manifest.version.clone(),
            net_allowlist: allowlist,
            min_interval_ms: self.manifest.net.min_interval_ms,
            memory_limit_bytes: self.manifest.resources.memory_bytes,
            call_timeout_ms: self.manifest.resources.call_timeout_ms,
            max_concurrency: self.manifest.resources.max_concurrency,
            max_cache_ttl_secs: self.manifest.cache.max_ttl_secs,
            config_keys: self.manifest.config_keys.clone(),
        }
    }

    /// The plugin id, also the single-flight namespace.
    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    /// What every `cache-put` did, in order.
    pub fn cache_put_outcomes(&self) -> Vec<CachePutOutcome> {
        self.shared
            .cache_puts
            .lock()
            .expect("cache-put log poisoned")
            .clone()
    }

    /// Calls currently holding a slot, for `/internal/metrics`.
    pub fn in_flight(&self) -> usize {
        self.manifest.resources.max_concurrency.max(1) as usize - self.slots.available_permits()
    }

    /// The single-flight table, exposed so a test can assert its emptiness.
    pub fn inflight_table(&self) -> &Arc<SingleFlight> {
        &self.inflight
    }

    /// How many guest exports have been entered since load.
    ///
    /// Single-flight turns N concurrent identical calls into one entry here;
    /// `bypass-cache` turns N calls into N entries (B4: bypass skips the merge).
    pub fn guest_calls(&self) -> u64 {
        self.guest_calls.load(Ordering::SeqCst)
    }

    // ----------------------------------------------------------------------- //
    // the five exports
    // ----------------------------------------------------------------------- //

    /// `search`: upstream search with a hard result limit.
    pub async fn search(
        self: &Arc<Self>,
        ctx: &ScrapeContext,
        query: &str,
        media_type: Option<&str>,
        limit: u32,
    ) -> Result<Vec<serde_json::Value>, PluginError> {
        let key = format!("search:{}:{}:{limit}", query, media_type.unwrap_or("-"));
        self.deduped(ctx, &key, move |ctx| async move {
            let (ctx_owned, query, media_type) = (
                ctx.clone(),
                query.to_string(),
                media_type.map(str::to_string),
            );
            let inner = self
                .invoke(ctx_owned.bypass_cache, move |exports, store| {
                    exports
                        .call_search(
                            &mut *store,
                            &ctx_owned.to_wit(),
                            &query,
                            media_type.as_deref(),
                            limit,
                        )
                        .map_err(trap)
                })
                .await?;
            match inner {
                Ok(candidates) => Ok(serde_json::Value::Array(
                    candidates
                        .into_iter()
                        .map(json::candidate_to_json)
                        .collect(),
                )),
                Err(error) => Err(json::scrape_error_to_plugin_error(error)),
            }
        })
        .await
        .map(|value| match value {
            serde_json::Value::Array(items) => items,
            _ => Vec::new(),
        })
    }

    /// `detail`: upstream detail by id.
    ///
    /// Single-flighted on `(detail, source-id, media-type)`, the same key Python
    /// used (`base.py:cached_task`) — unless the call bypasses the cache, which
    /// also bypasses the merge (`base.py:161-162`).
    pub async fn detail(
        self: &Arc<Self>,
        ctx: &ScrapeContext,
        source_id: &str,
        media_type: Option<&str>,
    ) -> Result<Option<serde_json::Value>, PluginError> {
        let key = format!("detail:{source_id}:{}", media_type.unwrap_or("-"));
        self.deduped(ctx, &key, move |ctx| async move {
            let (ctx_owned, source_id, media_type) = (
                ctx.clone(),
                source_id.to_string(),
                media_type.map(str::to_string),
            );
            let inner = self
                .invoke(ctx_owned.bypass_cache, move |exports, store| {
                    exports
                        .call_detail(
                            &mut *store,
                            &ctx_owned.to_wit(),
                            &source_id,
                            media_type.as_deref(),
                        )
                        .map_err(trap)
                })
                .await?;
            match inner {
                Ok(fields) => Ok(fields
                    .map(json::apply_fields_to_json)
                    .unwrap_or(serde_json::Value::Null)),
                Err(error) => Err(json::scrape_error_to_plugin_error(error)),
            }
        })
        .await
        .map(value_or_none)
    }

    /// `resolve`: single-source resolution.
    ///
    /// The plugin must **not** chain into another source — the fallback chain is
    /// metadata's job (B3a).
    pub async fn resolve(
        self: &Arc<Self>,
        ctx: &ScrapeContext,
        input: &ResolveInput,
    ) -> Result<Option<serde_json::Value>, PluginError> {
        let key = input.key();
        self.deduped(ctx, &key, move |ctx| async move {
            let (ctx_owned, input) = (ctx.clone(), input.clone());
            let inner = self
                .invoke(ctx_owned.bypass_cache, move |exports, store| {
                    exports
                        .call_resolve(&mut *store, &ctx_owned.to_wit(), &input.to_wit())
                        .map_err(trap)
                })
                .await?;
            match inner {
                Ok(resolved) => Ok(resolved
                    .map(json::resolved_to_json)
                    .unwrap_or(serde_json::Value::Null)),
                Err(error) => Err(json::scrape_error_to_plugin_error(error)),
            }
        })
        .await
        .map(value_or_none)
    }

    /// `episodes`: one season's rows. The plugin writes nothing (03 section 8).
    pub async fn episodes(
        self: &Arc<Self>,
        ctx: &ScrapeContext,
        source_id: &str,
        season: i32,
    ) -> Result<Vec<serde_json::Value>, PluginError> {
        let key = format!("episodes:{source_id}:{season}");
        self.deduped(ctx, &key, move |ctx| async move {
            let (ctx_owned, source_id) = (ctx.clone(), source_id.to_string());
            let inner = self
                .invoke(ctx_owned.bypass_cache, move |exports, store| {
                    exports
                        .call_episodes(&mut *store, &ctx_owned.to_wit(), &source_id, season)
                        .map_err(trap)
                })
                .await?;
            Ok(serde_json::Value::Array(match inner {
                Ok(episodes) => episodes.into_iter().map(json::episode_to_json).collect(),
                Err(error) => return Err(json::scrape_error_to_plugin_error(error)),
            }))
        })
        .await
        .map(|value| match value {
            serde_json::Value::Array(items) => items,
            _ => Vec::new(),
        })
    }

    /// `extras`: pass-through payloads, returned verbatim so metadata owns the
    /// shape (E10d).
    pub async fn extras(
        self: &Arc<Self>,
        ctx: &ScrapeContext,
        kind: &str,
        args_json: &str,
    ) -> Result<serde_json::Value, PluginError> {
        let key = format!("extras:{kind}:{args_json}");
        self.deduped(ctx, &key, move |ctx| async move {
            let (ctx_owned, kind, args_json) =
                (ctx.clone(), kind.to_string(), args_json.to_string());
            let inner = self
                .invoke(ctx_owned.bypass_cache, move |exports, store| {
                    exports
                        .call_extras(&mut *store, &ctx_owned.to_wit(), &kind, &args_json)
                        .map_err(trap)
                })
                .await?;
            match inner {
                Ok(text) => Ok(json::parse_or_null(&text)),
                Err(error) => Err(json::scrape_error_to_plugin_error(error)),
            }
        })
        .await
    }

    // ----------------------------------------------------------------------- //
    // internals
    // ----------------------------------------------------------------------- //

    /// Run `body` under single-flight, unless the call bypasses the cache.
    ///
    /// `body` receives the context so it can forward `bypass_cache` to the guest.
    /// The shared result is a JSON value; a shared *error* is re-raised on every
    /// waiter, which is what Python's `await task` did too.
    async fn deduped<F, Fut>(
        self: &Arc<Self>,
        ctx: &ScrapeContext,
        key: &str,
        body: F,
    ) -> Result<serde_json::Value, PluginError>
    where
        F: FnOnce(ScrapeContext) -> Fut,
        Fut: std::future::Future<Output = Result<serde_json::Value, PluginError>>,
    {
        if ctx.bypass_cache {
            // B4: under bypass Python calls the factory directly, neither
            // registering nor reusing a task.
            return body(ctx.clone()).await;
        }
        let ctx_owned = ctx.clone();
        let table = Arc::clone(&self.inflight);
        let outcome = table
            .run(key, move || {
                let ctx = ctx_owned.clone();
                async move {
                    body(ctx)
                        .await
                        .map(|value| value.to_string())
                        .map_err(json::serialize_plugin_error)
                }
            })
            .await;
        match outcome {
            Ok(text) => Ok(json::parse_or_null(&text)),
            Err(text) => Err(json::deserialize_plugin_error(&text)),
        }
    }

    /// Acquire a slot, then run the guest on the blocking pool.
    async fn invoke<F, T>(
        &self,
        bypass_cache: bool,
        body: F,
    ) -> Result<Result<T, value_types::ScrapeError>, PluginError>
    where
        F: FnOnce(
                &guest_exports::Guest,
                &mut Store<PluginState>,
            ) -> Result<Result<T, value_types::ScrapeError>, PluginError>
            + Send
            + 'static,
        T: Send + 'static,
    {
        // The limit is here so it covers every export, including ones that do no
        // network I/O.
        let permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|error| PluginError::Trapped(format!("并发槽已关闭：{error}")))?;

        let engine = self.engine.clone();
        let component = self.component.clone();
        let shared = Arc::clone(&self.shared);
        let manifest = self.manifest.clone();

        let joined = tokio::task::spawn_blocking(move || {
            run_call(&engine, &component, &manifest, &shared, bypass_cache, body)
        })
        .await;
        drop(permit);
        // Counted after the call so a failed instantiation still counts as an
        // attempt; the merged/bypassed distinction is what the tests read.
        self.guest_calls.fetch_add(1, Ordering::SeqCst);
        match joined {
            Ok(result) => result,
            Err(error) => Err(PluginError::Trapped(format!("插件调用任务失败：{error}"))),
        }
    }
}

impl Drop for PluginRunner {
    fn drop(&mut self) {
        self.ticker_stop.store(true, Ordering::Relaxed);
        if let Some(ticker) = self.ticker.take() {
            let _ = ticker.join();
        }
    }
}

/// Build a store, install every limit, instantiate, then call.
fn run_call<F, T>(
    engine: &Engine,
    component: &Component,
    manifest: &Manifest,
    shared: &Arc<Shared>,
    bypass_cache: bool,
    body: F,
) -> Result<Result<T, value_types::ScrapeError>, PluginError>
where
    F: FnOnce(
        &guest_exports::Guest,
        &mut Store<PluginState>,
    ) -> Result<Result<T, value_types::ScrapeError>, PluginError>,
{
    let limits = StoreLimitsBuilder::new()
        // The card's limit: 64 MiB of linear memory, summed over every memory the
        // store owns.
        .memory_size(manifest.resources.memory_bytes as usize)
        // Secondary guards. A component instantiation itself creates a handful of
        // core instances and tables (the component wrapper plus one per exported
        // interface), so the allowance is comfortably above that but still finite:
        // a plugin that spawns instances in a loop hits it instead of the
        // allocator. `memories(8)` is what stops a guest from declaring many small
        // memories to sidestep the per-memory cap.
        .instances(64)
        .tables(64)
        .memories(8)
        .build();

    // No preopened directory, no environment, no arguments and no inherit of
    // network/stdin: a `wasm32-wasip2` component gets its own `std` (allocation,
    // panic messages, clocks) and nothing else. `http-fetch` is the only way out,
    // and it is allowlisted.
    let mut wasi_builder = WasiCtxBuilder::new();
    wasi_builder.allow_blocking_current_thread(false);
    let wasi = wasi_builder.build();

    let mut store = Store::new(
        engine,
        PluginState {
            limits,
            wasi,
            table: ResourceTable::new(),
            bypass_cache,
            shared: Arc::clone(shared),
        },
    );
    store.limiter(|state| &mut state.limits);
    store.set_fuel(fuel_budget(shared.call_timeout))?;
    // One tick is `EPOCH_TICK`, so the deadline in ticks is the timeout divided
    // by it, rounded up.
    let ticks = (shared.call_timeout.as_millis() as u64)
        .div_ceil(EPOCH_TICK.as_millis() as u64)
        .max(1);
    store.set_epoch_deadline(ticks);

    let mut linker: Linker<PluginState> = Linker::new(engine);
    wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
        .map_err(|error| PluginError::Load(format!("无法链接 WASI：{error}")))?;
    bindings::World::add_to_linker::<PluginState, HasSelf<PluginState>>(&mut linker, |state| state)
        .map_err(|error| PluginError::Load(format!("无法链接插件宿主接口：{error}")))?;

    let instance = bindings::World::instantiate(&mut store, component, &linker)
        .map_err(|error| PluginError::Load(format!("无法实例化插件组件：{error}")))?;
    let exports = instance.mediatree_scraper_scraper();

    match body(exports, &mut store) {
        Ok(inner) => Ok(inner),
        Err(error) => Err(classify_trap(error)),
    }
}

/// Map a Wasmtime trap into the "resource exhausted" bucket when that is what
/// actually happened; the caller must be able to tell a timed-out plugin from a
/// broken one.
fn classify_trap(error: PluginError) -> PluginError {
    if let PluginError::Trapped(message) = &error {
        let lowered = message.to_ascii_lowercase();
        // wasmtime-environ's trap encoding strings.
        if lowered.contains("all fuel consumed") {
            return PluginError::ResourceExhausted(format!(
                "燃料耗尽（执行时间超出预算）：{message}"
            ));
        }
        if lowered.contains("interrupt") {
            return PluginError::ResourceExhausted(format!(
                "执行时间超过上限（epoch 中断）：{message}"
            ));
        }
        if lowered.contains("memory") && (lowered.contains("limit") || lowered.contains("exceed")) {
            return PluginError::ResourceExhausted(format!("内存超过上限：{message}"));
        }
        if lowered.contains("unreachable") {
            return PluginError::Trapped(format!("插件 panic：{message}"));
        }
    }
    error
}

fn fuel_budget(budget: Duration) -> u64 {
    (budget.as_millis() as u64)
        .saturating_mul(FUEL_PER_MILLISECOND)
        .max(1_000_000)
}

/// `Value::Null` means "the plugin returned none".
fn value_or_none(value: serde_json::Value) -> Option<serde_json::Value> {
    match value {
        serde_json::Value::Null => None,
        other => Some(other),
    }
}
