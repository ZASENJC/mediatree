//! 正在使用的数据库已经损坏：备份说明原因，三种恢复方式都能用，旧文件留底。

mod support;

use std::fs;

use sdk::testkit::{eventually, Reply};
use sdk::TaskState;
use serde_json::{json, Value};
use support::{count, detail, download, upload, Damage, Rig};

const EXPLAINED: &str = "数据库已损坏，无法备份。请先用以前的备份恢复，已有的备份都还在";

/// 恢复成功，原来的文件一个字节不差地留着，并且告诉了用户在哪里。
fn assert_restored(rig: &Rig, reply: &Reply, damaged: &[u8]) {
    assert_eq!(reply.status, 200, "{}", reply.text());
    let kept = rig.damaged_copies().pop().unwrap();
    assert_eq!(fs::read(kept.join("browser.db")).unwrap(), damaged);
    let reply = reply.json();
    let notice = reply["notice"].as_str().unwrap();
    let name = kept.file_name().unwrap().to_str().unwrap();
    assert!(
        notice.contains(&format!("数据目录的 {name} 文件夹")),
        "{notice}"
    );
    assert!(notice.contains("占用 1 MB"), "{notice}");
    assert!(notice.contains("可以手动删除"), "{notice}");
    assert_eq!(rig.movies(), 24);
    rig.assert_no_leftovers();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_database_can_be_restored_in_every_way() {
    for damage in [
        Damage::Index,
        Damage::Movies,
        Damage::Schema,
        Damage::Header,
    ] {
        let rig = Rig::new().await;
        let app = rig.app().await;
        let cover = rig.data.join("covers/a.jpg");
        fs::create_dir(rig.data.join("covers")).unwrap();
        fs::write(&cover, "saved").unwrap();
        let core = download(&app, "/api/backup").await.body;
        let full = download(&app, "/api/backup?backup_type=full").await.body;
        fs::write(rig.backups().join("mine.db"), &core).unwrap();
        fs::write(rig.backups().join("mine.tar.gz"), &full).unwrap();

        let content = rig.damage(damage);
        fs::write(&cover, "current").unwrap();
        let saved = app.get("/api/backups").await.json()["backups"].clone();
        for kind in ["core", "full"] {
            let reply = download(&app, &format!("/api/backup?backup_type={kind}")).await;
            assert_eq!(reply.status, 500, "{damage:?} {kind}");
            assert_eq!(detail(&reply), EXPLAINED);
        }
        let tasks = rig.world.host().tasks().len();
        app.post("/api/backups", json!({})).await;
        eventually("the backup fails", || {
            let done = rig.world.host().tasks();
            done.len() > tasks && done.last().unwrap().state == TaskState::Failed
        })
        .await;
        let failed = rig.world.host().tasks().pop().unwrap();
        assert!(
            format!("{failed:?}").contains(EXPLAINED),
            "{damage:?}: {failed:?}"
        );
        let listed = app.get("/api/backups").await.json();
        assert_eq!(listed["backups"], saved, "{damage:?}");
        rig.assert_no_leftovers();
        assert_eq!(fs::read(rig.database()).unwrap(), content, "{damage:?}");

        let reply = app.send(upload("a.tar.gz", &full)).await;
        assert_restored(&rig, &reply, &content);
        assert_eq!(fs::read_to_string(&cover).unwrap(), "saved");
        for (uri, body) in [
            ("/api/backups/mine.db/restore", json!({})),
            ("/api/backups/mine.tar.gz/restore", json!({})),
            (
                "/api/restore",
                json!({ "path": rig.backups().join("mine.db") }),
            ),
        ] {
            let content = rig.damage(damage);
            let before = rig.damaged_copies().len();
            assert_restored(&rig, &app.post(uri, body).await, &content);
            assert_eq!(rig.damaged_copies().len(), before + 1, "{uri}");
        }

        // 恢复之后一切如常，也不再提损坏。
        let reply = download(&app, "/api/backup").await;
        assert_eq!(reply.status, 200);
        let again = app.send(upload("a.db", &reply.body)).await.json();
        assert_eq!(again["notice"], Value::Null);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_backup_leaves_a_damaged_database_as_it_was() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let mut bad = download(&app, "/api/backup").await.body.to_vec();
    bad[21 * 4096..22 * 4096].fill(0);
    let content = rig.damage(Damage::Header);
    let reply = app.send(upload("a.db", &bad)).await;
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(detail(&reply).contains("原数据未改动"));
    assert_eq!(fs::read(rig.database()).unwrap(), content);
    assert!(rig.damaged_copies().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_database_counts_as_a_new_one() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let core = download(&app, "/api/backup").await.body;
    rig.storaged.kill();
    for suffix in ["-wal", "-shm"] {
        let _ = fs::remove_file(rig.data.join(format!("browser.db{suffix}")));
    }
    fs::write(rig.database(), "").unwrap();
    rig.storaged.restart();
    let reply = app.send(upload("a.db", &core)).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.json()["notice"], Value::Null);
    assert_eq!(count(&rig.database(), "movies"), 24);
}
