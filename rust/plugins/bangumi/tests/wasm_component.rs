//! 编译出的组件在真实 `plugin-runner` 里跑一遍，上游来自录制回放。

use mt_net::{Hop, NetError, Replay, Response, SendFuture, Transport};
use plugin_runner::{Clock, Manifest, Operation, PluginRunner, ResolveInput, ResolveMode};
use plugin_runner::{RunnerConfig, ScrapeContext, Source, SystemClock};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// 回放录制并计数。
#[derive(Debug)]
struct Counted(Replay, AtomicUsize);

impl Counted {
    fn new() -> Arc<Self> {
        let tape = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/upstream");
        let replay = Replay::load(&tape).expect("录制");
        Arc::new(Self(replay, AtomicUsize::new(0)))
    }

    fn sent(&self) -> usize {
        self.1.load(Ordering::SeqCst)
    }
}

impl Transport for Counted {
    fn send(&self, hop: Hop) -> SendFuture<'_> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.send(hop)
    }
}

/// 每个请求都得到同一个回答，由测试更换。
#[derive(Debug)]
struct Always(Mutex<Result<Response, NetError>>);

impl Always {
    fn status(status: u16) -> Result<Response, NetError> {
        Ok(Response {
            status,
            headers: vec![("retry-after".to_string(), "7".to_string())],
            body: Vec::new().into(),
        })
    }

    fn answer(&self, answer: Result<Response, NetError>) {
        *self.0.lock().expect("lock") = answer;
    }
}

impl Transport for Always {
    fn send(&self, _: Hop) -> SendFuture<'_> {
        let answer = self.0.lock().expect("lock").clone();
        Box::pin(async move { answer })
    }
}

/// 由测试拨动的 UTC 秒数。
#[derive(Debug)]
struct Utc(AtomicU64);

impl Clock for Utc {
    fn now(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// 编译本插件，返回组件的路径。
fn component() -> PathBuf {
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
    target.join("wasm32-wasip2/release/plugin_bangumi.wasm")
}

/// 内置插件，不带缓存；用例按需改字段。
fn config(transport: Arc<dyn Transport>) -> RunnerConfig {
    static COMPONENT: OnceLock<PathBuf> = OnceLock::new();
    let component = COMPONENT.get_or_init(component);
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
    let (manifest, wasm) = Manifest::open(&manifest, Some(component)).expect("清单");
    RunnerConfig {
        manifest,
        wasm,
        source: Source::Builtin,
        cache_dir: None,
        transport,
        clock: Arc::new(SystemClock),
    }
}

fn context() -> ScrapeContext {
    ScrapeContext {
        scraper_name: "bangumi".to_string(),
        ..ScrapeContext::default()
    }
}

fn detail() -> Operation {
    Operation::Detail {
        source_id: "515759".to_string(),
        media_type: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_inside_the_plugin_runner() {
    let transport = Counted::new();
    let runner = PluginRunner::load(config(transport.clone())).await;
    let runner = runner.expect("加载组件");
    let resolve = Operation::Resolve {
        input: ResolveInput {
            mode: ResolveMode::Full,
            search_name: "Sousou no Frieren".to_string(),
            ..ResolveInput::default()
        },
    };
    let resolved = runner.call(&context(), resolve).await.expect("resolve");
    assert_eq!(resolved["search-match-passed"], true);
    assert_eq!(resolved["fields"]["source-id"], "515759");
    assert_eq!(transport.sent(), 2);
}

/// DIFF-108：错误种类和秒数能传出组件。
#[tokio::test(flavor = "multi_thread")]
async fn failures_keep_their_kind() {
    let transport = Arc::new(Always(Mutex::new(Always::status(503))));
    let runner = PluginRunner::load(config(transport.clone())).await;
    let runner = runner.expect("加载组件");
    let refused = "Bangumi 拒绝了访问，可能要求人机验证或限制了当前网络（upstream）";
    for (answer, expected) in [
        (Always::status(403), refused),
        (
            Always::status(429),
            "上游限流，建议 7 秒后重试（rate-limited）",
        ),
        (Always::status(503), "Bangumi 返回状态码 503（upstream）"),
        (
            Err(NetError::Timeout),
            "无法连接 Bangumi，或响应超时（upstream）",
        ),
    ] {
        transport.answer(answer);
        let error = runner.call(&context(), detail()).await;
        assert_eq!(error.expect_err("失败").to_string(), expected);
    }
    transport.answer(Always::status(404));
    let missing = runner.call(&context(), detail()).await;
    assert!(missing.expect("没有这一部").is_null());
}

/// DIFF-059：缓存按 UTC 秒计时，正好 168 小时仍有效，超过才重新请求。
#[tokio::test(flavor = "multi_thread")]
async fn details_are_cached_for_a_week_of_utc() {
    const TTL: u64 = 168 * 60 * 60;
    let cache = tempfile::tempdir().expect("缓存目录");
    let clock = Arc::new(Utc(AtomicU64::new(1_800_000_000)));
    let transport = Counted::new();
    let mut config = config(transport.clone());
    config.cache_dir = Some(cache.path().to_path_buf());
    config.clock = clock.clone();
    let runner = PluginRunner::load(config).await.expect("加载组件");
    for (seconds, expected) in [(0, 1), (TTL - 1, 1), (1, 1), (1, 2)] {
        clock.0.fetch_add(seconds, Ordering::SeqCst);
        let found = runner.call(&context(), detail()).await.expect("detail");
        assert_eq!(found["source-id"], "515759");
        assert_eq!(transport.sent(), expected);
    }
}
