//! CCR-009 §5 over HTTP: resuming, committing and the browser's stream.

mod support;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use support::{manifest, next_frame, Harness};

const POST: Method = Method::POST;
const SOON: Duration = Duration::from_secs(5);

async fn publish(harness: &Harness, module: &str, kind: &str, data: Value) -> i64 {
    let event = json!({
        "id": host::ids::ulid(), "type": kind, "version": 1, "source": format!("{module}@1"),
        "ts": host::ids::now_iso(), "key": "library:/media/a", "data": data,
    });
    let uri = "/internal/events/publish";
    let (status, body) = harness.internal(module, POST, uri, Some(event)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["seq"].as_i64().expect("seq")
}

#[tokio::test]
async fn a_consumer_continues_from_its_commit() {
    let harness = Harness::new().await;
    for id in ["scan", "metadata"] {
        harness.run(manifest(id, "native-module", |_| {})).await;
    }
    let first = publish(&harness, "scan", "scan.completed", json!({ "n": 1 })).await;
    let second = publish(&harness, "scan", "scan.completed", json!({ "n": 2 })).await;

    let uri = "/internal/events/subscribe?consumer=metadata&types=scan.completed";
    let open = || async {
        let request = harness.signed("metadata", 1, Method::GET, uri);
        let answer = harness.open(request, None).await;
        assert_eq!(answer.status(), StatusCode::OK);
        answer.into_body()
    };
    let mut body = open().await;
    let backlog = next_frame(&mut body, SOON).await.expect("backlog");
    let lines: Vec<Value> = backlog
        .lines()
        .map(|line| serde_json::from_str(line).expect("json"))
        .collect();
    assert_eq!(lines[0]["seq"], first);
    assert_eq!(lines[0]["type"], "scan.completed");
    assert_eq!(lines[0]["source"], "scan@1");
    assert_eq!(lines[1]["data"], json!({ "n": 2 }));

    let commit = |consumer: &str, seq| json!({ "consumer": consumer, "types": ["scan.completed"], "seq": seq });
    let path = "/internal/events/commit";
    let foreign = Some(commit("scan", first));
    let (status, _) = harness.internal("metadata", POST, path, foreign).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let own = Some(commit("metadata", first));
    let (status, _) = harness.internal("metadata", POST, path, own).await;
    assert_eq!(status, StatusCode::OK);

    let mut again = open().await;
    let resumed = next_frame(&mut again, SOON).await.expect("resumed");
    let resumed: Value = serde_json::from_str(&resumed).expect("one line");
    assert_eq!(resumed["seq"], second);
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn browsers_see_ui_events_and_tasks_without_internals() {
    let harness = Harness::new().await;
    harness.run_gateway().await;
    harness.run(manifest("scan", "native-module", |_| {})).await;
    let request = harness
        .signed("gateway", 1, Method::GET, "/api/events")
        .header("x-mt-auth", "app");
    let answer = harness.open(request, None).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let mut body = answer.into_body();
    let bare = harness.signed("gateway", 1, Method::GET, "/api/events");
    assert_eq!(
        harness.open(bare, None).await.status(),
        StatusCode::UNAUTHORIZED
    );

    publish(&harness, "scan", "fs.changed", json!({})).await;
    publish(&harness, "scan", "scan.completed", json!({ "total": 3 })).await;
    let line = next_frame(&mut body, SOON).await.expect("event");
    let line: Value = serde_json::from_str(&line).expect("one line");
    assert_eq!(line["type"], "scan.completed", "fs.changed is internal");
    assert_eq!(line["data"], json!({ "total": 3 }));
    assert!(line.get("source").is_none() && line.get("seq").is_none());

    let new = json!({ "kind": "scan", "scope": "a", "trigger": "manual", "payload": 1 });
    harness
        .internal("scan", POST, "/internal/tasks", Some(new))
        .await;
    let line = next_frame(&mut body, SOON).await.expect("task");
    let line: Value = serde_json::from_str(&line).expect("one line");
    assert_eq!(line["type"], "task.updated");
    assert_eq!(line["data"]["state"], "queued");
    assert!(line["data"].get("payload").is_none());

    harness.state.supervisor.record_exit("scan", Some(1)).await;
    let mut kinds = Vec::new();
    while kinds.len() < 2 {
        let frame = next_frame(&mut body, SOON).await.expect("frame");
        for line in frame.lines() {
            let line: Value = serde_json::from_str(line).expect("json");
            kinds.push(line["type"].as_str().expect("type").to_string());
        }
    }
    kinds.sort();
    assert_eq!(kinds, ["module.state_changed", "task.updated"]);
    harness.state.events.close();
    assert_eq!(next_frame(&mut body, SOON).await, None, "closing ends it");
    harness.state.supervisor.shutdown().await;
}
