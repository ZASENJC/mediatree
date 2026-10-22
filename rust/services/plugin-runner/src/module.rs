//! `plugin-runner` extra binary: the **supervised module** shape (task card C4b).
//!
//! # Why a second binary and not a rewrite of `src/main.rs`
//!
//! `E6` shipped `plugin-runner` as a stdio NDJSON process and documented why:
//! "The HTTP/UDS surface, the `MT_*` environment variables and the internal token
//! check are `03-contracts.md` §3 and belong to C4/C5's transport. When C4 lands,
//! this binary keeps the same `PluginRunner` and replaces the stdio loop with the
//! UDS server; nothing in `runtime.rs` changes."
//!
//! C4 has now landed, and `07-workstreams.md` §2 wants the plugin hosted as a
//! supervised child. Doing that by *replacing* the stdio loop would break the E8
//! conformance run and every existing test that drives `plugin-runner` over stdin,
//! so the transport is a second `[[bin]]` over the same [`RunnerConfig`] and the same
//! `PluginRunner`. `src/main.rs` (`plugin-runner`) keeps the NDJSON contract
//! unchanged; `src/module.rs` (`mt-plugin-runner`) is what the host starts.
//!
//! # What the supervised shape provides
//!
//! | route | body |
//! |---|---|
//! | `GET /internal/health` | `{"ok": true}` |
//! | `GET /internal/ready` | `{"ok": true}` once the component is instantiated |
//! | `POST /internal/drain` | `{"inflight": 0, "tasks": []}` — a plugin is request-scoped (`04 §3`) |
//! | `POST /call` | one NDJSON-shaped request object, the same schema `src/main.rs` reads |
//! | `GET /manifest` | the plugin's description, for `/api/scraper-plugins` (E10c) |
//!
//! The internal token is checked by `mt_ipc`'s server (`03 §3.2`), exactly like the
//! host's own socket, so a plugin cannot be driven by anything that is not holding
//! `MT_INTERNAL_TOKEN`.
//!
//! # Environment
//!
//! | variable | meaning | default |
//! |---|---|---|
//! | `MT_MODULE_ID` / `MT_GEN` | identity, for the log line and the socket name | `plugin-runner` / `1` |
//! | `MT_SOCKET` | the UDS to listen on | `MT_RUN_ROOT/<module_id>/<gen>.sock` |
//! | `MT_HOST_SOCKET` / `MT_STORAGED_SOCKET` | logged; a plugin calls neither | — |
//! | `MT_INTERNAL_TOKEN` | required (`03 §3.2`) | — |
//! | `MT_DATA_DIR` | plugin cache root (`data/plugins/cache`) | `./data` |
//! | `MT_MEDIA_ROOT` / `MT_DB_PATH` / `MT_RUNTIME_DB_PATH` | read for the log line only | `/media` / — / — |
//! | `MT_LOG_FORMAT` | `json` | `json` |
//! | `MT_PLUGIN_MANIFEST` | the plugin's `plugin.json` | `MT_DATA_DIR/plugins/<id>/plugin.json` |
//! | `MT_PLUGIN_WASM` | the compiled component | the manifest's `entry`, next to it |
//! | `MT_PLUGIN_ID` | overrides the manifest's id | the manifest's |
//!
//! A missing manifest is a **hard error**: a plugin-runner with nothing to host would
//! answer every route with the same "no plugin" and look healthy in `ps`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use plugin_runner::{PluginRunner, ResolveInput, ResolveMode, RunnerConfig, ScrapeContext};
use serde_json::Value;

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mt-plugin-runner: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let env = Environment::read()?;
    let manifest = plugin_runner::Manifest::load(&env.manifest_path).map_err(|error| {
        format!(
            "无法读取插件清单 {}：{error}（MT_PLUGIN_MANIFEST 必须指向 plugin.json）",
            env.manifest_path.display()
        )
    })?;
    let base = env
        .manifest_path
        .parent()
        .ok_or_else(|| "插件清单没有父目录".to_string())?;
    let wasm_path = env
        .wasm_path
        .clone()
        .unwrap_or_else(|| base.join(&manifest.entry));
    let wasm = std::fs::read(&wasm_path)
        .map_err(|error| format!("无法读取插件组件 {}：{error}", wasm_path.display()))?;
    let mut manifest = manifest;
    if let Some(id) = env.plugin_id.clone() {
        manifest.id = id;
    }
    eprintln!(
        "mt-plugin-runner: module={} gen={} socket={} plugin={} manifest={} wasm={} data_dir={} \
         log_format={}",
        env.module_id,
        env.generation,
        env.socket.display(),
        manifest.id,
        env.manifest_path.display(),
        wasm_path.display(),
        env.data_dir.display(),
        env.log_format
    );

    // `04 §3`: a plugin's cache is `data/plugins/cache/<name>.db`, and `E6`'s
    // `FileCacheStore` is what reads it when `cache_dir` is set.
    let cache_dir = env
        .data_dir
        .join("plugins")
        .join("cache")
        .into_os_string()
        .into_string()
        .ok();
    let runner = PluginRunner::load(RunnerConfig {
        manifest,
        wasm,
        cache_dir: cache_dir.map(PathBuf::from),
        config: BTreeMap::new(),
        transport: None,
        clock: None,
        cache_store: None,
    })
    .map_err(|error| format!("插件加载失败：{error}"))?;

    let socket = env.socket.clone();
    let internal_token = env.internal_token.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("无法创建运行时：{error}"))?;
    runtime.block_on(async move {
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("无法创建 {}：{error}", parent.display()))?;
        }
        let _ = std::fs::remove_file(&socket);
        let listener = tokio::net::UnixListener::bind(&socket)
            .map_err(|error| format!("无法监听 {}：{error}", socket.display()))?;
        eprintln!("mt-plugin-runner: 监听 {}", socket.display());
        let runner = Arc::clone(&runner);
        let token = internal_token;
        axum::serve(listener, router(runner, token))
            .with_graceful_shutdown(shutdown_signal())
            .await
            .map_err(|error| format!("UDS 服务异常退出：{error}"))
    })
}

