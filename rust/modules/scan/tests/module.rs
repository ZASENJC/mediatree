//! The module's routes, events and tasks.

mod support;

use std::fs;
use std::time::{Duration, Instant};

use axum::body::{to_bytes, Body};
use axum::extract::Request;
use sdk::testkit::ModuleProcess;
use sdk::{EventType, TaskState};
use serde_json::{json, Value};
use support::{eventually, Rig};

// DIFF-090
#[tokio::test(flavor = "multi_thread")]
async fn a_manual_scan_answers_at_once_and_reports_through_its_task() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    rig.touch("anime/Show/01.mkv");
    rig.touch("anime/Show/02.mkv");
    let module = rig.spawn(1).await;

    let status = module
        .get(&format!("/api/scan/status?media_root={root}"))
        .await;
    let unknown = json!({ "media_root": root, "status": "not_found", "done": 0, "total": 0 });
    assert_eq!(status.json(), unknown);

    // Another spelling of the same library.
    let uri = format!("/api/scan?wait=0&media_root={root}/");
    let answer = module.get(&uri).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let task = rig.settled().await;
    let expected = json!({
        "total": 0,
        "roots": [{
            "media_root": root,
            "queued": false,
            "trigger": "manual",
            "runs": 0,
            "total": 0,
            "removed": 0,
            "cleanup_skipped": null,
            "task_id": task.id,
        }],
        "all_codes_count": 0,
    });
    assert_eq!(answer.json(), expected);
    assert_eq!(rig.names(), ["anime/Show/01.mkv", "anime/Show/02.mkv"]);
    let result = json!({
        "media_root": root,
        "queued": false,
        "trigger": "manual",
        "runs": 1,
        "total": 2,
        "removed": 0,
        "cleanup_skipped": null,
    });
    assert_eq!((task.state, &task.result), (TaskState::Done, &result));

    let events = rig.world.host().published();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, EventType::ScanCompleted);
    assert_eq!(events[0].key, format!("library:{root}"));
    let data = json!({ "media_root": root, "trigger": "manual", "total": 2, "removed": 0,
        "cleanup_skipped": null });
    assert_eq!(Value::Object(events[0].data.clone()), data);

    let all = module.get("/api/scan/status").await.json();
    assert_eq!(all["roots"][&root]["status"], "done");
    assert_eq!(all["roots"][&root]["metadata_unavailable"], true);

    // A library that is not scraped says so.
    let off = json!({ "media_root": root, "scraper": "none", "enabled": 1 });
    rig.command("catalog", "catalog.library_settings.save", off)
        .await;
    rig.scan(&module, &root).await;
    let status = format!("/api/scan/status?media_root={root}");
    let status = module.get(&status).await.json();
    assert_eq!(status["status"], "disabled");
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_for_unusable_libraries_are_refused() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    rig.library("movies").await;
    let module = rig.spawn(1).await;
    let refused = |answer: sdk::testkit::Reply| (answer.status.as_u16(), answer.json());

    let answer = module.get("/api/scan?media_root=/elsewhere").await;
    assert_eq!(
        refused(answer),
        (404, json!({ "detail": "media_root not found" }))
    );
    let off = json!({ "media_root": root, "scraper": "auto", "enabled": 0 });
    rig.command("catalog", "catalog.library_settings.save", off)
        .await;
    let answer = module.get(&format!("/api/scan?media_root={root}")).await;
    assert_eq!(
        refused(answer),
        (400, json!({ "detail": "media_root disabled" }))
    );
    assert!(rig.world.host().tasks().is_empty());
    let answer = module.get("/api/scan/log?lines=x").await;
    assert_eq!(answer.status, 422);
    let answer = module.get("/api/scan/log").await;
    assert_eq!(answer.json(), json!({ "lines": [], "total": 0 }));

    // As in Python, "scan everything" includes libraries that are switched off.
    let answer = module.get("/api/scan").await.json();
    assert_eq!(answer["roots"].as_array().unwrap().len(), 2);
    rig.settled().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_during_a_scan_become_one_more_scan() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for index in 0..1500 {
        rig.touch(&format!("anime/{index:04}/movie.mkv"));
    }
    let module = rig.spawn(1).await;
    let uri = format!("/api/scan?wait=0&media_root={root}");
    let first = module.get(&uri).await.json()["roots"][0].clone();
    for _ in 0..3 {
        let answer = module.get(&uri).await.json()["roots"][0].clone();
        let expected = json!({ "media_root": root, "queued": true, "trigger": "manual",
            "task_id": first["task_id"] });
        assert_eq!(answer, expected);
    }
    eventually("the second scan starts", || {
        rig.world.host().tasks().len() == 2
    })
    .await;
    assert_eq!(rig.settled().await.trigger, "queued");
    assert_eq!(rig.world.host().tasks().len(), 2);
    assert_eq!(rig.movies().len(), 1500);
}

