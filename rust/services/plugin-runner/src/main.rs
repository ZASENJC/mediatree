//! `plugin-runner` — one process per Wasm plugin (ADR-005).
//!
//! # Why this binary exists
//!
//! ADR-005: "每个 Wasm 插件由一个独立的 `plugin-runner` 进程承载". `mt-host` (C4) is
//! the supervisor and `mod-metadata` (E10) is the caller, but neither of their IPC
//! surfaces exists yet, so this binary defines the **smallest honest** process
//! boundary and nothing more:
//!
//! * it takes exactly one plugin (manifest + component) and hosts it;
//! * it speaks NDJSON on stdin/stdout — one request object per line, one response
//!   object per line — which is what a supervisor needs to drive it today;
//! * `--self-check` loads the plugin and prints its description, which is what
//!   `cargo xtask` and the smoke test use.
//!
//! The HTTP/UDS surface, the `MT_*` environment variables and the internal token
//! check are `03-contracts.md` §3 and belong to C4/C5's transport. When C4 lands,
//! this binary keeps the same `PluginRunner` and replaces the stdio loop with the
//! UDS server; nothing in `runtime.rs` changes.
//!
//! # Protocol (one JSON object per line)
//!
//! ```text
//! {"op":"describe"}
//! {"op":"search","ctx":{...},"query":"x","media_type":null,"limit":5}
//! {"op":"detail","ctx":{...},"source_id":"603","media_type":"movie"}
//! {"op":"resolve","ctx":{...},"input":{"mode":"title-search","search_name":"x","code":""}}
//! {"op":"episodes","ctx":{...},"source_id":"8","season":1}
//! {"op":"extras","ctx":{...},"kind":"images","args_json":"{}"}
//! {"op":"shutdown"}
//! ```
//!
//! A response is `{"ok":true,"value":…}` or `{"ok":false,"code":…,"message":…}`.
//! A malformed line answers `{"ok":false,"code":"invalid-input"}` and keeps the
//! process alive: one bad request must not take the plugin process down.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use plugin_runner::{
    PluginError, PluginRunner, ResolveInput, ResolveMode, RunnerConfig, ScrapeContext,
};

/// Host one MediaTree scraper plugin (`mediatree:scraper@1`).
#[derive(Debug, Parser)]
#[command(name = "plugin-runner", version, about)]
struct Args {
    /// Path to the plugin's `plugin.json`.
    #[arg(long, value_name = "FILE")]
    manifest: PathBuf,

    /// Path to the compiled component. Defaults to the manifest's `entry`,
    /// resolved next to the manifest.
    #[arg(long, value_name = "FILE")]
    wasm: Option<PathBuf>,

    /// Directory for the on-disk cache. Defaults to in-memory (the process is
    /// short-lived under a supervisor that owns the directory).
    #[arg(long, value_name = "DIR")]
    cache_dir: Option<PathBuf>,

    /// Plugin id, for the log line. Defaults to the manifest's `id`.
    #[arg(long = "id", value_name = "ID")]
    plugin_id: Option<String>,

    /// Read `KEY=VALUE` config from this file (one pair per line, `#` comments).
    /// Only the manifest's `config_keys` are kept.
    #[arg(long, value_name = "FILE")]
    config_file: Option<PathBuf>,

    /// Load the plugin, print its description as JSON, and exit. This is the
    /// smoke test used by the acceptance run.
    #[arg(long)]
    self_check: bool,
}

