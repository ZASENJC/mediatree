//! Processes that die, mounts that go away.

mod support;

use std::fs;
use std::time::Duration;

use sdk::testkit::eventually;
use sdk::{EventType, TaskState};
use serde_json::json;
use support::Rig;

#[tokio::test(flavor = "multi_thread")]
async fn a_library_survives_renames_deletions_and_a_lost_mount() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for index in 1..=30 {
        rig.write(&format!("anime/Show/{index:02}.mkv"), index);
    }
    let module = rig.spawn(1).await;
    let scan = async || {
        module
            .get(&format!("/api/scan?wait=0&media_root={root}"))
            .await;
        let task = rig.settled().await;
        assert_eq!(task.state, TaskState::Done, "{}", module.logs());
        task.result
    };
    assert_eq!(scan().await["total"], 30);
    for (index, movie) in rig.movies().iter().enumerate() {
        rig.watch(movie, 60.0 + index as f64).await;
    }
    let before = rig.movies();
    assert!(before.iter().all(|movie| movie.position.is_some()));

    // DIFF-111: a new name is the same movie.
    let show = rig.media.join("anime/Show");
    fs::rename(show.join("30.mkv"), show.join("31.mkv")).unwrap();
    let result = scan().await;
    assert_eq!(
        (&result["total"], &result["removed"]),
        (&30.into(), &0.into())
    );
    let after = rig.movies();
    assert_eq!(after[..29], before[..29]);
    assert_eq!(after[29].path, rig.path("anime/Show/31.mkv"));
    assert_eq!(
        (after[29].id, after[29].position),
        (before[29].id, before[29].position)
    );

    fs::remove_file(show.join("31.mkv")).unwrap();
    assert_eq!(scan().await["removed"], 1);
    assert_eq!(rig.movies(), before[..29]);

    // The mount disappears: first an empty directory, then nothing at all, then half of it.
    let parked = rig.world.dir().join("parked");
    fs::rename(&show, &parked).unwrap();
    let result = scan().await;
    assert!(result["cleanup_skipped"]
        .as_str()
        .unwrap()
        .starts_with("media root is reachable but no media files were found"));
    let status = module.get("/api/scan/status").await.json();
    assert_eq!(
        status["roots"][&root]["cleanup_skipped"],
        result["cleanup_skipped"]
    );
    fs::remove_dir(rig.media.join("anime")).unwrap();
    assert_eq!(
        scan().await["cleanup_skipped"],
        "media root is missing (mount unavailable?)"
    );
    fs::create_dir_all(&show).unwrap();
    for index in 1..=9 {
        fs::copy(parked.join("01.mkv"), show.join(format!("{index:02}.mkv"))).unwrap();
    }
    let result = scan().await;
    let reason = result["cleanup_skipped"].as_str().unwrap();
    let expected = "一下子少了一半以上的影片，可能是磁盘没有连上，20 部影片找不到文件";
    assert!(reason.contains(expected), "{reason}");
    assert_eq!(rig.movies(), before[..29]);

    fs::remove_dir_all(&show).unwrap();
    fs::rename(&parked, &show).unwrap();
    let result = scan().await;
    assert_eq!(
        (&result["total"], &result["removed"]),
        (&29.into(), &0.into())
    );
    assert_eq!(rig.movies(), before[..29]);
}

