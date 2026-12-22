//! Runs a plugin over stdin and stdout, one JSON object per line; see the crate README.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use plugin_runner::{one_line, wire, Manifest, PluginRunner, RunnerConfig, Source, SystemClock};
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "plugin-runner", version, about)]
struct Args {
    /// The plugin's `plugin.json`
    #[arg(long, value_name = "FILE")]
    manifest: PathBuf,
    /// The compiled component, instead of the manifest's `entry`
    #[arg(long, value_name = "FILE")]
    wasm: Option<PathBuf>,
    /// Where to keep the cache; without it nothing is cached
    #[arg(long, value_name = "DIR")]
    cache_dir: Option<PathBuf>,
    /// Replaces the manifest's `id`
    #[arg(long, value_name = "ID")]
    id: Option<String>,
    /// `KEY=VALUE` lines the plugin may read through `config-get`
    #[arg(long, value_name = "FILE")]
    config_file: Option<PathBuf>,
    /// Treat the plugin as one shipped with the application
    #[arg(long)]
    builtin: bool,
    /// Print the plugin's description and exit
    #[arg(long)]
    self_check: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Args::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("plugin-runner: {}", one_line(&error));
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<(), String> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let (mut manifest, wasm) =
        Manifest::open(&args.manifest, args.wasm.as_deref()).map_err(|error| error.to_string())?;
    if let Some(id) = args.id {
        manifest.set_id(id).map_err(|error| error.to_string())?;
    }
    let runner = PluginRunner::load(RunnerConfig {
        manifest,
        wasm,
        source: if args.builtin {
            Source::Builtin
        } else {
            Source::ThirdParty
        },
        cache_dir: args.cache_dir,
        transport: mt_net::transport_from_env().map_err(|error| error.to_string())?,
        clock: Arc::new(SystemClock),
    })
    .await
    .map_err(|error| error.to_string())?;
    if let Some(path) = &args.config_file {
        runner.set_config(read_config(path)?);
    }
    if args.self_check {
        let description = serde_json::to_string(&runner.describe());
        println!("{}", description.map_err(|error| error.to_string())?);
        return Ok(());
    }
    serve(&runner).await.map_err(|error| error.to_string())
}

async fn serve(runner: &PluginRunner) -> std::io::Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let request = serde_json::from_str::<serde_json::Value>(&line);
        if matches!(&request, Ok(request) if request["op"] == "shutdown") {
            return respond(r#"{"ok":true}"#);
        }
        let result = match request {
            Ok(request) => wire::answer(runner, request).await,
            Err(error) => Err(wire::invalid(format!("请求不是合法 JSON：{error}"))),
        };
        respond(&wire::envelope(result))?;
    }
    Ok(())
}

/// JSON the plugin wrote itself may span lines; inside a string a line break is escaped.
fn respond(reply: &str) -> std::io::Result<()> {
    let reply = reply.replace(['\n', '\r'], " ");
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{reply}")?;
    stdout.flush()
}

fn read_config(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let failed = |reason: String| format!("无法读取配置文件 {}：{reason}", path.display());
    let file = std::fs::File::open(path).map_err(|error| failed(error.to_string()))?;
    let mut config = BTreeMap::new();
    for (number, line) in std::io::BufReader::new(file).lines().enumerate() {
        let line = line.map_err(|error| failed(error.to_string()))?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // The line itself may be a credential.
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| failed(format!("第 {} 行不是 KEY=VALUE", number + 1)))?;
        config.insert(key.trim().to_string(), value.trim().to_string());
    }
    Ok(config)
}