/// Two files, and the address that has them scanned.
async fn two_files(rig: &Rig) -> (String, String) {
    let root = rig.library("anime").await;
    rig.touch("anime/Show/01.mkv");
    rig.touch("anime/Show/02.mkv");
    let uri = format!("/api/scan?media_root={root}");
    (root, uri)
}

/// The module answers after 5 seconds, which is when other requests give up here.
async fn patient_get(module: &ModuleProcess, uri: &str) -> Value {
    let client = module
        .client()
        .clone()
        .with_timeout(Duration::from_secs(20));
    let request = Request::get(uri).header("x-mt-auth", "app");
    let answer = client.send(request.body(Body::empty()).unwrap()).await;
    let body = to_bytes(answer.unwrap().into_body(), usize::MAX).await;
    serde_json::from_slice(&body.unwrap()).unwrap()
}

/// Scans have to wait for this long.
async fn delay(rig: &Rig, root: &str, duration: Duration) {
    let args = json!({ "scope": format!("library:{root}"), "ttl_ms": duration.as_millis() as u64 });
    rig.command("metadata", "lease.acquire", args).await;
}

// DIFF-090
#[tokio::test(flavor = "multi_thread")]
async fn a_request_waits_for_a_short_scan() {
    let rig = Rig::new().await;
    let (root, uri) = two_files(&rig).await;
    rig.library("movies").await;
    let module = rig.spawn(1).await;
    let answer = patient_get(&module, &uri).await;
    let tasks = rig.world.host().tasks();
    assert_eq!((tasks.len(), tasks[0].state), (1, TaskState::Done));
    let result = json!({
        "media_root": root, "queued": false, "trigger": "manual", "runs": 1, "total": 2,
        "removed": 0, "cleanup_skipped": null, "task_id": tasks[0].id,
    });
    let expected = json!({ "total": 2, "roots": [result], "all_codes_count": 2 });
    assert_eq!(answer, expected);
    assert_eq!(rig.movies().len(), 2);

    let answer = patient_get(&module, "/api/scan").await;
    assert_eq!(
        (&answer["total"], &answer["roots"][1]["runs"]),
        (&json!(2), &json!(1))
    );
}

// DIFF-090
#[tokio::test(flavor = "multi_thread")]
async fn a_long_scan_goes_on_after_the_answer() {
    let rig = Rig::new().await;
    let (root, uri) = two_files(&rig).await;
    let module = rig.spawn(1).await;
    delay(&rig, &root, Duration::from_secs(7)).await;
    let start = Instant::now();
    let answer = patient_get(&module, &uri).await;
    let waited = start.elapsed().as_secs();
    assert!((4..7).contains(&waited), "{waited}");
    assert_eq!(
        (&answer["total"], &answer["roots"][0]["runs"]),
        (&json!(0), &json!(0))
    );
    assert!(rig.movies().is_empty());

    // Other requests are answered meanwhile, and nobody has to stay for the scan.
    let left = tokio::time::timeout(Duration::from_millis(500), module.get(&uri)).await;
    assert!(left.is_err());
    let status = module.get("/api/scan/status").await.json();
    assert_eq!(status["roots"][&root]["status"], "scanning");
    assert_eq!(rig.settled().await.result["total"], 2);
}

// DIFF-090
#[tokio::test(flavor = "multi_thread")]
async fn a_request_waits_for_the_scan_that_is_under_way() {
    let rig = Rig::new().await;
    let (root, uri) = two_files(&rig).await;
    let module = rig.spawn(1).await;
    delay(&rig, &root, Duration::from_secs(1)).await;
    let first = module.get(&format!("{uri}&wait=0")).await.json();
    let second = patient_get(&module, &uri).await;
    let (first, second) = (&first["roots"][0], &second["roots"][0]);
    assert_eq!(
        (&first["queued"], &first["total"]),
        (&json!(false), &json!(0))
    );
    assert_eq!(
        (&second["queued"], &second["total"]),
        (&json!(true), &json!(2))
    );
    assert_eq!(first["task_id"], second["task_id"]);
}

