use std::time::Duration;

use serde_json::value::RawValue;
use tokio::time::{timeout_at, Instant};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, EngineWeak, Store, Trap, UpdateDeadline};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder};

use crate::bindings::exports::mediatree::scraper::scraper::Guest;
use crate::bindings::{types, ScraperPlugin, ScraperPluginPre};
use crate::host::State;
use crate::json;
use crate::runner::{Operation, ResolveInput, ResolveMode, ScrapeContext};
use crate::PluginError;

/// How often running guest code hands its thread back and has its deadline checked.
const TICK: Duration = Duration::from_millis(50);

/// The most the plugin may hand the host at once, be it an answer or an argument. Without a
/// limit the host would hold a second copy of the plugin's whole memory.
const MAX_TRANSFER: usize = 16 * 1024 * 1024;

/// The compiled plugin. Every call gets its own store, so no limit is shared between calls
/// and a trap ends only the call it happened in.
pub struct Engine {
    engine: wasmtime::Engine,
    plugin: ScraperPluginPre<State>,
}

impl Engine {
    pub fn compile(wasm: &[u8]) -> Result<Self, PluginError> {
        let failed =
            |step: &str, error: wasmtime::Error| PluginError::Load(format!("{step}：{error:#}"));
        let mut config = Config::new();
        config.epoch_interruption(true);
        config.wasm_threads(false);
        // Every thread that compiles leaves a heap of its own behind, which the process would
        // keep for as long as it lives.
        config.parallel_compilation(false);
        let engine =
            wasmtime::Engine::new(&config).map_err(|error| failed("无法创建 Wasm 引擎", error))?;
        let component =
            Component::new(&engine, wasm).map_err(|error| failed("无法编译插件组件", error))?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)
            .and_then(|()| {
                ScraperPlugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |state: &mut State| {
                    state
                })
            })
            .map_err(|error| failed("无法准备插件宿主接口", error))?;
        let plugin = linker
            .instantiate_pre(&component)
            .and_then(ScraperPluginPre::new)
            .map_err(|error| failed("插件接口与宿主不兼容", error))?;
        tick(engine.weak())
            .map_err(|error| PluginError::Load(format!("无法启动插件计时线程：{error}")))?;
        Ok(Self { engine, plugin })
    }

    /// Instantiates the plugin once, exactly as a call would.
    pub async fn check(&self, state: State) -> Result<(), PluginError> {
        let mut store = self.store(state);
        let instantiated = timeout_at(
            store.data().deadline,
            self.plugin.instantiate_async(&mut store),
        )
        .await;
        let reason = match instantiated {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(error)) => classify(&error, &store),
            Err(_) => timed_out(&store),
        };
        Err(PluginError::Load(format!("无法实例化插件组件：{reason}")))
    }

    pub async fn call(
        &self,
        state: State,
        context: &ScrapeContext,
        operation: Operation,
    ) -> Result<Box<RawValue>, PluginError> {
        let deadline = state.deadline;
        let mut store = self.store(state);
        let call = async {
            let plugin = self.plugin.instantiate_async(&mut store).await?;
            let guest = plugin.mediatree_scraper_scraper();
            enter(guest, &mut store, &context.to_wit(), operation).await
        };
        match timeout_at(deadline, call).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => Err(classify(&error, &store)),
            Err(_) => Err(timed_out(&store)),
        }
    }

    fn store(&self, state: State) -> Store<State> {
        let deadline = state.deadline;
        let mut store = Store::new(&self.engine, state);
        store.set_hostcall_fuel(MAX_TRANSFER);
        store.limiter(|state| &mut state.limits);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(move |_| {
            Ok(if Instant::now() >= deadline {
                UpdateDeadline::Interrupt
            } else {
                UpdateDeadline::YieldCustom(1, Box::pin(tokio::task::yield_now()))
            })
        });
        store
    }
}

