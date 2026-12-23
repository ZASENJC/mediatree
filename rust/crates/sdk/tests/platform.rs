//! 平台客户端对着内存版 host / storaged 的行为。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::Router;
use sdk::testkit::{eventually, TestWorld};
use sdk::{
    CapabilityError, EventType, NewTask, Platform, Scope, Started, StorageClient, StorageError,
    TaskHandle, TaskQuery, TaskState,
};
use serde_json::{json, Value};

const SECOND: Duration = Duration::from_secs(1);

fn library() -> Scope {
    Scope::library("/media/anime").expect("a valid scope")
}

async fn started(platform: &Platform, scope: &str) -> TaskHandle {
    match platform
        .tasks()
        .start(NewTask::new("scan", scope, "manual"))
        .await
    {
        Ok(Started::Created(task)) => task,
        other => panic!("expected a new task, got {other:?}"),
    }
}

#[tokio::test]
async fn commands_and_batches_reach_storaged() {
    let world = TestWorld::new("scan").await;
    let storage = world.platform().storage().clone();
    world
        .storaged()
        .respond("scan.register_libraries", json!({ "added": true }));
    let answer = storage
        .command("scan.register_libraries", json!({ "tag": "a" }))
        .await
        .unwrap();
    assert_eq!(answer.result, json!({ "added": true }));

    let entries = ["b", "c"]
        .map(|tag| StorageClient::entry("scan.register_libraries", json!({ "tag": tag })).unwrap());
    assert_eq!(storage.batch(entries.to_vec()).await.unwrap().len(), 2);
    let commands = world.storaged().commands();
    assert_eq!(commands[0].module, "scan@1");
    let batches: Vec<_> = commands.iter().map(|command| command.batch).collect();
    assert_eq!(batches, [None, Some(1), Some(1)]);

    world
        .storaged()
        .reject("scan.register_libraries", 404, "not_found");
    let error = storage
        .command("scan.register_libraries", json!({}))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "not_found");
    let error = storage
        .command("no.such.command", json!({}))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "unknown_command");
    world.storaged().set_down(true);
    let error = storage
        .command("scan.register_libraries", json!({}))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "storage_unavailable");
}

#[tokio::test]
async fn a_lease_is_renewed_while_the_work_runs_and_released_after() {
    let world = TestWorld::new("scan").await;
    let platform = world.platform();
    let storage = platform.storage().clone().with_lease_ttl(SECOND);
    let work = |lease: sdk::Lease| async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        lease
            .command("scan.remove_movies", json!({ "movies": [] }))
            .await
    };
    let result: Result<_, StorageError> = storage.with_lease(&library(), SECOND, work).await;
    result.expect("the lease outlives its first ttl");
    let command = world.storaged().commands().remove(0);
    assert_eq!(command.scope.as_deref(), Some("library:/media/anime"));
    assert!(world.storaged().active_leases().is_empty());

    // 出错同样释放。
    let failing = |_| async { Err::<(), _>(StorageError::LeaseBusy { scope: "x".into() }) };
    storage
        .with_lease(&library(), SECOND, failing)
        .await
        .unwrap_err();
    assert!(world.storaged().active_leases().is_empty());
}

#[tokio::test]
async fn losing_the_lease_drops_the_work() {
    let world = TestWorld::new("scan").await;
    let storage = world.platform().storage().clone().with_lease_ttl(SECOND);
    let storaged = world.storaged().clone();
    let finished = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&finished);
    let work = |_| async move {
        storaged.expire_leases();
        tokio::time::sleep(5 * SECOND).await;
        counter.fetch_add(1, Ordering::SeqCst);
        Ok::<_, StorageError>(())
    };
    let error = storage
        .with_lease(&library(), SECOND, work)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "lease_lost");
    assert_eq!(finished.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn writes_wait_out_a_restore() {
    let world = TestWorld::new("scan").await;
    let storage = world.platform().storage().clone().with_lease_ttl(SECOND);
    let calls = AtomicU32::new(0);
    let refuse_first = move |code: &'static str, status| {
        move |calls: &AtomicU32| match calls.fetch_add(1, Ordering::SeqCst) {
            0 | 1 => Err((status, code.to_owned())),
            _ => Ok(json!({})),
        }
    };
    let paused = refuse_first("maintenance_in_progress", 409);
    world
        .storaged()
        .on("scan.remove_movies", move |_| paused(&calls));
    // 续租遇到排队已满，不等于租约丢失。
    let renewals = AtomicU32::new(0);
    let busy = refuse_first("busy", 503);
    world.storaged().on("lease.renew", move |_| busy(&renewals));
    let work = |lease: sdk::Lease| async move {
        let args = json!({ "movies": [] });
        lease.command("scan.remove_movies", args).await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok::<_, StorageError>(())
    };
    let result = storage.with_lease(&library(), SECOND, work).await;
    result.expect("the write waits for the restore to finish");

    let calls = AtomicU32::new(0);
    let paused = refuse_first("maintenance_in_progress", 409);
    world
        .storaged()
        .on("scan.register_libraries", move |_| paused(&calls));
    let plain = storage.command("scan.register_libraries", json!({})).await;
    plain.expect("a write without a lease waits as well");

    // 一直等不到时由路由回答 503。
    let busy = StorageError::Rejected {
        status: 503,
        code: "busy".to_owned(),
        message: String::new(),
    };
    assert_eq!(sdk::web::Failure::from(busy).status(), 503);
}

