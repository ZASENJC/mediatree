//! 编译出的组件在真实 `plugin-runner` 里跑一遍，上游来自录制回放。

mod support;

use plugin_runner::net::{HttpRequest, HttpResponse, Transport};
use plugin_runner::{Manifest, PluginRunner, ResolveInput, RunnerConfig, ScrapeContext};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::{replay_key, Tape};

#[derive(Debug, Default)]
struct Replay(Mutex<Vec<String>>);

impl Transport for Replay {
    fn send(&self, request: &HttpRequest, _: u64) -> Result<HttpResponse, String> {
        let key = replay_key(&request.url);
        let response = Tape::load().get(&key).ok_or(format!("未录制：{key}"))?;
        self.0.lock().expect("lock").push(key);
        Ok(HttpResponse {
            status: response.status,
            headers: Vec::new(),
            body: response.body,
        })
    }
}

/// 缺少 `wasm32-wasip2` 目标时返回 `None`，测试明确打印跳过原因。
fn component() -> Option<Vec<u8>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let built = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "--release",
            "--target",
            "wasm32-wasip2",
        ])
        .current_dir(root)
        .status();
    if !built.is_ok_and(|status| status.success()) {
        eprintln!("SKIP: 组件编译失败，请先执行 rustup target add wasm32-wasip2");
        return None;
    }
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or(root.join("target"), PathBuf::from);
    let wasm = target.join("wasm32-wasip2/release/plugin_javdatabase.wasm");
    Some(std::fs::read(wasm).expect("组件"))
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_inside_the_plugin_runner() {
    let Some(wasm) = component() else { return };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
    let transport = Arc::new(Replay::default());
    let runner = PluginRunner::load(RunnerConfig {
        manifest: Manifest::load(&manifest).expect("清单"),
        wasm,
        cache_dir: None,
        config: BTreeMap::new(),
        transport: Some(transport.clone()),
        clock: None,
        cache_store: None,
    })
    .expect("加载组件");

    let ctx = ScrapeContext::new("javdatabase");
    let input = ResolveInput {
        mode: plugin_runner::ResolveMode::Full,
        ..ResolveInput::title_search("SSIS-001", "SSIS-001")
    };
    let started = Instant::now();
    let resolved = runner.resolve(&ctx, &input).await.expect("resolve");
    assert!(
        started.elapsed() >= Duration::from_secs(3),
        "两次请求须间隔 3 秒"
    );
    let resolved = resolved.expect("命中");
    assert_eq!(resolved["exact-match"], true);
    assert_eq!(resolved["fields"]["javdb-id"], "SSIS-001");
    assert_eq!(resolved["fields"]["cast"][0]["name"], "Sayaka Otoshiro");

    let found = runner.search(&ctx, "SSIS-001", None, 10).await;
    assert_eq!(found.expect("search")[0]["year"], 2021);
    let episodes = runner.episodes(&ctx, "SSIS-001", 1).await;
    assert!(episodes.expect("episodes").is_empty());
    assert!(runner.extras(&ctx, "images", "{}").await.is_err());
    let sent = transport.0.lock().expect("lock").len();
    assert_eq!(sent, 2, "search 命中缓存");
}
