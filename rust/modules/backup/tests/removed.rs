//! DIFF-121：扫描清理掉的影片存在 `removed/`，备份和恢复都不能把它弄丢。

mod support;

use std::fs;
use std::sync::Arc;

use mt_store::removed::now_ms;
use support::{archive, count, download, file, members, upload, Rig};

const FULL: &str = "/api/backup?backup_type=full";

fn paths(rig: &Rig) -> Vec<String> {
    let grant = mt_store::ReadGrant::all_tables(["movies"]);
    let store = mt_store::open_readonly(&rig.database(), grant).unwrap();
    let mut statement = store
        .connection()
        .prepare("SELECT path FROM movies ORDER BY path")
        .unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// 备份前清理第一部，备份后清理第二部，恢复之后两部都只能有一条记录。
async fn restore_after_two_cleanups(uri: &str, name: &str) -> (Rig, [usize; 2]) {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let before = paths(&rig);
    let (root, first) = rig.clean_up(1);
    let backup = download(&app, uri).await.body;
    let saved = rig.removed("removed");
    let (other, second) = rig.clean_up(2);
    let current = rig.removed("removed");
    assert_eq!((saved.len(), current.len()), (1, 2));
    assert_eq!(rig.movies(), 22);

    let reply = app.send(upload(name, &backup)).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(rig.movies(), 23);
    let kept = [rig.removed("removed"), rig.removed("removed.pre-restore")].map(|it| it.len());

    assert_eq!(rig.bring_back(&root, &first), 1);
    // 第二部已经在库里。storaged 可能换掉它，也可能不动，但不会多出一条。
    rig.bring_back(&other, &second);
    assert_eq!(paths(&rig), before);
    drop(app);
    (rig, kept)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_restore_replaces_the_archive_and_keeps_the_old_one() {
    let (rig, kept) = restore_after_two_cleanups(FULL, "backup.tar.gz").await;
    assert_eq!(kept, [1, 2]);
    rig.assert_no_leftovers();

    // 这次没有换下任何存档，上次留的不能被空目录盖掉。
    let app = rig.app().await;
    let kept = rig.removed("removed.pre-restore");
    rig.save_removed(&format!("{}-0.jsonl", now_ms()), 901);
    let saved = rig.removed("removed");
    let backup = download(&app, FULL).await.body;
    fs::remove_dir_all(rig.data.join("removed")).unwrap();
    let reply = app.send(upload("backup.tar.gz", &backup)).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(rig.removed("removed"), saved);
    assert_eq!(rig.removed("removed.pre-restore"), kept);
}

/// 恢复核心备份是最常见的操作，不能顺带失去之前清理掉的影片。
#[tokio::test(flavor = "multi_thread")]
async fn a_core_restore_leaves_the_archive_alone() {
    let (rig, kept) = restore_after_two_cleanups("/api/backup", "backup.db").await;
    assert_eq!(kept, [2, 0]);
    rig.assert_no_leftovers();
}

/// 做快照期间恢复了一部、清理了一部：两部都要在备份里。
#[tokio::test(flavor = "multi_thread")]
async fn changes_during_the_snapshot_are_not_lost() {
    let rig = Arc::new(Rig::new().await);
    let app = rig.app().await;
    let now = now_ms();
    let [restored, cleaned, unfinished] =
        ["0.jsonl", "1.jsonl", "2.jsonl.mt-1.tmp"].map(|end| format!("{now}-{end}"));
    rig.save_removed(&restored, 901);
    let folder = rig.data.join(mt_store::removed::library_folder("/gone"));
    rig.world.storaged().on("admin.snapshot", {
        let (storaged, data) = (Arc::clone(&rig.storaged), Arc::downgrade(&rig));
        let (folder, restored) = (folder.clone(), restored.clone());
        let (cleaned, unfinished) = (cleaned.clone(), unfinished.clone());
        move |args| {
            fs::remove_file(folder.join(&restored)).unwrap();
            let rig = data.upgrade().unwrap();
            rig.save_removed(&cleaned, 902);
            rig.save_removed(&unfinished, 903);
            let done =
                tokio::task::block_in_place(|| storaged.command("backup", "admin.snapshot", args));
            Ok(done.unwrap())
        }
    });
    let backup = download(&app, FULL).await.body;
    let packed: Vec<_> = members(&backup)
        .into_iter()
        .map(|member| member.0)
        .collect();
    let library = mt_store::removed::library_folder("/gone");
    let expected = [restored, cleaned].map(|name| format!("{library}/{name}"));
    assert!(
        expected.iter().all(|name| packed.contains(name)),
        "{packed:?}"
    );
    assert!(
        !packed.iter().any(|name| name.ends_with(".tmp")),
        "{packed:?}"
    );
    rig.assert_no_leftovers();
}

/// 换库失败时原来的存档放回去，期间新写的也留着。
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_restore_puts_everything_back() {
    let rig = Arc::new(Rig::new().await);
    let app = rig.app().await;
    let now = now_ms();
    let name = |number: u32| format!("{now}-{number}.jsonl");
    rig.save_removed(&name(0), 901);
    rig.save_removed(&name(1), 902);
    let backup = download(&app, FULL).await.body;
    rig.save_removed(&name(0), 903);
    fs::remove_file(
        rig.data
            .join(mt_store::removed::library_folder("/gone"))
            .join(name(1)),
    )
    .unwrap();
    rig.save_removed(&name(2), 904);
    let mut expected = rig.removed("removed");

    rig.world.storaged().on("admin.restore", {
        let (rig, written) = (Arc::downgrade(&rig), name(3));
        move |_| {
            let rig = rig.upgrade().unwrap();
            assert_eq!(rig.removed("removed").len(), 2);
            rig.save_removed(&written, 905);
            Err((409, "restore_rejected".to_owned()))
        }
    });
    let reply = app.send(upload("backup.tar.gz", &backup)).await;
    assert_ne!(reply.status, 200);
    let found = rig.removed("removed");
    assert_eq!(found.len(), 3);
    assert!(found[&name(3)].contains("905"));
    expected.insert(name(3), found[&name(3)].clone());
    assert_eq!(found, expected);
    assert!(rig.removed("removed.pre-restore").is_empty());
    rig.assert_no_leftovers();
}

/// 存档要与数据库配套。没有数据库，或备份里没有存档时，现有的不动。
#[tokio::test(flavor = "multi_thread")]
async fn an_archive_without_a_matching_pair_changes_nothing() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let python = download(&app, FULL).await.body;
    assert!(!members(&python)
        .iter()
        .any(|(name, ..)| name.starts_with("removed")));
    let name = format!("{}-0.jsonl", now_ms());
    rig.save_removed(&name, 901);
    let before = rig.removed("removed");

    let foreign = format!("{}/1-0.jsonl", mt_store::removed::library_folder("/gone"));
    let covers = archive(&[file("covers/a.jpg", "a"), file(&foreign, "x")]);
    for backup in [&python[..], &covers[..]] {
        let reply = app.send(upload("backup.tar.gz", backup)).await;
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(rig.removed("removed"), before);
    }
    let reply = app
        .send(upload("backup.tar.gz", &archive(&[file(&foreign, "x")])))
        .await;
    assert_eq!(reply.status, 400);
    assert_eq!(rig.removed("removed"), before);
    assert_eq!(count(&rig.database(), "movies"), 24);
}