// DIFF-031: libraries scanned by Python are full of codes such as `X2-64`.
#[tokio::test(flavor = "multi_thread")]
async fn a_rescan_replaces_encoder_codes_and_keeps_what_users_did() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    rig.touch("anime/Show [Ma10p_1080p]/Show [01][x265_flac].mkv");
    rig.touch("anime/ABP-123/ABP-123.x264.mkv");
    let module = rig.spawn(1).await;
    let scan = async || {
        module
            .get(&format!("/api/scan?wait=0&media_root={root}"))
            .await;
        assert_eq!(rig.settled().await.state, TaskState::Done);
    };
    scan().await;
    for movie in rig.movies() {
        rig.watch(&movie, 60.0).await;
    }
    let sql = "UPDATE movies SET code = 'MA-10', title = '剧名' WHERE path LIKE '%Show%'; \
               UPDATE user_data SET is_favorite = 1;";
    rig.edit(sql);
    let before = rig.movies();

    scan().await;
    assert_eq!(rig.movies(), before);
    let column = |sql| rig.column(sql);
    assert_eq!(
        column("SELECT code FROM movies ORDER BY path"),
        ["ABP-123", "Show"]
    );
    assert_eq!(column("SELECT title FROM movies ORDER BY path")[1], "剧名");
    let favorites = "SELECT CAST(count(*) AS TEXT) FROM user_data WHERE is_favorite = 1";
    assert_eq!(column(favorites), ["2"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_scan_is_finished_by_the_next_process() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for index in 0..3000 {
        rig.touch(&format!("anime/{index:04}/movie.mkv"));
    }
    let mut module = rig.spawn(1).await;
    module
        .get(&format!("/api/scan?wait=0&media_root={root}"))
        .await;
    eventually("rows arrive", || rig.movies().len() >= 400).await;
    module.kill();
    rig.world.host().interrupt_tasks();
    let before = rig.movies();
    assert!(before.len() < 3000, "the scan was already over");

    let _next = rig.spawn(2).await;
    rig.world.host().set_current_generation(2);
    let task = rig.settled().await;
    assert_eq!(task.state, TaskState::Done);
    assert_eq!(task.checkpoint["resumes"], 1);
    assert_eq!(
        (&task.result["total"], &task.result["removed"]),
        (&3000.into(), &0.into())
    );
    assert_eq!(rig.world.host().tasks().len(), 1);
    let after = rig.movies();
    assert_eq!(after.len(), 3000);
    assert!(before.iter().all(|movie| after.contains(movie)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_that_keeps_being_interrupted_fails() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    rig.world.host().add_task(json!({
        "owner": "scan",
        "kind": "scan",
        "scope": format!("library:{root}"),
        "trigger": "manual",
        "state": "interrupted",
        "checkpoint": { "resumes": 5 },
    }));
    let _module = rig.spawn(1).await;
    let task = rig.settled().await;
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error, "扫描多次中断，已停止；请重新扫描");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_outlives_a_storaged_restart() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for index in 0..3000 {
        rig.touch(&format!("anime/{index:04}/movie.mkv"));
    }
    let module = rig.spawn(1).await;
    module
        .get(&format!("/api/scan?wait=0&media_root={root}"))
        .await;
    eventually("rows arrive", || rig.movies().len() >= 400).await;
    rig.kill_storaged();
    tokio::time::sleep(Duration::from_millis(500)).await;
    rig.start_storaged();
    let task = rig.settled_within(Duration::from_secs(60)).await;
    assert_eq!(
        task.state,
        TaskState::Done,
        "{:?}\n{}",
        task.error,
        module.logs()
    );
    assert_eq!(rig.movies().len(), 3000);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_generation_scans_again_after_the_old_one() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for index in 0..1200 {
        rig.touch(&format!("anime/{index:04}/movie.mkv"));
    }
    let (old, new) = (rig.spawn(1).await, rig.spawn(2).await);
    let uri = format!("/api/scan?wait=0&media_root={root}");
    let first = old.get(&uri).await.json()["roots"][0].clone();
    eventually("rows arrive", || rig.movies().len() >= 400).await;
    rig.touch("anime/0000/new.mkv");
    let second = new.get(&uri).await.json()["roots"][0].clone();
    assert_eq!(
        (&second["queued"], &second["task_id"]),
        (&true.into(), &first["task_id"])
    );
    eventually("the second scan starts", || {
        rig.world.host().tasks().len() == 2
    })
    .await;
    assert_eq!(rig.settled().await.result["total"], 1201);
    assert_eq!(rig.movies().len(), 1201);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restored_database_is_scanned_from_the_beginning() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    let backup = rig.world.dir().join("data/backups/before.db");
    rig.command("backup", "admin.snapshot", json!({ "dest": backup }))
        .await;
    for index in 0..1200 {
        rig.touch(&format!("anime/{index:04}/movie.mkv"));
    }
    let module = rig.spawn(1).await;
    module
        .get(&format!("/api/scan?wait=0&media_root={root}"))
        .await;
    eventually("rows arrive", || rig.movies().len() >= 400).await;
    // storaged ends every lease, so nothing based on the old ids can be written.
    rig.command("backup", "admin.restore", json!({ "src": backup }))
        .await;
    let host = rig.world.host();
    host.emit(EventType::DatabaseRestored, "", json!({}));

    let task = rig.settled().await;
    assert_eq!(task.state, TaskState::Done, "{}", module.logs());
    assert!(module.logs().contains("the database was restored"));
    assert_eq!((host.tasks().len(), host.published().len()), (1, 1));
    assert_eq!(rig.movies().len(), 1200);
}
