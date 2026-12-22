use jiff::Timestamp;
use sdk::Task;
use serde_json::{json, Value};

use crate::status::{state, Latest};

fn task(state: &str, created: u32, extra: Value) -> Task {
    let mut task = json!({
        "id": "1",
        "kind": "scan",
        "scope": "library:/media/anime",
        "trigger": "manual",
        "state": state,
        "created_at": format!("2026-12-22T10:00:{created:02}.000Z"),
    });
    for (key, value) in extra.as_object().unwrap() {
        task[key] = value.clone();
    }
    serde_json::from_value(task).unwrap()
}

fn done(created: u32) -> Task {
    let finished = format!("2026-12-22T10:00:{:02}.000Z", created + 1);
    task("done", created, json!({ "finished_at": finished }))
}

fn at(second: u32) -> Timestamp {
    format!("2026-12-22T10:00:{second:02}Z").parse().unwrap()
}

/// The state 5 seconds past the minute; tasks are created at second 0 or later.
fn status(scan: Option<&Task>, scrape: Option<&Task>) -> Value {
    let latest = Latest {
        scan,
        scrape,
        can_scrape: true,
        scraping_disabled: false,
    };
    state("/media/anime", latest, at(5))
}

#[test]
fn a_running_scan_looks_as_in_python() {
    let scan = task(
        "running",
        0,
        json!({ "progress": { "done": 400, "total": 0 } }),
    );
    let expected = json!({
        "media_root": "/media/anime",
        "status": "scanning",
        "done": 0,
        "total": 0,
        "success": 0,
        "failed": 0,
        "skipped": 0,
        "active_concurrency": 0,
        "trigger": "manual",
    });
    assert_eq!(status(Some(&scan), None), expected);
    // The previous scan's scraping does not matter any more.
    assert_eq!(status(Some(&scan), Some(&done(0)))["status"], "scanning");
    let interrupted = task("interrupted", 0, json!({}));
    assert_eq!(status(Some(&interrupted), None)["status"], "scanning");
}

#[test]
fn scraping_continues_the_scan() {
    let scan = done(1);
    assert_eq!(status(Some(&scan), None)["status"], "scanned");
    let progress = json!({ "done": 3, "total": 8, "success": 2, "failed": 1,
        "per_library_concurrency": 4, "global_concurrency": 8 });
    let scrape = task(
        "running",
        2,
        json!({ "progress": progress, "trigger": "scan" }),
    );
    let answer = status(Some(&scan), Some(&scrape));
    assert_eq!(answer["status"], "scraping");
    assert_eq!((&answer["done"], &answer["total"]), (&json!(3), &json!(8)));
    assert_eq!(answer["per_library_concurrency"], 4);
    assert_eq!(answer["trigger"], "manual");

    let scrape = task("done", 2, json!({ "progress": progress }));
    let answer = status(Some(&scan), Some(&scrape));
    assert_eq!(
        (&answer["status"], &answer["done"]),
        (&json!("done"), &json!(3))
    );
    // An older scrape says nothing about this scan.
    assert_eq!(status(Some(&done(3)), Some(&scrape))["status"], "scanned");
    assert_eq!(status(None, Some(&scrape))["status"], "done");
}

#[test]
fn a_scan_that_nothing_follows_is_over() {
    let scan = done(1);
    let latest = Latest {
        scan: Some(&scan),
        can_scrape: true,
        ..Latest::default()
    };
    let later = "2026-12-22T10:01:00Z".parse().unwrap();
    assert_eq!(state("/m", latest, later)["status"], "done");
    assert!(state("/m", latest, later)
        .get("metadata_unavailable")
        .is_none());

    let alone = Latest {
        can_scrape: false,
        ..latest
    };
    assert_eq!(state("/m", alone, at(5))["status"], "done");
    assert_eq!(state("/m", alone, at(5))["metadata_unavailable"], true);
    let disabled = Latest {
        scraping_disabled: true,
        ..latest
    };
    assert_eq!(state("/m", disabled, at(5))["status"], "disabled");
}

#[test]
fn problems_are_passed_on() {
    let skipped = json!({ "cleanup_skipped": "media root is missing (mount unavailable?)" });
    let scan = task("done", 1, json!({ "result": skipped }));
    let answer = status(Some(&scan), None);
    assert_eq!(answer["cleanup_skipped"], skipped["cleanup_skipped"]);

    let scan = task(
        "failed",
        1,
        json!({ "error": "读取数据库失败，详情见日志" }),
    );
    let answer = status(Some(&scan), None);
    assert_eq!(
        (&answer["status"], &answer["error"]),
        (&json!("failed"), &scan.error)
    );
    let scan = task("cancelled", 1, json!({}));
    assert_eq!(status(Some(&scan), None)["status"], "cancelled");
}