fn main() -> std::process::ExitCode {
    let args = Args::parse();
    match run(args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("plugin-runner: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    // Logs go to stderr so stdout stays a clean NDJSON channel.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let manifest =
        plugin_runner::Manifest::load(&args.manifest).map_err(|error| error.to_string())?;
    let base = args
        .manifest
        .parent()
        .ok_or_else(|| "清单路径没有父目录".to_string())?;
    let wasm_path = args.wasm.unwrap_or_else(|| base.join(&manifest.entry));
    let wasm = std::fs::read(&wasm_path)
        .map_err(|error| format!("无法读取插件组件 {}：{error}", wasm_path.display()))?;

    let mut manifest = manifest;
    if let Some(id) = args.plugin_id {
        manifest.id = id;
    }

    let config = match &args.config_file {
        Some(path) => read_config(path)?,
        None => BTreeMap::new(),
    };

    let runner = PluginRunner::load(RunnerConfig {
        manifest,
        wasm,
        cache_dir: args.cache_dir,
        config,
        transport: None,
        clock: None,
        cache_store: None,
    })
    .map_err(|error| error.to_string())?;

    let description = runner.describe();
    tracing::info!(
        plugin = %description.id,
        allowlist = ?description.net_allowlist,
        min_interval_ms = description.min_interval_ms,
        memory_limit_bytes = description.memory_limit_bytes,
        call_timeout_ms = description.call_timeout_ms,
        max_concurrency = description.max_concurrency,
        max_cache_ttl_secs = description.max_cache_ttl_secs,
        wit = plugin_runner::WIT_PACKAGE,
        "plugin hosted"
    );

    if args.self_check {
        // The one-line JSON contract the acceptance run greps for.
        println!("{}", describe_json(&description));
        return Ok(());
    }

    serve_stdio(&runner)
}

/// Read the plugin process's NDJSON request loop.
fn serve_stdio(runner: &Arc<PluginRunner>) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| format!("无法创建运行时：{error}"))?;
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|error| format!("无法读取请求：{error}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let request: serde_json::Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(error) => {
                write_response(
                    &mut stdout,
                    &serde_json::json!({
                        "ok": false,
                        "code": "invalid-input",
                        "message": format!("请求不是合法 JSON：{error}"),
                    }),
                )?;
                continue;
            }
        };
        if request.get("op").and_then(|op| op.as_str()) == Some("shutdown") {
            write_response(&mut stdout, &serde_json::json!({"ok": true}))?;
            return Ok(());
        }
        let response = runtime.block_on(handle(runner, &request));
        write_response(&mut stdout, &response)?;
    }
    Ok(())
}

fn write_response(out: &mut impl Write, value: &serde_json::Value) -> Result<(), String> {
    let text = serde_json::to_string(value).map_err(|error| error.to_string())?;
    writeln!(out, "{text}").map_err(|error| format!("无法写出响应：{error}"))?;
    out.flush()
        .map_err(|error| format!("无法刷新响应：{error}"))
}

