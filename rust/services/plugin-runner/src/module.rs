//! Runs a plugin as a supervised module; see the crate README.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Json;
use clap::Parser;
use plugin_runner::{one_line, refuse, wire, Installed, PluginRunner, TIMEOUT_KEY};
use sdk::middleware::module_unavailable;
use sdk::{ConfigSnapshot, ModuleHandle, ModuleManifest, ModuleRoutes, Platform, Routes};
use serde_json::Value;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Parser)]
#[command(name = "mt-plugin-runner", version, about)]
struct Args {
    /// Only try whether the plugin in `--manifest` can be loaded, as if a user uploaded it
    #[arg(long, requires = "manifest")]
    self_check: bool,
    /// The plugin's `plugin.json`
    #[arg(long, value_name = "FILE", requires = "self_check")]
    manifest: Option<PathBuf>,
    /// The compiled component, instead of the manifest's `entry`
    #[arg(long, value_name = "FILE", requires = "self_check")]
    wasm: Option<PathBuf>,
}

fn main() -> ExitCode {
    if let Args {
        self_check: true,
        manifest: Some(manifest),
        wasm,
    } = Args::parse()
    {
        let plugin = Installed {
            manifest,
            wasm,
            ..Installed::default()
        };
        return match tokio::runtime::Runtime::new() {
            Ok(runtime) => runtime.block_on(plugin.check()),
            Err(error) => refuse(&format!("无法启动异步运行时：{error}")),
        };
    }
    sdk::run_module(|platform| async move { Module::load(&platform).await })
}

struct Module {
    manifest: ModuleManifest,
    handle: ModuleHandle,
    runner: PluginRunner,
}

impl Module {
    async fn load(platform: &Platform) -> Result<Self, Error> {
        let runner = load_plugin(platform)
            .await
            .map_err(|error| one_line(&error.to_string()))?;
        let context = platform.context();
        // One program serves every plugin, so its manifest takes on the plugin's identity.
        let mut manifest = ModuleManifest::from_json(include_str!("../module.json"))?;
        manifest.id.clone_from(&context.module_id);
        let mut keys = runner.describe().config_keys;
        if !keys.iter().any(|key| key == TIMEOUT_KEY) {
            keys.push(TIMEOUT_KEY.to_string());
        }
        let keys = keys.into_iter().map(contracts::manifest::ConfigKey::new);
        manifest.config_keys = keys.collect();
        tracing::info!(plugin = ?runner, "plugin loaded");
        Ok(Self {
            manifest,
            handle: platform.handle().clone(),
            runner,
        })
    }
}

impl sdk::Module for Module {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .internal("/internal/scraper/call", post(call))
            .finish()
    }

    fn on_config_changed(&self, config: &ConfigSnapshot) {
        let values = config.values.iter().filter_map(|(key, value)| match value {
            Value::Null => None,
            Value::String(text) => Some((key.clone(), text.clone())),
            other => Some((key.clone(), other.to_string())),
        });
        self.runner.set_config(values.collect());
    }
}

async fn call(State(module): State<Arc<Module>>, Json(request): Json<Value>) -> Response {
    // The SDK counted this request before it got here, so a drain that starts now sees it.
    if !module.handle.phase().accepts_new_work() {
        return module_unavailable(&module.manifest.id);
    }
    let reply = wire::envelope(wire::answer(&module.runner, request).await);
    ([(CONTENT_TYPE, "application/json")], reply).into_response()
}

async fn load_plugin(platform: &Platform) -> Result<PluginRunner, Error> {
    let data = platform.context().data_dir.as_deref();
    let id = std::env::var("MT_PLUGIN_ID").ok();
    let path = match std::env::var_os("MT_PLUGIN_MANIFEST") {
        Some(path) => PathBuf::from(path),
        None => data
            .ok_or("MT_PLUGIN_MANIFEST 与 MT_DATA_DIR 都没有设置")?
            .join("plugins")
            .join(id.as_deref().unwrap_or("bangumi"))
            .join("plugin.json"),
    };
    let plugin = Installed {
        manifest: path,
        wasm: std::env::var_os("MT_PLUGIN_WASM").map(PathBuf::from),
        id,
        builtin: std::env::var("MT_PLUGIN_ORIGIN").as_deref() == Ok("builtin"),
        cache_dir: data.map(|data| data.join("plugins").join("cache")),
    };
    Ok(plugin.load().await?)
}
