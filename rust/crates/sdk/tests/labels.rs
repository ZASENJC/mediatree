//! `examples/labels` 的测试：同一个模块在进程内和独立进程里各跑一遍。

#[path = "../examples/labels/main.rs"]
mod example;

use std::path::PathBuf;

use example::labels::Labels;
use sdk::context::ModulePaths;
use sdk::testkit::{eventually, TestWorld};
use sdk::{EventType, TaskState};
use serde_json::json;

async fn world() -> TestWorld {
    let world = TestWorld::new("labels").await;
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/db/golden.db");
    let database = world.dir().join("mediatree.db");
    std::fs::copy(fixture, &database).expect("copy the fixture database");
    // 示例的命令没有登记，要预设回答。
    world.storaged().respond("labels.add_tag", json!({}));
    world.with_paths(ModulePaths {
        db_path: Some(database),
        ..ModulePaths::default()
    })
}

fn scan_completed(world: &TestWorld) -> u64 {
    let data = json!({ "media_root": "/media/anime" });
    world
        .host()
        .emit(EventType::ScanCompleted, "library:/media/anime", data)
}

#[tokio::test]
async fn routes_read_the_database_and_write_through_storaged() {
    let world = world().await;
    let app = world.mount(|platform| Labels::new(platform).unwrap()).await;

    let categories = app.get("/api/labels/categories").await;
    assert_eq!(categories.status, 200);
    assert!(categories.json().is_array());

    let added = app
        .post("/api/labels/movies/7", json!({ "tag": "科幻" }))
        .await;
    assert_eq!(added.text(), r#"{"ok":true}"#);
    let written = world.storaged().args_of("labels.add_tag");
    assert_eq!(written, [json!({ "movie_id": 7, "tag": "科幻" })]);

    let invalid = app
        .post("/api/labels/movies/abc", json!({ "tag": "x" }))
        .await;
    assert_eq!(invalid.status, 422);

    world.storaged().set_down(true);
    let down = app
        .post("/api/labels/movies/7", json!({ "tag": "x" }))
        .await;
    assert_eq!(down.status, 503);
    assert_eq!(down.json()["code"], "storage_unavailable");
}

#[tokio::test]
async fn a_scan_event_starts_one_task_that_can_be_cancelled() {
    let world = world().await;
    let _app = world.mount(|platform| Labels::new(platform).unwrap()).await;
    let seq = scan_completed(&world);
    eventually("the event is committed", || {
        world.host().committed(EventType::ScanCompleted) == seq
    })
    .await;

    let task = world.host().tasks().remove(0);
    assert_eq!(
        (task.kind.as_str(), task.scope.as_str()),
        ("labels.refresh", "library:/media/anime")
    );
    world.host().cancel_task(&task.id);
    eventually("the task stops", || {
        world.host().tasks()[0].state == TaskState::Cancelled
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_process_resumes_from_its_checkpoint() {
    let world = world()
        .await
        .with_args(&["--exact", "module_process", "--ignored"]);
    let program = std::env::current_exe().expect("this test binary");
    let mut first = world.spawn(&program, 1);
    first.wait_ready().await;
    scan_completed(&world);
    eventually("some movies are tagged", || {
        world.storaged().commands().len() >= 3
    })
    .await;
    first.kill();
    world.host().interrupt_tasks();
    let done = world.host().tasks()[0].checkpoint["done"].as_u64().unwrap();
    assert!((1..20).contains(&done), "{done}");

    world.host().set_current_generation(2);
    let mut second = world.spawn(&program, 2);
    second.wait_ready().await;
    eventually("the task finishes", || {
        world.host().tasks()[0].state == TaskState::Done
    })
    .await;
    let ids: Vec<u64> = world
        .storaged()
        .args_of("labels.add_tag")
        .iter()
        .map(|args| args["movie_id"].as_u64().unwrap())
        .collect();
    let mut expected: Vec<u64> = (1..=20).collect();
    // 检查点之后、被杀之前可能多写了一条，续跑时会重写。
    if ids.len() == 21 {
        expected.insert(done as usize, done + 1);
    }
    assert_eq!(ids, expected);
    assert!(second.terminate().await.success(), "{}", second.logs());
}

#[test]
#[ignore = "由 a_killed_process_resumes_from_its_checkpoint 作为独立进程拉起"]
fn module_process() -> std::process::ExitCode {
    example::main()
}
