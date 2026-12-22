//! 编译出的组件在真实 `plugin-runner` 里跑一遍，上游来自录制回放。

use mt_net::{Hop, NetError, Replay, Response, SendFuture, Transport};
use plugin_runner::{Clock, Manifest, Operation, PluginRunner, ResolveInput, ResolveMode};
use plugin_runner::{RunnerConfig, ScrapeContext, Source, SystemClock};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const SITE: &str = "www.javdatabase.com";

/// 用官网的录制回答任何主机，并记下发出的地址。
#[derive(Debug)]
struct Mirrors {
    replay: Replay,
    /// 访问前者时跳转到后者。
    redirect: Option<(&'static str, &'static str)>,
    urls: Mutex<Vec<String>>,
}

impl Mirrors {
    fn new(redirect: Option<(&'static str, &'static str)>) -> Arc<Self> {
        let tape = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/upstream");
        Arc::new(Self {
            replay: Replay::load(&tape).expect("录制"),
            redirect,
            urls: Mutex::default(),
        })
    }

    /// 上次读取之后访问过的主机。
    fn hosts(&self) -> Vec<String> {
        let urls = std::mem::take(&mut *self.urls.lock().expect("lock"));
        let host = |url: &String| url.split('/').nth(2).unwrap_or_default().to_string();
        urls.iter().map(host).collect()
    }
}

impl Transport for Mirrors {
    fn send(&self, mut hop: Hop) -> SendFuture<'_> {
        self.urls.lock().expect("lock").push(hop.url.to_string());
        let host = hop.url.host_str().unwrap_or_default();
        if let Some((_, target)) = self.redirect.filter(|(from, _)| *from == host) {
            let location = hop.url.as_str().replacen(host, target, 1);
            let response = Response {
                status: 302,
                headers: vec![("location".to_string(), location)],
                body: Vec::new().into(),
            };
            return Box::pin(async move { Ok::<_, NetError>(response) });
        }
        hop.url.set_host(Some(SITE)).expect("主机名");
        self.replay.send(hop)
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
    target.join("wasm32-wasip2/release/plugin_javdatabase.wasm")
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
        scraper_name: "javdatabase".to_string(),
        ..ScrapeContext::default()
    }
}

fn detail() -> Operation {
    Operation::Detail {
        source_id: "SSIS-001".to_string(),
        media_type: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_inside_the_plugin_runner() {
    let cache = tempfile::tempdir().expect("缓存目录");
    let transport = Mirrors::new(None);
    let mut config = config(transport.clone());
    config.cache_dir = Some(cache.path().to_path_buf());
    let runner = PluginRunner::load(config).await.expect("加载组件");
    let resolve = Operation::Resolve {
        input: ResolveInput {
            mode: ResolveMode::Full,
            search_name: "SSIS-001".to_string(),
            code: "SSIS-001".to_string(),
            ..ResolveInput::default()
        },
    };
    let started = Instant::now();
    let resolved = runner.call(&context(), resolve).await.expect("resolve");
    assert!(
        started.elapsed() >= Duration::from_secs(3),
        "两次请求须间隔 3 秒"
    );
    assert_eq!(resolved["exact-match"], true);
    assert_eq!(resolved["fields"]["javdb-id"], "SSIS-001");
    assert_eq!(resolved["fields"]["cast"][0]["name"], "Sayaka Otoshiro");

    let search = Operation::Search {
        query: "SSIS-001".to_string(),
        media_type: None,
        limit: 10,
    };
    let found = runner.call(&context(), search).await.expect("search");
    assert_eq!(found[0]["year"], 2021);
    assert_eq!(transport.hosts(), [SITE, SITE], "search 命中缓存");

    let episodes = Operation::Episodes {
        source_id: "SSIS-001".to_string(),
        season: 1,
    };
    let episodes = runner.call(&context(), episodes).await.expect("episodes");
    assert_eq!(episodes, serde_json::json!([]));
    let extras = Operation::Extras {
        kind: "images".to_string(),
        args_json: "{}".to_string(),
    };
    assert!(runner.call(&context(), extras).await.is_err());
}

/// 白名单随 `javdb_base_url` 更新：新地址放行，换掉的地址不再放行。
#[tokio::test(flavor = "multi_thread")]
async fn the_allowlist_follows_the_configured_site() {
    let (old, new) = ("old.example", "new.example");
    let transport = Mirrors::new(Some((new, old)));
    let mut config = config(transport.clone());
    config.manifest.net.min_interval_ms = 0;
    let runner = PluginRunner::load(config).await.expect("加载组件");
    let configure = |host: &str| {
        let url = format!("https://{host}");
        runner.set_config([("javdb_base_url".to_string(), url)].into());
    };

    configure(old);
    let found = runner.call(&context(), detail()).await.expect("detail");
    assert_eq!(found["javdb-id"], "SSIS-001");
    let url = found["javdb-url"].as_str().expect("地址");
    assert!(url.starts_with("https://old.example/movies/"), "{url}");
    assert_eq!(transport.hosts(), [old, old]);

    // 新地址把请求转回旧地址：第一跳发出，第二跳被拒绝。
    configure(new);
    let refused = runner.call(&context(), detail()).await;
    assert_eq!(refused.expect_err("被拒绝").code(), "upstream");
    assert!(transport.hosts().iter().all(|host| host == new));
}

/// DIFF-108：错误种类和秒数能传出组件。
#[tokio::test(flavor = "multi_thread")]
async fn failures_keep_their_kind() {
    let transport = Arc::new(Always(Mutex::new(Always::status(503))));
    let mut config = config(transport.clone());
    config.manifest.net.min_interval_ms = 0;
    let runner = PluginRunner::load(config).await.expect("加载组件");
    let refused = "Javdatabase 拒绝了访问，可能要求人机验证或限制了当前网络（upstream）";
    for (answer, expected) in [
        (Always::status(403), refused),
        (
            Always::status(429),
            "上游限流，建议 7 秒后重试（rate-limited）",
        ),
        (
            Always::status(503),
            "Javdatabase 返回状态码 503（upstream）",
        ),
        (
            Err(NetError::Timeout),
            "无法连接 Javdatabase，或响应超时（upstream）",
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

/// DIFF-059：缓存按 UTC 秒计时，正好 24 小时仍有效，超过才重新请求。
#[tokio::test(flavor = "multi_thread")]
async fn movies_are_cached_for_a_day_of_utc() {
    const TTL: u64 = 24 * 60 * 60;
    let cache = tempfile::tempdir().expect("缓存目录");
    let clock = Arc::new(Utc(AtomicU64::new(1_800_000_000)));
    let transport = Mirrors::new(None);
    let mut config = config(transport.clone());
    config.cache_dir = Some(cache.path().to_path_buf());
    config.clock = clock.clone();
    config.manifest.net.min_interval_ms = 0;
    let runner = PluginRunner::load(config).await.expect("加载组件");
    let mut sent = 0;
    for (seconds, expected) in [(0, 2), (TTL - 1, 2), (1, 2), (1, 4)] {
        clock.0.fetch_add(seconds, Ordering::SeqCst);
        let found = runner.call(&context(), detail()).await.expect("detail");
        assert_eq!(found["source-id"], "SSIS-001");
        sent += transport.hosts().len();
        assert_eq!(sent, expected);
    }
}
