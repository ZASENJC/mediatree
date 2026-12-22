//! Real plugins, a scripted upstream and a clock that tests can move.
#![allow(dead_code)] // each test binary uses its own part

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use mt_net::{Hop, NetError, Response, SendFuture, Transport};
use plugin_runner::{
    Clock, Manifest, Operation, PluginError, PluginRunner, RunnerConfig, ScrapeContext, Source,
};
use serde_json::Value;

pub fn repo_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join(relative)
        .canonicalize()
        .unwrap()
}

/// Builds the plugin in `rust/plugins/<name>` and returns its component.
///
/// The path comes from cargo's own output, because `CARGO_TARGET_DIR` moves it.
fn build(name: &str) -> PathBuf {
    let output = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "--release",
            "--target",
            "wasm32-wasip2",
        ])
        .arg("--message-format=json")
        .current_dir(repo_path("rust/plugins").join(name))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cannot build {name}; is the wasm32-wasip2 target installed?\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|message| message["filenames"].as_array().cloned())
        .flatten()
        .filter_map(|file| file.as_str().map(PathBuf::from))
        .rfind(|file| file.extension().is_some_and(|it| it == "wasm"))
        .expect("cargo reported no component")
}

/// The manifest and component of the example plugin, whose behaviour its README lists.
pub fn hello() -> (PathBuf, PathBuf) {
    static COMPONENT: OnceLock<PathBuf> = OnceLock::new();
    let component = COMPONENT.get_or_init(|| build("examples/hello-scraper"));
    let manifest = repo_path("rust/plugins/examples/hello-scraper/plugin.json");
    (manifest, component.clone())
}

pub fn bangumi() -> (PathBuf, PathBuf) {
    static COMPONENT: OnceLock<PathBuf> = OnceLock::new();
    let component = COMPONENT.get_or_init(|| build("bangumi"));
    (
        repo_path("rust/plugins/bangumi/plugin.json"),
        component.clone(),
    )
}

/// The example plugin as a third-party plugin without a cache, ready to be changed.
pub fn config(transport: Arc<dyn Transport>) -> RunnerConfig {
    let (manifest, component) = hello();
    let (manifest, wasm) = Manifest::open(&manifest, Some(&component)).unwrap();
    RunnerConfig {
        manifest,
        wasm,
        source: Source::ThirdParty,
        cache_dir: None,
        transport,
        clock: Arc::new(FakeClock::default()),
    }
}

pub fn search(query: &str) -> Operation {
    Operation::Search {
        query: query.to_string(),
        media_type: None,
        limit: 1,
    }
}

/// Runs a query the example plugin answers through its error message.
pub async fn report(runner: &PluginRunner, query: &str) -> String {
    report_with(runner, &ScrapeContext::default(), query).await
}

pub async fn report_with(runner: &PluginRunner, context: &ScrapeContext, query: &str) -> String {
    match runner.call(context, search(query)).await {
        Err(PluginError::Scrape { message, .. }) => message,
        other => panic!("{query}: {other:?}"),
    }
}

pub fn strings<const N: usize>(pairs: [(&str, &str); N]) -> BTreeMap<String, String> {
    pairs
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .into()
}

/// Answers every request alike, after `delay`, and records what was sent.
#[derive(Debug, Default)]
pub struct Upstream {
    pub delay: Duration,
    /// Host names answered with a redirect to the given address.
    pub redirects: BTreeMap<String, String>,
    /// Answers with the number of the request instead of `hi`.
    pub numbered: bool,
    pub hops: Mutex<Vec<Hop>>,
}

impl Upstream {
    pub fn slow(delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            delay,
            ..Self::default()
        })
    }

    pub fn urls(&self) -> Vec<String> {
        let hops = self.hops.lock().unwrap();
        hops.iter().map(|hop| hop.url.to_string()).collect()
    }
}

impl Transport for Upstream {
    fn send(&self, hop: Hop) -> SendFuture<'_> {
        let target = self.redirects.get(hop.url.host_str().unwrap()).cloned();
        let mut hops = self.hops.lock().unwrap();
        hops.push(hop);
        let body = if self.numbered {
            hops.len().to_string()
        } else {
            "hi".to_string()
        };
        drop(hops);
        let response = Response {
            status: if target.is_some() { 302 } else { 200 },
            headers: target
                .map(|url| ("location".to_string(), url))
                .into_iter()
                .collect(),
            body: body.into(),
        };
        Box::pin(async move {
            tokio::time::sleep(self.delay).await;
            Ok::<_, NetError>(response)
        })
    }
}

#[derive(Debug, Default)]
pub struct FakeClock(AtomicU64);

impl FakeClock {
    pub fn advance(&self, seconds: u64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}