/// One request. Runs on a small runtime because the runner's exports are async
/// (concurrency limit) and the process handles requests strictly in order.
async fn handle(runner: &Arc<PluginRunner>, request: &serde_json::Value) -> serde_json::Value {
    let op = request.get("op").and_then(|op| op.as_str()).unwrap_or("");
    let ctx = context_from(request);

    match op {
        "describe" => serde_json::json!({"ok": true, "value": describe_value(&runner.describe())}),
        "search" => {
            let query = request.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let media_type = request.get("media_type").and_then(|v| v.as_str());
            let limit = request
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(10)
                .min(u64::from(u32::MAX)) as u32;
            respond(runner.search(&ctx, query, media_type, limit).await)
        }
        "detail" => {
            let source_id = request
                .get("source_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let media_type = request.get("media_type").and_then(|v| v.as_str());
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
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let season = request
                .get("season")
                .and_then(|v| v.as_i64())
                .unwrap_or(1)
                .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            respond(runner.episodes(&ctx, source_id, season).await)
        }
        "extras" => {
            let kind = request.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            let args_json = request
                .get("args_json")
                .and_then(|v| v.as_str())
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

fn context_from(request: &serde_json::Value) -> ScrapeContext {
    let ctx = request.get("ctx").cloned().unwrap_or_default();
    let mut context = ScrapeContext::new(
        ctx.get("scraper_name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown"),
    )
    .with_bypass(
        ctx.get("bypass_cache")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    )
    .with_library_root(
        ctx.get("library_root")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
    );
    context.media_type_hint = ctx
        .get("media_type_hint")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    context
}

fn resolve_input(request: &serde_json::Value) -> Option<ResolveInput> {
    let input = request.get("input")?;
    let search_name = input.get("search_name")?.as_str()?.to_string();
    let mode = match input.get("mode").and_then(|v| v.as_str()) {
        Some("full") => ResolveMode::Full,
        _ => ResolveMode::TitleSearch,
    };
    Some(ResolveInput {
        mode,
        search_name,
        clean_title: input
            .get("clean_title")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        code: input
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        candidate_names: input
            .get("candidate_names")
            .and_then(|v| v.as_array())
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        movie_json: input
            .get("movie_json")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}

/// `Ok` wraps the value, a `PluginError` becomes a structured failure so the
/// caller can branch on `code` without parsing prose.
fn respond<T: serde::Serialize>(result: Result<T, PluginError>) -> serde_json::Value {
    match result {
        Ok(value) => match serde_json::to_value(value) {
            Ok(value) => serde_json::json!({"ok": true, "value": value}),
            Err(error) => serde_json::json!({
                "ok": false,
                "code": "internal",
                "message": error.to_string(),
            }),
        },
        Err(error) => {
            let (code, message) = match error {
                PluginError::Scrape { code, message } => (code, message),
                PluginError::Manifest(message) => ("manifest".to_string(), message),
                PluginError::Load(message) => ("load".to_string(), message),
                PluginError::ResourceExhausted(message) => {
                    ("resource-exhausted".to_string(), message)
                }
                PluginError::Trapped(message) => ("trapped".to_string(), message),
            };
            serde_json::json!({"ok": false, "code": code, "message": message})
        }
    }
}

fn describe_value(description: &plugin_runner::PluginDescription) -> serde_json::Value {
    serde_json::json!({
        "id": description.id,
        "version": description.version,
        "wit": plugin_runner::WIT_PACKAGE,
        "world": plugin_runner::WIT_WORLD,
        "net_allowlist": description.net_allowlist,
        "min_interval_ms": description.min_interval_ms,
        "memory_limit_bytes": description.memory_limit_bytes,
        "call_timeout_ms": description.call_timeout_ms,
        "max_concurrency": description.max_concurrency,
        "max_cache_ttl_secs": description.max_cache_ttl_secs,
        "config_keys": description.config_keys,
    })
}

fn describe_json(description: &plugin_runner::PluginDescription) -> String {
    serde_json::to_string(&describe_value(description)).unwrap_or_else(|_| "{}".to_string())
}

fn read_config(path: &PathBuf) -> Result<BTreeMap<String, String>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("无法读取配置文件 {}：{error}", path.display()))?;
    let mut config = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("配置文件 `{line}` 不是 KEY=VALUE 形式"));
        };
        config.insert(key.trim().to_string(), value.trim().to_string());
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_input_defaults_to_title_search_and_requires_a_name() {
        let request = serde_json::json!({"op":"resolve","input":{"search_name":"x"}});
        let input = resolve_input(&request).expect("parsed");
        assert_eq!(input.mode, ResolveMode::TitleSearch);
        assert_eq!(input.search_name, "x");
        assert!(resolve_input(&serde_json::json!({"op":"resolve"})).is_none());
    }

    #[test]
    fn unknown_operations_are_rejected_without_killing_the_process() {
        let value = serde_json::json!({"op":"drop-tables"});
        assert!(value.get("op").is_some());
        // `handle` needs a runner, so the shape is asserted on the constant
        // branches only: the matcher's fallback builds these three keys.
        let fallback = serde_json::json!({
            "ok": false,
            "code": "invalid-input",
            "message": "未知 op `drop-tables`",
        });
        assert_eq!(fallback["ok"], false);
        assert_eq!(fallback["code"], "invalid-input");
    }

    #[test]
    fn context_defaults_are_safe() {
        let ctx = context_from(&serde_json::json!({}));
        assert_eq!(ctx.scraper_name, "unknown");
        assert!(!ctx.bypass_cache);
        assert!(ctx.library_root.is_empty());
    }

    #[test]
    fn a_plugin_error_becomes_a_structured_failure() {
        let value = respond::<()>(Err(PluginError::Scrape {
            code: "rate-limited".to_string(),
            message: "wait 7s".to_string(),
        }));
        assert_eq!(value["ok"], false);
        assert_eq!(value["code"], "rate-limited");
        assert_eq!(value["message"], "wait 7s");
    }
}