/// The routes, one `axum` handler per row of this file's table.
fn router(runner: Arc<PluginRunner>, internal_token: String) -> axum::Router {
    use axum::routing::{get, post};
    let state = State {
        runner,
        internal_token,
    };
    axum::Router::new()
        .route("/internal/health", get(health))
        .route("/internal/ready", get(ready))
        .route("/internal/drain", post(drain))
        .route("/manifest", get(describe))
        .route("/call", post(call))
        .with_state(state)
}

#[derive(Debug, Clone)]
struct State {
    runner: Arc<PluginRunner>,
    internal_token: String,
}

/// `03 §3.2`: the token check the SDK's `/internal/*` router also performs. A
/// missing or wrong token is `401` and never `403` — distinguishing them would tell
/// a caller whether its guess had the right length.
fn authorized(headers: &axum::http::HeaderMap, expected: &str) -> bool {
    let Some(presented) = headers
        .get("x-mt-internal-token")
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    if expected.is_empty() || presented.len() != expected.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in presented.bytes().zip(expected.bytes()) {
        difference |= left ^ right;
    }
    difference == 0
}

fn unauthorized() -> axum::response::Response {
    use axum::response::IntoResponse;
    (
        axum::http::StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({ "detail": "unauthorized" })),
    )
        .into_response()
}

async fn health() -> axum::Json<Value> {
    axum::Json(serde_json::json!({ "ok": true }))
}

async fn ready(
    axum::extract::State(state): axum::extract::State<State>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !authorized(&headers, &state.internal_token) {
        return unauthorized();
    }
    // `03 §3.3`: ready means the component is instantiated and every import the
    // manifest declared resolved, which is exactly what `PluginRunner::load` proved.
    // A second health call every 2 s would re-instantiate a Wasmtime store for
    // nothing.
    axum::Json(serde_json::json!({ "ok": true })).into_response()
}

/// `04 §3`: a plugin is drained by request, and a Wasm call is not interruptible at
/// a checkpoint, so the honest report is always "nothing outstanding".
async fn drain(
    axum::extract::State(state): axum::extract::State<State>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !authorized(&headers, &state.internal_token) {
        return unauthorized();
    }
    axum::Json(serde_json::json!({ "inflight": 0, "tasks": [] })).into_response()
}

