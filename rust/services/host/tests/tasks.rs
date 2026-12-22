//! CCR-009 §4 over HTTP.

mod support;

use axum::http::{Method, StatusCode};
use serde_json::json;
use support::{manifest, Harness};

const GET: Method = Method::GET;
const POST: Method = Method::POST;
const PATCH: Method = Method::PATCH;

#[tokio::test]
async fn a_task_travels_from_creation_to_cancellation() {
    let harness = Harness::new().await;
    harness.run_gateway().await;
    harness.run(manifest("scan", "native-module", |_| {})).await;
    let body = json!({
        "kind": "scan", "scope": "library:/media/a b", "trigger": "manual",
        "payload": { "full": true },
    });
    let uri = "/internal/tasks";
    let create = || harness.internal("scan", POST, uri, Some(body.clone()));
    let (status, task) = create().await;
    assert_eq!(status, StatusCode::CREATED, "{task}");
    assert_eq!(task["created"], true);
    assert_eq!(task["owner"], "scan");
    let (status, again) = create().await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["created"], false);
    assert_eq!(again["id"], task["id"]);

    let own = format!("{uri}/{}", task["id"].as_str().expect("id"));
    let running = Some(json!({ "state": "running", "checkpoint": { "at": 1 } }));
    let (status, _) = harness
        .internal("gateway", PATCH, &own, running.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = harness.internal("scan", PATCH, &own, running).await;
    assert_eq!(status, StatusCode::OK);

    let public = own.replace("/internal", "/api");
    let (_, shown) = harness.public(GET, &public, Some("app"), None).await;
    assert_eq!(shown["state"], "running");
    assert!(shown.get("checkpoint").is_none() && shown.get("payload").is_none());
    let (status, _) = harness.public(GET, "/api/tasks", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let cancel = format!("{public}/cancel");
    let (status, shown) = harness.public(POST, &cancel, Some("app"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown["state"], "cancelling");

    let query = format!("{uri}?owner=scan&scope=library%3A%2Fmedia%2Fa%20b&state=cancelling");
    let (_, list) = harness.internal("scan", GET, &query, None).await;
    assert_eq!(list["tasks"][0]["cancel_requested"], true);
    assert_eq!(list["tasks"][0]["checkpoint"], json!({ "at": 1 }));

    let done = Some(json!({ "state": "cancelled" }));
    harness.internal("scan", PATCH, &own, done.clone()).await;
    let (status, body) = harness.internal("scan", PATCH, &own, done).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "task_finished");
    let (_, list) = harness
        .public(GET, "/api/tasks?active=1&limit=5", Some("app"), None)
        .await;
    assert_eq!(list["tasks"], json!([]));
    let unknown = format!("{uri}?state=sleeping");
    let (status, _) = harness.internal("scan", GET, &unknown, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_module_that_dies_leaves_its_task_interrupted() {
    let harness = Harness::new().await;
    harness.run(manifest("scan", "native-module", |_| {})).await;
    let body = json!({ "kind": "scan", "scope": "a", "trigger": "manual" });
    let (_, task) = harness
        .internal("scan", POST, "/internal/tasks", Some(body))
        .await;
    let supervisor = &harness.state.supervisor;
    supervisor.record_exit("scan", Some(1)).await;
    let id = task["id"].as_str().expect("id");
    let task = harness.state.tasks.get(id).expect("task");
    assert_eq!(task.state, host::tasks::TaskState::Interrupted);
    supervisor.shutdown().await;
}
