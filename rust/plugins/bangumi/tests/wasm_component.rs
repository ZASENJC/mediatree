//! 编译出的组件在真实 `plugin-runner` 里跑一遍，上游来自录制回放。

mod support;

use plugin_runner::net::{HttpRequest, HttpResponse, Transport};
use plugin_runner::{Manifest, PluginRunner, ResolveInput, RunnerConfig, ScrapeContext};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use support::{canonical_request_key, Tape};

#[derive(Debug, Default)]
struct Replay(Mutex<Vec<String>>);

impl Transport for Replay {
    fn send(&self, request: &HttpRequest, _: u64) -> Result<HttpResponse, String> {
        let key = canonical_request_key(&request.url);
        let response = Tape::load()
            .get(&key)
            .cloned()
            .ok_or(format!("未录制：{key}"))?;
        self.0.lock().expect("lock").push(key);
        Ok(HttpResponse {
            status: response.status,
            headers: Vec::new(),
            body: response.body,
        })
    }
}

fn component() -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let status = Command::new(env!("CARGO"))
        .args(["build", "--locked", "--release"])
        .args(["--target", "wasm32-wasip2"])
        .current_dir(root)
        .status()
        .expect("cargo");
    assert!(
        status.success(),
        "编译失败；缺目标时执行 rustup target add wasm32-wasip2"
    );
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or(root.join("target"), PathBuf::from);
    std::fs::read(target.join("wasm32-wasip2/release/plugin_bangumi.wasm")).expect("组件")
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_inside_the_plugin_runner() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
    let transport = Arc::new(Replay::default());
    let runner = PluginRunner::load(RunnerConfig {
        manifest: Manifest::load(&manifest).expect("清单"),
        wasm: component(),
        cache_dir: None,
        config: BTreeMap::new(),
        transport: Some(transport.clone()),
        clock: None,
        cache_store: None,
    })
    .expect("加载组件");

    let ctx = ScrapeContext::new("bangumi");
    let input = ResolveInput {
        mode: plugin_runner::ResolveMode::Full,
        ..ResolveInput::title_search("Sousou no Frieren", "")
    };
    let resolved = runner.resolve(&ctx, &input).await.expect("resolve");
    let resolved = resolved.expect("命中");
    assert_eq!(resolved["search-match-passed"], true);
    assert_eq!(resolved["fields"]["source-id"], "515759");
    assert_eq!(transport.0.lock().expect("lock").len(), 2);
}