// DIFF-005
#[tokio::test(flavor = "multi_thread")]
async fn changes_wait_while_three_scans_are_running() {
    let rig = Rig::new().await;
    let names = ["a", "b", "c", "d", "e"];
    let mut roots = Vec::new();
    for name in names {
        roots.push(rig.library(name).await);
        for index in 0..300 {
            rig.touch(&format!("{name}/{index:03}/movie.mkv"));
        }
    }
    let module = rig.spawn(1).await;
    for root in &roots {
        let uri = format!("/api/scan?wait=0&media_root={root}");
        module.get(&uri).await;
    }
    for (name, root) in names.iter().zip(&roots) {
        rig.touch(&format!("{name}/new.mkv"));
        let data = json!({ "media_root": root, "paths": ["new.mkv"], "coalesced": false });
        let key = format!("library:{root}");
        // Two changes of one library are worth one more scan.
        rig.world
            .host()
            .emit(EventType::FsChanged, &key, data.clone());
        rig.world.host().emit(EventType::FsChanged, &key, data);
    }
    eventually("all new files are found", || {
        names
            .iter()
            .all(|name| rig.names().contains(&format!("{name}/new.mkv")))
    })
    .await;
    rig.settled().await;
    let tasks = rig.world.host().tasks();
    assert!(tasks.iter().all(|task| task.state == TaskState::Done));
    assert!(tasks.len() <= 3 * names.len(), "{}", tasks.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_registers_and_scans_all_libraries() {
    let rig = Rig::new().await;
    let host = rig.world.host();
    let module = rig.spawn(1).await;
    let started = host.emit(EventType::SystemStarted, "system", json!({}));
    eventually("the event is handled", || {
        host.committed(EventType::SystemStarted) == started
    })
    .await;
    // Nothing happens before the setup wizard is done.
    assert!(host.tasks().is_empty(), "{}", module.logs());

    let root = rig.library("anime").await;
    rig.touch("anime/a.mkv");
    rig.touch("movies/b.mkv");
    rig.touch(".trash/c.mkv");
    host.emit(
        EventType::SetupCompleted,
        &format!("library:{}", rig.path("")),
        json!({}),
    );
    eventually("both scans start", || host.tasks().len() == 2).await;
    rig.settled().await;
    assert_eq!(rig.names(), ["anime/a.mkv", "movies/b.mkv"]);

    // The watcher found a new file; the other library is switched off by now.
    let off = json!({ "media_root": rig.path("movies"), "enabled": 0 });
    rig.command("catalog", "catalog.library_settings.save", off)
        .await;
    for root in [&root, &rig.path("movies")] {
        let data = json!({ "media_root": root, "paths": ["c.mkv"], "coalesced": false });
        host.emit(EventType::FsChanged, &format!("library:{root}"), data);
    }
    let last = host.emit(
        EventType::LibraryRegistered,
        &format!("library:{}", rig.path("new")),
        json!({ "media_root": rig.path("new") }),
    );
    eventually("the events are handled", || {
        host.committed(EventType::LibraryRegistered) == last
    })
    .await;
    rig.settled().await;
    let scans: Vec<_> = host.tasks()[2..]
        .iter()
        .map(|task| (task.scope.clone(), task.trigger.clone()))
        .collect();
    let scan = |root: &str| (format!("library:{root}"), "watcher".to_owned());
    assert_eq!(scans, [scan(&root), scan(&rig.path("new"))]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_startup_scan_can_be_switched_off() {
    let rig = Rig::new().await;
    let host = rig.world.host();
    host.set_config("scan_on_startup", json!(false));
    rig.library("anime").await;
    let _module = rig.spawn(1).await;
    let started = host.emit(EventType::SystemStarted, "system", json!({}));
    eventually("the event is handled", || {
        host.committed(EventType::SystemStarted) == started
    })
    .await;
    assert!(host.tasks().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_stops_a_scan_without_removing_rows() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    rig.touch("anime/gone.mkv");
    for index in 0..3000 {
        rig.touch(&format!("anime/{index:04}/movie.mkv"));
    }
    let module = rig.spawn(1).await;
    module
        .get(&format!("/api/scan?wait=0&media_root={root}"))
        .await;
    eventually("rows arrive", || !rig.movies().is_empty()).await;
    fs::remove_file(rig.media.join("anime/gone.mkv")).unwrap();
    let id = rig.world.host().tasks()[0].id.clone();
    rig.world.host().cancel_task(&id);
    let task = rig.settled().await;
    assert_eq!(task.state, TaskState::Cancelled);
    let rows = rig.movies().len();
    assert!((1..3001).contains(&rows), "{rows}");
    assert!(rig.world.host().published().is_empty());

    // The lease is free again.
    module
        .get(&format!("/api/scan?wait=0&media_root={root}"))
        .await;
    let task = rig.settled_within(Duration::from_secs(20)).await;
    assert_eq!(task.state, TaskState::Done);
    assert_eq!(rig.movies().len(), 3000);
}
