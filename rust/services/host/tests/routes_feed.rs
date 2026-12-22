//! CCR-009 §2: the gateway's long poll.

mod support;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use support::{manifest, Harness};

async fn poll(harness: &Harness, query: &str) -> Value {
    let uri = format!("/internal/routes?{query}");
    let (status, body) = harness.internal("gateway", Method::GET, &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn module<'a>(body: &'a Value, id: &str) -> &'a Value {
    let modules = body["modules"].as_array().expect("modules");
    let found = modules.iter().find(|module| module["id"] == id);
    found.unwrap_or_else(|| panic!("{id} is missing: {body}"))
}

#[tokio::test]
async fn the_table_names_state_generation_socket_and_routes() {
    let harness = Harness::new().await;
    harness.run_gateway().await;
    harness
        .run(manifest("catalog", "native-module", |_| {}))
        .await;
    let body = poll(&harness, "after=0&wait_ms=20000").await;
    let catalog = module(&body, "catalog");
    assert_eq!(catalog["state"], "ready");
    assert_eq!(catalog["generation"], 1);
    assert_eq!(catalog["routes"], json!(["catalog.demo"]));
    let socket = catalog["socket"].as_str().expect("socket");
    assert!(socket.ends_with("/catalog/1.sock"), "{socket}");

    let uri = "/internal/routes";
    let (status, _) = harness.internal("catalog", Method::GET, uri, None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "only the gateway may read it"
    );
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_poll_waits_for_the_next_change_or_the_deadline() {
    let harness = Harness::new().await;
    harness.run_gateway().await;
    harness
        .run(manifest("catalog", "native-module", |_| {}))
        .await;
    let current = poll(&harness, "").await["revision"].as_u64().expect("rev");

    let started = Instant::now();
    let same = poll(&harness, &format!("after={current}&wait_ms=150")).await;
    assert!(started.elapsed() >= Duration::from_millis(150));
    assert_eq!(same["revision"], current);

    let supervisor = harness.state.supervisor.clone();
    let change = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        supervisor.record_exit("catalog", Some(1)).await;
    });
    let started = Instant::now();
    let next = poll(&harness, &format!("after={current}&wait_ms=20000")).await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "woken by the change"
    );
    assert!(next["revision"].as_u64().expect("rev") > current);
    assert_eq!(module(&next, "catalog")["state"], "crashloop");
    change.await.expect("change");
    harness.state.supervisor.shutdown().await;
}