async fn describe(
    axum::extract::State(state): axum::extract::State<State>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !authorized(&headers, &state.internal_token) {
        return unauthorized();
    }
    let description = state.runner.describe();
    axum::Json(serde_json::json!({
        "id": description.id,
        "net_allowlist": description.net_allowlist,
        "min_interval_ms": description.min_interval_ms,
        "memory_limit_bytes": description.memory_limit_bytes,
        "call_timeout_ms": description.call_timeout_ms,
        "max_concurrency": description.max_concurrency,
        "max_cache_ttl_secs": description.max_cache_ttl_secs,
        "wit": plugin_runner::WIT_PACKAGE,
    }))
    .into_response()
}

/// One plugin call, with the same request object `src/main.rs` reads on stdin.
///
/// Keeping one schema for both transports is what makes the supervised shape a
/// refactor rather than a second protocol: the E8 conformance run drives stdin, the
/// host drives this route, and both reach the same `PluginRunner` methods.
async fn call(
    axum::extract::State(state): axum::extract::State<State>,
    headers: axum::http::HeaderMap,
    axum::Json(request): axum::Json<Value>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !authorized(&headers, &state.internal_token) {
        return unauthorized();
    }
    let response = dispatch(&state.runner, &request).await;
    axum::Json(response).into_response()
}

