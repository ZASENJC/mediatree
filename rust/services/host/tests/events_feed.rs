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

    harness.crash("scan").await;
    let mut missing = vec!["module.state_changed", "task.updated"];
    while !missing.is_empty() {
        let frame = next_frame(&mut body, SOON).await.expect("frame");
        for line in frame.lines() {
            let line: Value = serde_json::from_str(line).expect("json");
            missing.retain(|kind| line["type"] != *kind);
        }
    }
    harness.state.events.close();
    assert_eq!(next_frame(&mut body, SOON).await, None, "closing ends it");
    harness.state.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_restored_library_is_announced_to_everyone_after_old_scans_have_ended() {
    let harness = Harness::new().await;
    harness.run_gateway().await;
    for id in ["backup", "scan", "metadata"] {
        harness.run(manifest(id, "native-module", |_| {})).await;
    }
    let new = json!({ "kind": "scan", "scope": "a", "trigger": "manual" });
    let (_, task) = harness
        .internal("scan", POST, "/internal/tasks", Some(new))
        .await;

    let mut listeners = Vec::new();
    for module in ["scan", "metadata"] {
        let path = format!("/internal/events/subscribe?consumer={module}&types=database.restored");
        let request = harness.signed(module, 1, Method::GET, &path);
        listeners.push(harness.open(request, None).await.into_body());
    }
    let page = harness
        .signed("gateway", 1, Method::GET, "/api/events")
        .header("x-mt-auth", "app");
    listeners.push(harness.open(page, None).await.into_body());

    let event = |source: &str| {
        json!({ "id": host::ids::ulid(), "type": "database.restored", "version": 1,
                "source": source, "ts": host::ids::now_iso(), "key": "", "data": {} })
    };
    let path = "/internal/events/publish";
    let foreign = Some(event("scan@1"));
    let (status, _) = harness.internal("scan", POST, path, foreign).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let own = Some(event("backup@1"));
    let (status, body) = harness.internal("backup", POST, path, own).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let task = harness.state.tasks.get(task["id"].as_str().expect("id"));
    let state = task.expect("task").state;
    assert_eq!(state, host::tasks::TaskState::Failed);
    for mut listener in listeners {
        let mut seen = String::new();
        while !seen.contains("database.restored") {
            seen += &next_frame(&mut listener, SOON).await.expect("frame");
        }
    }
    harness.state.supervisor.shutdown().await;
}
