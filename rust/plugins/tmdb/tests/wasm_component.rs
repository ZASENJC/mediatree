//! 编译出的组件在真实 `plugin-runner` 里跑一遍，上游来自录制回放。

mod support;

use plugin_runner::net::{HttpRequest, HttpResponse, Transport};
use plugin_runner::{Manifest, PluginRunner, ResolveInput, RunnerConfig, ScrapeContext};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use support::{replay_key, Tape};

#[derive(Debug, Default)]
struct Replay(Mutex<Vec<String>>);

impl Transport for Replay {
    fn send(&self, request: &HttpRequest, _: u64) -> Result<HttpResponse, String> {
        let key = replay_key(&request.url);
        let token = ("Authorization".to_string(), "Bearer test-token".to_string());
        assert!(request.headers.contains(&token));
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
    let wasm = target.join("wasm32-wasip2/release/plugin_tmdb.wasm");
    Some(std::fs::read(wasm).expect("组件"))
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_inside_the_plugin_runner() {
    let Some(wasm) = component() else { return };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
    let transport = Arc::new(Replay::default());
    let token = ("tmdb_access_token".to_string(), "test-token".to_string());
    let runner = PluginRunner::load(RunnerConfig {
        manifest: Manifest::load(&manifest).expect("清单"),
        wasm,
        cache_dir: None,
        config: [token].into(),
        transport: Some(transport.clone()),
        clock: None,
        cache_store: None,
    })
    .expect("加载组件");

    let movie = ScrapeContext::new("tmdb_movie");
    let found = runner
        .search(&movie, "Dune", None, 2)
        .await
        .expect("search");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0]["source-id"], "438631");

    let input = ResolveInput::title_search("The Matrix tt0133093", "");
    let input = ResolveInput {
        mode: plugin_runner::ResolveMode::Full,
        ..input
    };
    let resolved = runner.resolve(&movie, &input).await.expect("resolve");
    let resolved = resolved.expect("命中");
    assert_eq!(resolved["exact-match"], true);
    assert_eq!(resolved["fields"]["title"], "黑客帝国");
    assert_eq!(resolved["fields"]["cast"][0]["person-id"], "6384");

    let tv = ScrapeContext::new("tmdb_tv");
    let episodes = runner.episodes(&tv, "1399", 1).await.expect("episodes");
    assert_eq!(episodes.len(), 10);
    assert_eq!(episodes[0]["title"], "凛冬将至");

    let args = r#"{"tmdb_id": 1399, "media_type": "tv"}"#;
    let images: Value = runner.extras(&tv, "images", args).await.expect("extras");
    assert_eq!(images["logos"].as_array().map(Vec::len), Some(26));
    assert!(runner.extras(&tv, "unknown", "{}").await.is_err());

    let sent = transport.0.lock().expect("lock").len();
    assert_eq!(sent, 1 + 2 + 11 + 1, "find 与详情、整季与 10 集");
}