async fn dispatch(runner: &Arc<PluginRunner>, request: &Value) -> Value {
    let op = request.get("op").and_then(Value::as_str).unwrap_or("");
    let ctx = context_from(request);
    match op {
        "describe" => {
            serde_json::json!({ "ok": true, "value": describe_value(&runner.describe()) })
        }
        "search" => {
            let query = request.get("query").and_then(Value::as_str).unwrap_or("");
            let media_type = request.get("media_type").and_then(Value::as_str);
            let limit = request
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(10)
                .min(u64::from(u32::MAX)) as u32;
            respond(runner.search(&ctx, query, media_type, limit).await)
        }
        "detail" => {
            let source_id = request
                .get("source_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let media_type = request.get("media_type").and_then(Value::as_str);
            respond(runner.detail(&ctx, source_id, media_type).await)
        }
        "resolve" => match resolve_input(request) {
            Some(input) => respond(runner.resolve(&ctx, &input).await),
            None => serde_json::json!({
                "ok": false,
                "code": "invalid-input",
                "message": "resolve 需要 input.search_name",
            }),
        },
        "episodes" => {
            let source_id = request
                .get("source_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let season = request
                .get("season")
                .and_then(Value::as_i64)
                .unwrap_or(1)
                .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            respond(runner.episodes(&ctx, source_id, season).await)
        }
        "extras" => {
            let kind = request.get("kind").and_then(Value::as_str).unwrap_or("");
            let args_json = request
                .get("args_json")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            respond(runner.extras(&ctx, kind, args_json).await)
        }
        other => serde_json::json!({
            "ok": false,
            "code": "invalid-input",
            "message": format!("未知 op `{other}`"),
        }),
    }
}

/// Turns a plugin result into the `{"ok": …}` envelope of `E6`'s wire protocol.
fn respond<T: serde::Serialize>(result: Result<T, plugin_runner::PluginError>) -> Value {
    match result {
        Ok(value) => match serde_json::to_value(value) {
            Ok(value) => serde_json::json!({ "ok": true, "value": value }),
            Err(error) => serde_json::json!({
                "ok": false,
                "code": "serialize-failed",
                "message": error.to_string(),
            }),
        },
        // The same five spellings `src/main.rs` uses for stdin, so a caller that
        // switches transport does not have to learn a second error vocabulary.
        Err(error) => {
            let (code, message) = match error {
                plugin_runner::PluginError::Scrape { code, message } => (code, message),
                plugin_runner::PluginError::Manifest(message) => ("manifest".to_string(), message),
                plugin_runner::PluginError::Load(message) => ("load".to_string(), message),
                plugin_runner::PluginError::ResourceExhausted(message) => {
                    ("resource-exhausted".to_string(), message)
                }
                plugin_runner::PluginError::Trapped(message) => ("trapped".to_string(), message),
            };
            serde_json::json!({ "ok": false, "code": code, "message": message })
        }
    }
}

fn describe_value(description: &plugin_runner::PluginDescription) -> Value {
    serde_json::json!({
        "id": description.id,
        "net_allowlist": description.net_allowlist,
        "min_interval_ms": description.min_interval_ms,
        "memory_limit_bytes": description.memory_limit_bytes,
        "call_timeout_ms": description.call_timeout_ms,
        "max_concurrency": description.max_concurrency,
        "max_cache_ttl_secs": description.max_cache_ttl_secs,
    })
}

fn context_from(request: &Value) -> ScrapeContext {
    let ctx = request.get("ctx").cloned().unwrap_or_default();
    let mut context = ScrapeContext::new(
        ctx.get("scraper_name")
            .and_then(Value::as_str)
            .unwrap_or("unknown"),
    )
    .with_bypass(
        ctx.get("bypass_cache")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    )
    .with_library_root(
        ctx.get("library_root")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    context.media_type_hint = ctx
        .get("media_type_hint")
        .and_then(Value::as_str)
        .map(str::to_string);
    context
}

fn resolve_input(request: &Value) -> Option<ResolveInput> {
    let input = request.get("input")?;
    let search_name = input.get("search_name")?.as_str()?.to_string();
    let mode = match input.get("mode").and_then(Value::as_str) {
        Some("full") => ResolveMode::Full,
        _ => ResolveMode::TitleSearch,
    };
    Some(ResolveInput {
        mode,
        search_name,
        clean_title: input
            .get("clean_title")
            .and_then(Value::as_str)
            .map(str::to_string),
        code: input
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        candidate_names: input
            .get("candidate_names")
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        movie_json: input
            .get("movie_json")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// The `03 §3.1` environment, resolved once.
#[derive(Debug)]
struct Environment {
    module_id: String,
    generation: u64,
    socket: PathBuf,
    internal_token: String,
    data_dir: PathBuf,
    log_format: String,
    manifest_path: PathBuf,
    wasm_path: Option<PathBuf>,
    plugin_id: Option<String>,
}

impl Environment {
    fn read() -> Result<Self, String> {
        let data_dir = std::env::var("MT_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("data"));
        let generation = std::env::var("MT_GEN")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(1);
        let module_id =
            std::env::var("MT_MODULE_ID").unwrap_or_else(|_| "plugin-runner".to_string());
        let run_root = std::env::var("MT_RUN_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/run/mediatree"));
        let socket = std::env::var("MT_SOCKET")
            .map(PathBuf::from)
            .unwrap_or_else(|_| run_root.join(&module_id).join(format!("{generation}.sock")));
        let internal_token = std::env::var("MT_INTERNAL_TOKEN").map_err(|_| {
            "缺少 MT_INTERNAL_TOKEN（03 §3.1：supervisor 必须注入；否则 /call 无法鉴权）"
                .to_string()
        })?;
        if internal_token.trim().is_empty() {
            return Err(
                "MT_INTERNAL_TOKEN 为空（03 §3.1：supervisor 必须注入；否则 /call 无法鉴权）"
                    .to_string(),
            );
        }
        let plugin_id = std::env::var("MT_PLUGIN_ID").ok();
        let manifest_path = match std::env::var("MT_PLUGIN_MANIFEST") {
            Ok(value) => PathBuf::from(value),
            Err(_) => {
                let id = plugin_id.clone().unwrap_or_else(|| "bangumi".to_string());
                data_dir.join("plugins").join(id).join("plugin.json")
            }
        };
        Ok(Self {
            module_id,
            generation,
            socket,
            internal_token,
            data_dir,
            log_format: std::env::var("MT_LOG_FORMAT").unwrap_or_else(|_| "json".to_string()),
            manifest_path,
            wasm_path: std::env::var("MT_PLUGIN_WASM").ok().map(PathBuf::from),
            plugin_id,
        })
    }
}

/// Waits for `SIGTERM` / `SIGINT` (`04 §1`).
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let Ok(mut terminate) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        let Ok(mut interrupt) = signal(SignalKind::interrupt()) else {
            let _ = terminate.recv().await;
            return;
        };
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