/// Clocks and random numbers for the guest's standard library, and nothing that reaches
/// outside: no files, environment, arguments, output or sockets.
pub fn sandbox() -> (WasiCtx, ResourceTable) {
    let wasi = WasiCtxBuilder::new()
        .allow_tcp(false)
        .allow_udp(false)
        .allow_ip_name_lookup(false)
        .build();
    (wasi, ResourceTable::new())
}

/// Advances the epoch for as long as anything, a running call included, uses the engine.
fn tick(engine: EngineWeak) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("plugin-epoch".to_string())
        .spawn(move || loop {
            std::thread::sleep(TICK);
            let Some(engine) = engine.upgrade() else {
                return;
            };
            engine.increment_epoch();
        })
        .map(drop)
}

/// Calls the export for `operation`. The outer error is a trap.
async fn enter(
    guest: &Guest,
    store: &mut Store<State>,
    context: &types::ScrapeContext,
    operation: Operation,
) -> wasmtime::Result<Result<Box<RawValue>, PluginError>> {
    fn answer<T: serde::Serialize>(
        result: Result<T, types::ScrapeError>,
    ) -> Result<Box<RawValue>, PluginError> {
        result
            .map_err(json::scrape_error)
            .and_then(|value| json::text(&value))
    }
    Ok(match operation {
        Operation::Search {
            query,
            media_type,
            limit,
        } => answer(
            guest
                .call_search(store, context, &query, media_type.as_deref(), limit)
                .await?,
        ),
        Operation::Detail {
            source_id,
            media_type,
        } => answer(
            guest
                .call_detail(store, context, &source_id, media_type.as_deref())
                .await?,
        ),
        Operation::Resolve { input } => {
            answer(guest.call_resolve(store, context, &input.into()).await?)
        }
        Operation::Episodes { source_id, season } => answer(
            guest
                .call_episodes(store, context, &source_id, season)
                .await?,
        ),
        Operation::Extras { kind, args_json } => guest
            .call_extras(store, context, &kind, &args_json)
            .await?
            .map_err(json::scrape_error)
            .and_then(json::written_by_plugin),
    })
}

fn classify(error: &wasmtime::Error, store: &Store<State>) -> PluginError {
    match error.downcast_ref::<Trap>() {
        Some(Trap::Interrupt) => timed_out(store),
        _ if store.data().limits.refused => {
            PluginError::ResourceExhausted(format!("插件内存超过上限：{error:#}"))
        }
        // wasmtime has no type for this error.
        None if format!("{error:#}").contains("fuel allocated for hostcalls") => {
            PluginError::ResourceExhausted("插件一次交出的内容超过 16 MiB".to_string())
        }
        _ => PluginError::Trapped(format!("插件异常退出：{error:#}")),
    }
}

fn timed_out(store: &Store<State>) -> PluginError {
    let mut message = "插件执行时间超过上限".to_string();
    // A request that used up the time leaves the plugin none to report it.
    if let Some(failure) = &store.data().failure {
        message.push_str(&format!("。最近一次请求失败：{failure}"));
    }
    PluginError::ResourceExhausted(message)
}

impl From<ResolveInput> for types::ResolveInput {
    fn from(input: ResolveInput) -> Self {
        Self {
            mode: match input.mode {
                ResolveMode::Full => types::ResolveMode::Full,
                ResolveMode::TitleSearch => types::ResolveMode::TitleSearch,
            },
            search_name: input.search_name,
            clean_title: input.clean_title,
            code: input.code,
            candidate_names: input.candidate_names,
            movie_json: input.movie_json,
        }
    }
}

impl ScrapeContext {
    fn to_wit(&self) -> types::ScrapeContext {
        types::ScrapeContext {
            scraper_name: self.scraper_name.clone(),
            bypass_cache: self.bypass_cache,
            library_root: self.library_root.clone(),
            media_type_hint: self.media_type_hint.clone(),
        }
    }
}
