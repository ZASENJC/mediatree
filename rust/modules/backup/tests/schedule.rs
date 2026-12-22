//! 自动备份与服务器上的备份列表。

mod support;

use std::fs;
use std::time::{Duration, SystemTime};

use axum::http::Method;
use backup::Backup;
use sdk::testkit::{eventually, TestApp};
use sdk::TaskState;
use serde_json::{json, Value};
use support::{count, Rig};

async fn quick(rig: &Rig) -> TestApp<Backup> {
    let tick = Duration::from_millis(20);
    rig.world
        .mount(|platform| Backup::new(platform).unwrap().with_tick(tick))
        .await
}

fn names(rig: &Rig) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(rig.backups())
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != "schedule.json")
        .collect();
    names.sort();
    names
}

/// 造一份 `age` 秒前的备份。
fn old(rig: &Rig, name: &str, age: u64) {
    fs::create_dir_all(rig.backups()).unwrap();
    let file = fs::File::create(rig.backups().join(name)).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(age))
        .unwrap();
}

fn last_task(rig: &Rig) -> TaskState {
    rig.world.host().tasks().last().unwrap().state
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_have_defaults_and_survive_a_restart() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let expected = json!({
        "enabled": false, "interval_hours": 24, "keep": 7,
        "last_run": null, "last_error": null, "next_run": null,
    });
    assert_eq!(app.get("/api/backup/schedule").await.json(), expected);

    let change = json!({ "enabled": true, "interval_hours": 6, "keep": 3 });
    let saved = app.post("/api/backup/schedule", change).await.json();
    assert!(saved["next_run"].is_u64());
    drop(app);
    let app = rig.app().await;
    let read = app.get("/api/backup/schedule").await.json();
    assert_eq!(
        (&read["enabled"], &read["interval_hours"], &read["keep"]),
        (&json!(true), &json!(6), &json!(3))
    );

    for (change, reason) in [
        (json!({ "interval_hours": 0 }), "备份间隔"),
        (json!({ "keep": "7" }), "保留份数"),
        (json!({ "enabled": 1 }), "enabled"),
    ] {
        let reply = app.post("/api/backup/schedule", change).await;
        assert_eq!(reply.status, 400);
        assert!(reply.text().contains(reason));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_due_backup_runs_once_and_only_prunes_old_automatic_ones() {
    let rig = Rig::new().await;
    for (name, age) in [
        ("mediatree_auto_20200101_000000.db", 300),
        ("mediatree_auto_20200102_000000.db", 200),
        ("mediatree_auto_20200103_000000.db", 100),
        ("mediatree_backup_20190101_000000.db", 900),
        ("mediatree_auto_notes.db", 900),
        ("mine.tar.gz", 900),
    ] {
        old(&rig, name, age);
    }
    let app = quick(&rig).await;
    app.post(
        "/api/backup/schedule",
        json!({ "enabled": true, "keep": 2 }),
    )
    .await;
    eventually("the backup finishes", || {
        !rig.world.host().tasks().is_empty() && last_task(&rig) == TaskState::Done
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let tasks = rig.world.host().tasks();
    assert_eq!(tasks.len(), 1, "the next one is a day away");
    assert_eq!(tasks[0].trigger, "schedule");

    let kept = names(&rig);
    let new = tasks[0].result["name"].as_str().unwrap().to_owned();
    assert_eq!(count(&rig.backups().join(&new), "movies"), 24);
    let mut expected = vec![
        "mediatree_auto_20200103_000000.db".to_owned(),
        new,
        "mediatree_auto_notes.db".to_owned(),
        "mediatree_backup_20190101_000000.db".to_owned(),
        "mine.tar.gz".to_owned(),
    ];
    expected.sort();
    assert_eq!(kept, expected);
    let schedule = app.get("/api/backup/schedule").await.json();
    assert_eq!(schedule["last_error"], Value::Null);
    let (last, next) = (&schedule["last_run"], &schedule["next_run"]);
    assert_eq!(
        next.as_u64().unwrap() - last.as_u64().unwrap(),
        24 * 3_600_000
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_backup_reports_why_and_keeps_every_old_one() {
    let rig = Rig::new().await;
    for age in 1..=3 {
        old(&rig, &format!("mediatree_auto_2020010{age}_000000.db"), age);
    }
    rig.world.storaged().respond(
        "admin.snapshot",
        json!({
            "path": "", "bytes": 1, "pages": 1, "page_size": 4096,
            "integrity_check": "*** in database main ***",
            "counts": { "movies": 0, "categories": 0, "user_data": 0, "tags": 0 },
        }),
    );
    let app = quick(&rig).await;
    app.post(
        "/api/backup/schedule",
        json!({ "enabled": true, "keep": 1 }),
    )
    .await;
    eventually("the backup fails", || {
        !rig.world.host().tasks().is_empty() && last_task(&rig) == TaskState::Failed
    })
    .await;
    assert_eq!(names(&rig).len(), 3);
    let schedule = app.get("/api/backup/schedule").await.json();
    assert!(schedule["last_error"].as_str().unwrap().contains("完整性"));
    assert_eq!(schedule["last_run"], Value::Null);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        rig.world.host().tasks().len(),
        1,
        "it is not retried at once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_backups_can_be_listed_restored_and_deleted() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let empty = app.get("/api/backups").await.json();
    assert_eq!(empty["backups"], json!([]));
    assert!(empty["note"].as_str().unwrap().contains("不含设置"));
    let task = app.post("/api/backups", json!({})).await.json();
    assert_eq!(
        (&task["kind"], &task["trigger"]),
        (&json!("backup"), &json!("manual"))
    );
    eventually("the backup finishes", || last_task(&rig) == TaskState::Done).await;

    let listed = app.get("/api/backups").await.json();
    let name = listed["backups"][0]["name"].as_str().unwrap().to_owned();
    assert!(name.starts_with("mediatree_backup_"), "{name}");
    assert!(listed["backups"][0]["size"].as_u64().unwrap() > 100_000);
    assert!(listed["backups"][0]["created_at"].is_u64());

    rig.add_category("later");
    let restored = app
        .post(&format!("/api/backups/{name}/restore"), json!({}))
        .await;
    assert_eq!(restored.json()["ok"], true);
    assert_eq!(count(&rig.database(), "categories"), 0);

    let uri = format!("/api/backups/{name}");
    let deleted = app.request(Method::DELETE, &uri, None).await;
    assert_eq!(deleted.text(), r#"{"ok":true}"#);
    assert_eq!(app.request(Method::DELETE, &uri, None).await.status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_backup_files_can_be_named() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    fs::create_dir_all(rig.backups()).unwrap();
    std::os::unix::fs::symlink(rig.database(), rig.backups().join("link.db")).unwrap();
    fs::write(rig.backups().join("schedule.json"), "{}").unwrap();
    for name in [
        "..%2Fbrowser.db",
        "%2Fetc%2Fpasswd",
        "schedule.json",
        ".partial-x.db",
        "link.db",
        "missing.db",
    ] {
        let uri = format!("/api/backups/{name}");
        let reply = app.request(Method::DELETE, &uri, None).await;
        assert_eq!(reply.status, 404, "{name}");
        let reply = app.post(&format!("{uri}/restore"), json!({})).await;
        assert_eq!(reply.status, 404, "{name}");
    }
    assert!(rig.database().exists());
}
