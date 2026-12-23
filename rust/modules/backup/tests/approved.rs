//! 批准过的差异：金标记录的是 Python 的旧行为，这里测改后的行为。

mod support;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use sdk::testkit::eventually;
use serde_json::json;
use support::{count, download, upload, Rig};

/// 三张保留孤立记录的表，按主键排列的原始内容。
fn raw_rows(database: &Path) -> Vec<String> {
    let grant = mt_store::ReadGrant::all_tables(["tags", "user_data", "categories"]);
    let store = mt_store::open_readonly(database, grant).unwrap();
    let mut rows = Vec::new();
    for query in [
        "SELECT id || '|' || movie_id || '|' || tag FROM tags ORDER BY id",
        "SELECT user_id || '|' || item_id || '|' || playback_position_ticks || '|' || is_favorite
         FROM user_data ORDER BY user_id, item_id",
        "SELECT id || '|' || name || '|' || movie_ids FROM categories ORDER BY id",
    ] {
        let mut statement = store.connection().prepare(query).unwrap();
        let found = statement.query_map([], |row| row.get(0)).unwrap();
        rows.extend(found.map(Result::<String, _>::unwrap));
    }
    rows
}

/// DIFF-092：孤立记录原样保留，并在响应里报告条数。
#[tokio::test(flavor = "multi_thread")]
async fn orphans_survive_byte_for_byte_and_are_counted() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let copy = rig.world.dir().join("with-orphans.db");
    std::fs::write(&copy, download(&app, "/api/backup").await.body).unwrap();
    let (connection, _) = mt_store::open_and_migrate(&copy).unwrap();
    connection
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO tags (movie_id, tag) VALUES (1, 'kept'), (901, 'gone');
             INSERT INTO user_data (user_id, item_id, playback_position_ticks, is_favorite)
             VALUES ('web', '1', 5, 1), ('web', '902', 7, 0);
             INSERT INTO categories (name, movie_ids)
             VALUES ('mixed', '[1,90,90,91]'), ('spaced', '[ 1,  2 ]');
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
    drop(connection);
    let expected = raw_rows(&copy);
    assert_eq!(expected.len(), 6);

    let content = std::fs::read(&copy).unwrap();
    let body = app.send(upload("mine.db", &content)).await.json();
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(raw_rows(&rig.database()), expected);
    // 按行计：标签、观看记录、分类各一行，分类里引用了几部不存在的影片不影响。
    assert_eq!(body["orphan_count"], 3);
    let notice = body["notice"].as_str().unwrap();
    assert!(notice.contains("3 条"), "{notice}");
}

/// DIFF-007：换库期间暂停写入，旧库未落盘的写入不会混进恢复后的库。
#[tokio::test(flavor = "multi_thread")]
async fn writes_during_a_restore_go_to_one_database_or_the_other() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let backup = download(&app, "/api/backup").await.body;
    let stop = Arc::new(AtomicBool::new(false));
    let writer = std::thread::spawn({
        let (storaged, stop) = (Arc::clone(&rig.storaged), Arc::clone(&stop));
        move || {
            let mut accepted = Vec::new();
            for number in 0.. {
                let name = format!("write-{number}");
                let args = json!({ "name": name });
                match storaged.command("catalog", "catalog.categories.create", &args) {
                    Ok(_) => accepted.push(name),
                    Err((status, _)) => assert_eq!(status, 409, "{name}"),
                }
                if stop.load(Ordering::SeqCst) {
                    break;
                }
            }
            accepted
        }
    });
    let written = || count(&rig.database(), "categories");
    eventually("some writes land", || written() >= 5).await;
    let reply = app.send(upload("mine.db", &backup)).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let after = written();
    eventually("writing goes on", || written() >= after + 5).await;
    stop.store(true, Ordering::SeqCst);
    let accepted = tokio::task::block_in_place(|| writer.join().unwrap());

    let kept: Vec<String> = raw_rows(&rig.database())
        .iter()
        .map(|row| row.split('|').nth(1).unwrap().to_owned())
        .collect();
    assert!(kept.len() < accepted.len(), "the old writes are gone");
    assert_eq!(kept, accepted[accepted.len() - kept.len()..]);
    // 快照会做完整性检查，不通过就不是 200。
    assert_eq!(download(&app, "/api/backup").await.status, 200);
}