#[tokio::test]
async fn a_busy_scope_waits_then_gives_up() {
    let world = TestWorld::new("scan").await;
    let storage = world.platform().storage().clone();
    let scope = library();
    let work = |_| async { Ok::<_, StorageError>(()) };

    world.storaged().hold_lease(scope.as_str());
    let error = storage
        .with_lease(&scope, Duration::ZERO, work)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "lease_busy");
    let storaged = world.storaged().clone();
    let held = scope.as_str().to_owned();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        storaged.release_held(&held);
    });
    storage
        .with_lease(&scope, 5 * SECOND, work)
        .await
        .expect("the holder left");

    // 同一进程内的第二个写者排队，而不是接管。
    let slow = |_| async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok::<_, StorageError>(())
    };
    let (first, second) = tokio::join!(
        storage.with_lease(&scope, SECOND, slow),
        storage.with_lease(&scope, Duration::from_millis(50), work),
    );
    first.expect("the first writer is undisturbed");
    assert_eq!(second.unwrap_err().code(), "lease_busy");
}

#[tokio::test]
async fn progress_is_coalesced_and_checkpoints_are_immediate() {
    let world = TestWorld::new("scan").await;
    let platform = world.platform();
    let task = started(&platform, "library:/a").await;
    let id = task.id().to_owned();
    for current in 0..100 {
        task.progress(json!({ "current": current }));
    }
    eventually("the progress arrives", || {
        world.host().tasks()[0].progress["current"] == 99
    })
    .await;
    assert_eq!(
        world.host().task_updates(&id).len(),
        2,
        "running, then one progress update"
    );

    task.progress(json!({ "current": 100 }));
    task.checkpoint(json!({ "cursor": 100 })).await;
    let saved = world.host().tasks().remove(0);
    assert_eq!(saved.checkpoint, json!({ "cursor": 100 }));
    assert_eq!(saved.progress, json!({ "current": 100 }));

    let again = platform
        .tasks()
        .start(NewTask::new("scan", "library:/a", "watcher"))
        .await;
    assert!(matches!(again, Ok(Started::Existing(existing)) if existing.id == id));
    task.finish(json!({ "added": 3 })).await.unwrap();
    let done = platform.tasks().get(&id).await.unwrap();
    assert_eq!(
        (done.state, done.result),
        (TaskState::Done, json!({ "added": 3 }))
    );
    assert!(platform.tasks().active(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_checkpoint_survives_a_host_outage() {
    let world = TestWorld::new("scan").await;
    let platform = world.platform();
    let task = started(&platform, "library:/a").await;
    world.host().set_down(true);
    task.checkpoint(json!({ "cursor": 5 })).await;
    world.host().set_down(false);
    eventually("the checkpoint is retried", || {
        world.host().tasks()[0].checkpoint == json!({ "cursor": 5 })
    })
    .await;
}

#[tokio::test]
async fn run_records_every_outcome() {
    let world = TestWorld::new("scan").await;
    let platform = world.platform();
    let state = |id: &str| {
        let tasks = world.host().tasks();
        let task = tasks.into_iter().find(|task| task.id == id).unwrap();
        (task.state, task.error)
    };
    let forever = |_| std::future::pending::<Result<Value, String>>();

    let task = started(&platform, "library:/ok").await;
    let id = task.id().to_owned();
    task.run(|_| async { Ok::<_, String>(json!(1)) }).await;
    assert_eq!(state(&id).0, TaskState::Done);

    let task = started(&platform, "library:/bad").await;
    let id = task.id().to_owned();
    task.run(|_| async { Err::<Value, _>("媒体目录不可读") })
        .await;
    assert_eq!(state(&id), (TaskState::Failed, json!("媒体目录不可读")));

    let task = started(&platform, "library:/cancelled").await;
    let id = task.id().to_owned();
    world.host().cancel_task(&id);
    task.run(forever).await;
    assert_eq!(state(&id).0, TaskState::Cancelled);

    let task = started(&platform, "library:/drained").await;
    let id = task.id().to_owned();
    platform.handle().mark_draining();
    task.run(forever).await;
    assert_eq!(state(&id).0, TaskState::Interrupted);
}

#[tokio::test]
async fn the_task_list_covers_this_module_unless_another_is_named() {
    let world = TestWorld::new("scan").await;
    let platform = world.platform();
    let own = started(&platform, library().as_str()).await;
    let scrape = |scope: &str, result: Value| {
        world.host().add_task(json!({
            "owner": "metadata", "kind": "scrape", "scope": scope, "state": "done",
            "result": result,
        }))
    };
    scrape(library().as_str(), json!({ "updated": 1 }));
    let latest = scrape(library().as_str(), json!({ "updated": 2 }));
    scrape("library:/media/other", json!({ "updated": 3 }));

    let mine = platform.tasks().list(&TaskQuery::default()).await.unwrap();
    let ids: Vec<_> = mine.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(ids, [own.id()]);

    let query = TaskQuery {
        owner: Some("metadata".to_owned()),
        kind: Some("scrape".to_owned()),
        scope: Some(library().as_str().to_owned()),
        state: Some(TaskState::Done),
        limit: Some(1),
        ..TaskQuery::default()
    };
    assert_eq!(platform.tasks().list(&query).await.unwrap(), [latest]);
}

#[tokio::test]
async fn a_replaced_generation_stops_its_tasks() {
    let world = TestWorld::new("scan").await;
    let platform = world.platform();
    let task = started(&platform, "library:/a").await;
    world.host().set_current_generation(2);
    tokio::time::timeout(5 * SECOND, task.cancelled())
        .await
        .expect("the task is told to stop");
    let error = task.finish(json!({})).await.unwrap_err();
    assert!(error.is_stale_generation(), "{error}");
}

type Seen = Arc<Mutex<Vec<String>>>;

/// 订阅 `scan.completed`，前 `failures` 次处理失败，之后记录事件的 key。
fn subscribe(platform: &Platform, failures: u32) -> (Seen, Arc<AtomicU32>) {
    let seen = Seen::default();
    let attempts = Arc::new(AtomicU32::new(0));
    let (log, counter) = (Arc::clone(&seen), Arc::clone(&attempts));
    let events = platform
        .events()
        .clone()
        .with_retry_delay(Duration::from_millis(1));
    events.subscribe(&[EventType::ScanCompleted], move |event| {
        let failed = counter.fetch_add(1, Ordering::SeqCst) < failures;
        if !failed {
            log.lock().unwrap().push(event.key);
        }
        async move {
            if failed {
                Err("not yet")
            } else {
                Ok(())
            }
        }
    });
    (seen, attempts)
}

#[tokio::test]
async fn events_are_delivered_in_order_across_disconnects_and_generations() {
    let world = TestWorld::new("artwork").await;
    let emit = |name: &str| {
        let key = format!("library:/{name}");
        world.host().emit(EventType::ScanCompleted, &key, json!({}))
    };
    let committed = |seq| {
        let host = world.host().clone();
        move || host.committed(EventType::ScanCompleted) == seq
    };
    let backlog = emit("backlog");
    let first = Platform::new(world.context(1));
    let (seen, _) = subscribe(&first, 0);
    eventually("the backlog is handled", committed(backlog)).await;
    world.host().drop_streams();
    let live = emit("live");
    eventually("the subscription reconnects", committed(live)).await;
    assert_eq!(*seen.lock().unwrap(), ["library:/backlog", "library:/live"]);

    first.handle().request_shutdown();
    let missed = emit("missed");
    let second = Platform::new(world.context(2));
    let (seen, _) = subscribe(&second, 0);
    eventually("the next generation catches up", committed(missed)).await;
    assert_eq!(*seen.lock().unwrap(), ["library:/missed"]);
}

#[tokio::test]
async fn a_failing_handler_is_retried_then_skipped() {
    let world = TestWorld::new("artwork").await;
    let platform = world.platform();
    let (seen, attempts) = subscribe(&platform, 13);
    let poison = world
        .host()
        .emit(EventType::ScanCompleted, "library:/poison", json!({}));
    eventually("the poison event is skipped", || {
        world.host().committed(EventType::ScanCompleted) == poison
    })
    .await;
    assert_eq!(attempts.load(Ordering::SeqCst), 10);
    let flaky = world
        .host()
        .emit(EventType::ScanCompleted, "library:/flaky", json!({}));
    eventually("the flaky event succeeds", || {
        world.host().committed(EventType::ScanCompleted) == flaky
    })
    .await;
    assert_eq!(attempts.load(Ordering::SeqCst), 14);
    assert_eq!(*seen.lock().unwrap(), ["library:/flaky"]);
}

#[tokio::test]
async fn publishing_validates_the_envelope() {
    let world = TestWorld::new("scan").await;
    let platform = world.platform();
    let events = platform.events();
    let data = json!({ "media_root": "/a" });
    assert_eq!(
        events
            .publish(EventType::ScanCompleted, "library:/a", data)
            .await
            .unwrap(),
        1
    );
    let event = world.host().published().remove(0);
    assert_eq!(
        (event.source.as_str(), event.key.as_str()),
        ("scan@1", "library:/a")
    );
    let error = events
        .publish(EventType::ScanCompleted, "/a", json!({}))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "decode", "{error}");
    world.host().set_down(true);
    events
        .publish(EventType::ScanCompleted, "library:/a", json!({}))
        .await
        .unwrap_err();
}

#[tokio::test]
async fn capabilities_stream_and_follow_the_provider() {
    async fn echo(headers: HeaderMap, body: Body) -> (HeaderMap, Body) {
        (headers, body)
    }
    let world = TestWorld::new("scan").await;
    let platform = world.platform();
    let capabilities = platform.capabilities();
    let request = || {
        let request = Request::post("/internal/metadata/echo").header("x-mt-request-id", "r1");
        request.body(Body::from("payload")).unwrap()
    };
    let error = capabilities
        .call("metadata.apply@1", request())
        .await
        .unwrap_err();
    assert!(
        matches!(error, CapabilityError::Unavailable { .. }),
        "{error}"
    );

    let router = || Router::new().route("/internal/metadata/echo", post(echo));
    world.host().provide("metadata.apply@1", router());
    let response = capabilities
        .call("metadata.apply@1", request())
        .await
        .unwrap();
    let headers = response.headers().clone();
    assert_eq!(headers["x-mt-module"], "scan@1");
    assert_eq!(headers["x-mt-gen"], "1");
    assert_eq!(headers["x-mt-auth"], "app");
    assert_eq!(headers["x-mt-request-id"], "r1");
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&body[..], b"payload");

    // 目标换代：缓存的地址连不上，重新解析后重试，请求体不丢。
    world.host().provide("metadata.apply@1", router());
    let response = capabilities
        .call("metadata.apply@1", request())
        .await
        .unwrap();
    assert_eq!(response.headers()["x-mt-gen"], "2");
    world.host().withdraw("metadata.apply@1");
    let error = capabilities
        .call("metadata.apply@1", request())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "capability_unavailable");
}

#[tokio::test]
async fn a_slow_provider_times_out() {
    let world = TestWorld::new("scan").await;
    let slow = get(|| async { tokio::time::sleep(5 * SECOND).await });
    world
        .host()
        .provide("metadata.apply@1", Router::new().route("/slow", slow));
    let platform = world.platform();
    let capabilities = platform
        .capabilities()
        .clone()
        .with_timeout(Duration::from_millis(50));
    let request = Request::get("/slow").body(Body::empty()).unwrap();
    let error = capabilities
        .call("metadata.apply@1", request)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "capability_interrupted");
}

#[tokio::test]
async fn the_tmdb_token_is_saved_through_the_host() {
    let world = TestWorld::new("catalog").await;
    let revision = world
        .platform()
        .config()
        .save_tmdb_token("abc")
        .await
        .unwrap();
    assert_eq!(revision, 1);
    assert_eq!(world.host().saved_tmdb_tokens(), ["abc"]);
}
