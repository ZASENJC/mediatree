//! The real program against a site on this machine. Only an `online` build can connect:
//! `cargo test -p plugin-runner --features online --test online`.
#![cfg(feature = "online")]

mod support;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use sdk::testkit::{ModuleProcess, TestWorld};
use serde_json::{json, Value};
use tokio::net::TcpListener;

/// A site that accepts connections and never answers, and how many it accepted.
async fn silent_site() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&accepted);
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            open.push(stream);
        }
    });
    (port, accepted)
}

/// The example plugin, which may contact only `127.0.0.1:<port>`.
async fn world(directory: &Path, port: u16, origin: &str) -> TestWorld {
    let (manifest, component) = support::hello();
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(manifest).unwrap()).unwrap();
    manifest["permissions"]["net"] = json!([format!("127.0.0.1:{port}")]);
    let file = directory.join("plugin.json");
    std::fs::write(&file, manifest.to_string()).unwrap();
    TestWorld::new("plugin-hello")
        .await
        .with_env("MT_PLUGIN_ID", "hello")
        .with_env("MT_PLUGIN_MANIFEST", file)
        .with_env("MT_PLUGIN_WASM", component)
        .with_env("MT_PLUGIN_ORIGIN", origin)
}

/// What the plugin was told about its request to the site, and after how long.
async fn fetch(module: &ModuleProcess, port: u16) -> (String, f64) {
    let query = format!("http:http://127.0.0.1:{port}/");
    let body = json!({ "op": "search", "query": query, "limit": 1 });
    let request = Request::post("/internal/scraper/call")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()));
    let started = Instant::now();
    let answer = module.send(request.unwrap()).await.json();
    let message = answer["message"].as_str().unwrap().to_string();
    (message, started.elapsed().as_secs_f64())
}

/// DIFF-143
#[tokio::test(flavor = "multi_thread")]
async fn a_request_gives_up_when_the_user_says_so_without_a_restart() {
    let directory = tempfile::tempdir().unwrap();
    let (port, _) = silent_site().await;
    let world = world(directory.path(), port, "builtin").await;
    let set = |seconds: f64| {
        let host = world.host();
        host.set_config(plugin_runner::TIMEOUT_KEY, json!(seconds));
    };
    set(1.0);
    let mut module = world.spawn(env!("CARGO_BIN_EXE_mt-plugin-runner"), 1);
    module.wait_ready().await;
    let (message, waited) = fetch(&module, port).await;
    let expected = format!("主机 `127.0.0.1:{port}` 没有及时响应，请检查网络连接");
    assert_eq!(message, format!("fetch-error: {expected}"));
    assert!((1.0..2.5).contains(&waited), "{waited}");

    set(3.0);
    // The change arrives a moment later.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (_, waited) = fetch(&module, port).await;
    assert!((3.0..4.5).contains(&waited), "{waited}\n{}", module.logs());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_uploaded_plugin_never_reaches_the_site_it_lists_on_this_machine() {
    let directory = tempfile::tempdir().unwrap();
    let (port, accepted) = silent_site().await;
    let world = world(directory.path(), port, "uploaded").await;
    let mut module = world.spawn(env!("CARGO_BIN_EXE_mt-plugin-runner"), 1);
    module.wait_ready().await;
    let (message, _) = fetch(&module, port).await;
    assert!(message.contains("上传的插件不允许访问"), "{message}");
    assert_eq!(accepted.load(Ordering::SeqCst), 0);
}
