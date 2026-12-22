//! 路由登记、模块间接口、panic 与流式响应的在途计数，以及独立进程的退出码。

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use futures_util::StreamExt as _;
use sdk::testkit::TestWorld;
use sdk::{Module, ModuleManifest, ModuleRoutes, Platform, Routes, Sdk};
use serde_json::json;
use tower::ServiceExt as _;

struct Probe {
    manifest: ModuleManifest,
    internal: &'static str,
}

impl Probe {
    fn new(_platform: Platform) -> Self {
        let routes: Vec<_> = ["panic", "stream"]
            .iter()
            .map(|name| {
                json!({ "id": format!("probe.{name}"), "method": "GET", "auth": "app",
                    "path": format!("/api/probe/{name}"), "timeout_ms": 0, "stream": true })
            })
            .collect();
        let mut manifest: serde_json::Value =
            serde_json::from_str(include_str!("../examples/labels/module.json")).unwrap();
        manifest["id"] = json!("probe");
        manifest["entry"] = json!("bin/mod-probe");
        manifest["routes"] = json!(routes);
        manifest["config_keys"] = json!(["greeting"]);
        Self {
            manifest: ModuleManifest::from_json(&manifest.to_string()).unwrap(),
            internal: "/internal/probe/greeting",
        }
    }
}

impl Module for Probe {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("probe.panic", || async {
                if true {
                    panic!("boom");
                }
            })
            .add("probe.stream", endless)
            .internal(self.internal, get(internal))
            .finish()
    }
}

async fn endless() -> Response {
    let chunks = futures_util::stream::repeat_with(|| Ok::<_, std::io::Error>(Bytes::from("x")));
    sdk::web::stream(
        "video/mp4",
        chunks.take(3).chain(futures_util::stream::pending()),
    )
}

async fn internal(State(module): State<Arc<Probe>>) -> String {
    module.manifest.id.clone()
}

#[tokio::test]
async fn a_panicking_handler_answers_the_python_500() {
    let world = TestWorld::new("probe").await;
    let app = world.mount(Probe::new).await;
    let reply = app.get("/api/probe/panic").await;
    assert_eq!(reply.status, 500);
    assert_eq!(reply.text(), r#"{"detail":"Internal Server Error"}"#);
    assert_eq!(app.sdk().drain_registry().inflight(), 0);
}

#[tokio::test]
async fn a_streaming_response_counts_as_in_flight_until_it_ends() {
    let world = TestWorld::new("probe").await;
    let app = world.mount(Probe::new).await;
    let mounted = app.sdk().mount();
    let request = Request::get("/api/probe/stream")
        .header("x-mt-internal-token", mounted.token().expose())
        .header("x-mt-auth", "app");
    let response = mounted
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.headers()["content-type"], "video/mp4");
    let mut body = response.into_body().into_data_stream();
    assert_eq!(body.next().await.unwrap().unwrap(), "x");
    assert_eq!(app.sdk().drain_registry().inflight(), 1);
    drop(body);
    assert_eq!(app.sdk().drain_registry().inflight(), 0);
}

#[tokio::test]
async fn internal_routes_need_the_token_but_no_manifest_entry() {
    let world = TestWorld::new("probe").await;
    let app = world.mount(Probe::new).await;
    assert_eq!(app.get("/internal/probe/greeting").await.text(), "probe");
    let request = Request::get("/internal/probe/greeting")
        .body(Body::empty())
        .unwrap();
    let response = app.sdk().mount().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    for taken in ["/internal/drain", "/internal/health/x", "/api/hidden"] {
        let module = Probe {
            internal: taken,
            ..Probe::new(world.platform())
        };
        let error = Sdk::with_platform(Arc::new(module), world.platform()).unwrap_err();
        assert_eq!(error.code(), "reserved_path", "{taken}");
    }
}

#[tokio::test]
async fn readiness_waits_for_the_configuration() {
    let world = TestWorld::new("probe").await;
    world.host().set_config("greeting", json!("你好"));
    world.host().set_down(true);
    let sdk = Sdk::with_platform(Arc::new(Probe::new(world.platform())), world.platform()).unwrap();
    let config = sdk.platform().config().clone();
    let activate = sdk.activate();
    tokio::pin!(activate);
    let early = tokio::time::timeout(Duration::from_millis(200), &mut activate).await;
    assert!(early.is_err() && !sdk.handle().is_ready());
    world.host().set_down(false);
    let _watch = activate.await;
    assert!(sdk.handle().is_ready());
    assert_eq!(config.snapshot().string("greeting"), Some("你好"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_process_reports_how_it_ended() {
    let args = ["--exact", "module_process", "--ignored", "--nocapture"];
    let program = std::env::current_exe().unwrap();
    let world = TestWorld::new("probe").await.with_args(&args);
    let mut process = world.spawn(&program, 1);
    process.wait_ready().await;
    // 没发完的流不会拖住退出，host 只等两秒。
    let request = Request::get("/api/probe/stream").header("x-mt-auth", "app");
    let request = request.body(Body::empty()).unwrap();
    let streaming = process.client().send(request).await.unwrap();
    let started = std::time::Instant::now();
    assert!(process.terminate().await.success(), "{}", process.logs());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    drop(streaming);

    let world = TestWorld::new("other").await.with_args(&args);
    let mut process = world.spawn(&program, 1);
    assert!(!process.wait_exit().await.success());
    assert!(
        process.logs().contains("module.json says `probe`"),
        "{}",
        process.logs()
    );
}

#[test]
#[ignore = "由 the_process_reports_how_it_ended 作为独立进程拉起"]
fn module_process() -> ExitCode {
    sdk::run_module(|platform| async move { Ok::<_, String>(Probe::new(platform)) })
}
