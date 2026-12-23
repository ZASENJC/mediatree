//! 两个恢复接口：参数校验与金标一致，失败时原数据不变。

mod support;

use std::fs;
use std::path::Path;

use axum::http::Request;
use backup::Backup;
use sdk::testkit::Reply;
use serde_json::{json, Value};
use support::{archive, count, detail, download, file, golden, sha256, upload, Member, Rig};
use tar::EntryType;

fn cases(file: &str) -> Vec<Value> {
    golden(file).as_array().unwrap().clone()
}

/// 状态码与响应体都和金标相同；`orphan_count` 是批准过的差异（DIFF-092）。
fn assert_golden(case: &Value, reply: &Reply) {
    let name = case["case"].as_str().unwrap();
    let expected = &case["response"];
    assert_eq!(
        reply.status,
        expected["status"].as_u64().unwrap() as u16,
        "{name}"
    );
    match expected["body_text"].as_str() {
        Some(body) => assert_eq!(reply.text(), body, "{name}"),
        None => assert_eq!(reply.json()["ok"], true, "{name}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn path_validation_matches_the_recorded_answers() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let work = rig.world.dir().canonicalize().unwrap();
    let valid = download(&app, "/api/backup").await.body;
    fs::write(work.join("outside.db"), &valid).unwrap();
    for name in ["ok.db", "big.DB"] {
        fs::write(rig.backups().join(name), &valid).unwrap();
    }
    fs::write(rig.backups().join("nota.db.txt"), "x").unwrap();
    fs::write(rig.backups().join("nota.gz"), "not gzip").unwrap();
    std::os::unix::fs::symlink(
        work.join("outside.db"),
        rig.backups().join("link_to_outside.db"),
    )
    .unwrap();

    for case in cases("path_validation.json") {
        let mut payload = case["payload"].clone();
        if let Some(path) = payload["path"].as_str() {
            let up = "../".repeat(std::env::current_dir().unwrap().components().count());
            let path = path.replace("../../../../..", up.trim_end_matches('/'));
            payload["path"] = json!(path.replace("${WORKDIR}", work.to_str().unwrap()));
        }
        let reply = app.post("/api/restore", payload).await;
        if case["case"] == "path.gz_inside" {
            // DIFF-067：Python 是 500，这里说明原因。
            assert_eq!(reply.status, 400);
            assert!(detail(&reply).contains("原数据未改动"));
        } else {
            assert_golden(&case, &reply);
        }
    }
    assert_eq!(rig.movies(), 24);
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_validation_matches_and_invalid_files_leave_the_database_alone() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let before = sha256(&rig.database());
    for case in cases("upload_validation.json") {
        let name = case["case"].as_str().unwrap();
        let reply = match case["filename"].as_str() {
            None => {
                app.send(
                    Request::post("/api/restore/upload")
                        .body("".into())
                        .unwrap(),
                )
                .await
            }
            Some(filename) => {
                let size = case["content_bytes"].as_u64().unwrap() as usize;
                let content: Vec<u8> = b"not a database at all"
                    .iter()
                    .copied()
                    .cycle()
                    .take(size)
                    .collect();
                app.send(upload(filename, &content)).await
            }
        };
        // DIFF-067：垃圾文件与空文件在 Python 里会毁掉或清空正式库。
        if matches!(
            name,
            "upload.db_not_sqlite" | "upload.gz_not_tar" | "upload.empty_db"
        ) {
            assert_eq!(reply.status, 400, "{name}");
            assert!(detail(&reply).contains("原数据未改动"), "{name}");
        } else {
            assert_golden(&case, &reply);
        }
        assert_eq!(sha256(&rig.database()), before, "{name}");
    }
    rig.assert_no_leftovers();
}

#[tokio::test(flavor = "multi_thread")]
async fn malicious_archives_are_refused_before_anything_is_written() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let outside = rig.world.dir().join("outside");
    fs::create_dir(&outside).unwrap();
    let before = sha256(&rig.database());
    for case in cases("archive_traversal.json") {
        let Some(recorded) = case["archive_members"].as_array() else {
            continue;
        };
        let members: Vec<_> = recorded
            .iter()
            .map(|member| {
                let name = member["name"].as_str().unwrap();
                Member {
                    name: name.replace("${WORKDIR}", rig.world.dir().to_str().unwrap()),
                    kind: match member["kind"].as_str().unwrap() {
                        "sym" => EntryType::Symlink,
                        "lnk" => EntryType::Link,
                        _ => EntryType::Regular,
                    },
                    content: Vec::new(),
                }
            })
            .collect();
        let reply = app.send(upload("backup.tar.gz", &archive(&members))).await;
        assert_golden(&case, &reply);
    }
    assert_eq!(sha256(&rig.database()), before);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    rig.assert_no_leftovers();
}

/// 建一个表结构完整、没有影片的数据库。
fn create_empty(path: &Path, page_size: u64) {
    let (connection, _) = mt_store::open_and_migrate(path).unwrap();
    let sql = format!("PRAGMA journal_mode = DELETE; PRAGMA page_size = {page_size}; VACUUM;");
    connection.execute_batch(&sql).unwrap();
    drop(connection);
    let header = fs::read(path).unwrap();
    let stored = u16::from_be_bytes([header[16], header[17]]);
    assert_eq!(u64::from(stored), page_size);
}

/// 别的进程还开着旧库、旧库有未落盘的写入时，恢复出来的库里不能混进旧数据。
///
/// Python 在这三种情形下都会损坏数据库（`f06.json` 是其中第一种的另一次录制）。
/// 页大小与现有库不同的备份不能直接替换，规格要求拒绝。
#[tokio::test(flavor = "multi_thread")]
async fn nothing_of_the_old_database_survives_a_restore() {
    let after = &golden("restore_matrix.json")[0]["integrity_after"];
    let damaged = &golden("f06.json")[0]["integrity_after"];
    assert_ne!(damaged["integrity_check"], after["integrity_check"]);
    let forms = cases("f06_repro.json");
    let succeeded: Value =
        serde_json::from_str(forms[0]["restore"]["body"].as_str().unwrap()).unwrap();
    for form in &forms {
        let name = form["form"].as_str().unwrap();
        let rig = Rig::new().await;
        let app = rig.app().await;
        let candidate = rig.backups().join("empty.db");
        fs::create_dir_all(rig.backups()).unwrap();
        let page_size = form["candidate"]["page_size"].as_u64().unwrap();
        create_empty(&candidate, page_size);

        rig.add_category("still in the log");
        let log = rig.data.join("browser.db-wal");
        assert!(fs::metadata(&log).unwrap().len() > 0, "{name}");
        let grant = mt_store::ReadGrant::all_tables(["movies"]);
        let held = mt_store::open_readonly(&rig.database(), grant).unwrap();
        let mut statement = held.connection().prepare("SELECT id FROM movies").unwrap();
        let mut rows = statement.query([]).unwrap();
        assert!(rows.next().unwrap().is_some(), "{name}");

        let reply = app.post("/api/restore", json!({ "path": candidate })).await;
        if page_size != forms[0]["candidate"]["page_size"] {
            assert_eq!(reply.status, 400, "{name}");
            assert_eq!(rig.movies(), 24);
            assert_eq!(count(&rig.database(), "categories"), 1);
            continue;
        }
        assert_eq!(reply.status, 200, "{name}: {}", reply.text());
        assert_eq!(reply.json()["ok"], succeeded["ok"]);
        assert_eq!(reply.json()["message"], succeeded["message"]);
        for table in [
            "categories",
            "library_settings",
            "movies",
            "tags",
            "user_data",
        ] {
            assert_eq!(
                json!(count(&rig.database(), table)),
                after[table],
                "{name} {table}"
            );
        }
        // 快照会做完整性检查，不通过就不是 200。
        assert_eq!(download(&app, "/api/backup").await.status, 200, "{name}");
        rig.add_category("written afterwards");
        assert_eq!(count(&rig.database(), "categories"), 1, "{name}");
    }
}

/// DIFF-066：Python 没有上限，51 KB 的归档能写满 50 MB。
#[tokio::test(flavor = "multi_thread")]
async fn oversized_archives_are_refused() {
    let rig = Rig::new().await;
    let limits = mt_fs::Limits {
        max_members: 3,
        max_total_bytes: 1024,
        max_member_bytes: 1024,
    };
    let app = rig
        .world
        .mount(|platform| Backup::new(platform).unwrap().with_limits(limits))
        .await;
    // 上限取两者中较大的：给定值，或当前库的 10 倍。
    let allowed = fs::metadata(rig.database()).unwrap().len() * 10;
    let bomb = [file("covers/bomb.bin", vec![0; allowed as usize + 1])];
    let reply = app.send(upload("backup.tar.gz", &archive(&bomb))).await;
    assert_eq!(reply.status, 400);
    assert!(detail(&reply).contains("上限"), "{}", detail(&reply));
    let crowd: Vec<_> = (0..4)
        .map(|index| file(&format!("covers/{index}"), "x"))
        .collect();
    let reply = app.send(upload("backup.tar.gz", &archive(&crowd))).await;
    assert_eq!(reply.status, 400);
    assert!(detail(&reply).contains("超过 3 个"));
    assert!(!rig.data.join("covers").exists());
    rig.assert_no_leftovers();

    // 自己的备份再大也能恢复：图片几乎不能压缩，上限跟着文件大小走。
    let mut seed = 1_u32;
    let mut noise = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 24) as u8
    };
    let picture: Vec<u8> = (0..allowed + 1).map(|_| noise()).collect();
    let mut covers = vec![file("covers/large.jpg", picture)];
    covers.extend((0..4).map(|index| file(&format!("covers/{index}"), "x")));
    let reply = app.send(upload("backup.tar.gz", &archive(&covers))).await;
    assert_eq!(reply.status, 200, "{}", detail(&reply));
    assert_eq!(
        fs::metadata(rig.data.join("covers/large.jpg"))
            .unwrap()
            .len(),
        allowed + 1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_backup_brings_back_the_database_and_artwork_only() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    fs::create_dir_all(rig.data.join("covers/ab")).unwrap();
    fs::write(rig.data.join("covers/ab/1.jpg"), "saved").unwrap();
    fs::write(rig.data.join("config.json"), "current").unwrap();
    let full = download(&app, "/api/backup?backup_type=full").await.body;

    rig.add_category("later");
    fs::write(rig.data.join("covers/ab/1.jpg"), "changed").unwrap();
    fs::write(rig.data.join("covers/new.jpg"), "new").unwrap();
    let reply = app.send(upload("mine.tar.gz", &full)).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["message"], "Backup restored successfully");
    assert_eq!(count(&rig.database(), "categories"), 0);
    assert_eq!(rig.movies(), 24);
    let read = |name: &str| fs::read_to_string(rig.data.join(name)).unwrap();
    assert_eq!(read("covers/ab/1.jpg"), "saved");
    assert_eq!(read("covers/new.jpg"), "new");
    assert_eq!(read("config.json"), "current");
    rig.assert_no_leftovers();

    fs::write(rig.backups().join("full.tar.gz"), &full).unwrap();
    let path = rig.backups().join("full.tar.gz");
    let reply = app.post("/api/restore", json!({ "path": path })).await;
    assert_eq!(reply.json()["message"], "Full backup restored successfully");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archive_never_replaces_settings_or_accounts() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    fs::write(rig.data.join("config.json"), "current").unwrap();
    let members = [
        file("config.json", "from the archive"),
        file("covers/a.jpg", "a"),
    ];
    let reply = app.send(upload("backup.tar.gz", &archive(&members))).await;
    assert_eq!(reply.status, 200);
    assert_eq!(fs::read(rig.data.join("config.json")).unwrap(), b"current");
    assert!(rig.data.join("covers/a.jpg").exists());
}

/// DIFF-126：Python 什么也没有恢复，却回答成功。
#[tokio::test(flavor = "multi_thread")]
async fn diff_126_an_archive_with_nothing_to_restore_is_refused() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let settings = archive(&[file("config.json", "from the archive")]);
    let reply = app.send(upload("backup.tar.gz", &settings)).await;
    assert_eq!(reply.status, 400);
    assert!(detail(&reply).contains("不是 MediaTree 的备份"));
    assert!(!rig.data.join("config.json").exists());
    rig.assert_no_leftovers();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_orphan_count_is_passed_through_when_reported() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let content = download(&app, "/api/backup").await.body;
    rig.world
        .storaged()
        .respond("admin.restore", json!({ "orphan_count": 0 }));
    let reply = app.send(upload("a.db", &content)).await;
    assert_eq!(
        reply.text(),
        r#"{"ok":true,"message":"Backup restored successfully","orphan_count":0}"#
    );
    rig.world.storaged().respond("admin.restore", json!({}));
    let reply = app.send(upload("a.db", &content)).await;
    assert_eq!(
        reply.text(),
        r#"{"ok":true,"message":"Backup restored successfully"}"#
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_database_leaves_artwork_alone_too() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    fs::create_dir(rig.data.join("covers")).unwrap();
    fs::write(rig.data.join("covers/a.jpg"), "current").unwrap();
    let before = sha256(&rig.database());
    let members = [file("browser.db", "garbage"), file("covers/a.jpg", "other")];
    let reply = app.send(upload("backup.tar.gz", &archive(&members))).await;
    assert_eq!(reply.status, 400);
    assert_eq!(sha256(&rig.database()), before);
    assert_eq!(fs::read(rig.data.join("covers/a.jpg")).unwrap(), b"current");
    rig.assert_no_leftovers();
}

/// 把数据库文件里的 `from` 全部换成同样长的 `to`；空闲区域里可能有旧的副本。
fn patched(database: &[u8], from: &str, to: &str) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut database = database.to_vec();
    let mut changed = 0;
    for start in 0..=database.len() - from.len() {
        if database[start..].starts_with(from.as_bytes()) {
            database[start..start + to.len()].copy_from_slice(to.as_bytes());
            changed += 1;
        }
    }
    assert!(changed > 0, "{from} is not in the database");
    database
}

#[tokio::test(flavor = "multi_thread")]
async fn damaged_and_newer_databases_are_refused_and_nothing_changes() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let database = download(&app, "/api/backup").await.body.to_vec();
    fs::create_dir(rig.data.join("covers")).unwrap();
    fs::write(rig.data.join("covers/a.jpg"), "current").unwrap();
    rig.add_category("later");

    let mut damaged = database.clone();
    let middle = damaged.len() / 2;
    damaged[middle..].fill(0xa5);
    let cut = database[..database.len() / 2].to_vec();
    // 结构与本版本不同，例如来自更新的版本。
    let newer = patched(&database, "movie_ids TEXT", "movie_ids BLOB");
    for (name, content) in [("damaged", damaged), ("cut", cut), ("newer", newer)] {
        let full = archive(&[
            file("browser.db", content.clone()),
            file("covers/a.jpg", "other"),
            file("covers/b.jpg", "other"),
        ]);
        for request in [upload("a.db", &content), upload("a.tar.gz", &full)] {
            let reply = app.send(request).await;
            assert_eq!(reply.status, 400, "{name}: {}", reply.text());
            assert!(detail(&reply).contains("更新的版本，原数据未改动"));
        }
        assert_eq!(count(&rig.database(), "categories"), 1);
        assert_eq!(rig.movies(), 24);
        let covers = fs::read_dir(rig.data.join("covers")).unwrap().count();
        assert_eq!(covers, 1, "{name}");
        assert_eq!(fs::read(rig.data.join("covers/a.jpg")).unwrap(), b"current");
        rig.assert_no_leftovers();
    }
    assert_eq!(rig.world.host().published(), []);

    // 归档在传输中被截断。
    let whole = archive(&[file("browser.db", database)]);
    let reply = app
        .send(upload("a.tar.gz", &whole[..whole.len() / 2]))
        .await;
    assert_eq!(reply.status, 400);
    assert!(detail(&reply).contains("已损坏"));
    assert_eq!(count(&rig.database(), "categories"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_with_an_unmerged_log_is_refused_with_the_reason() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let database = download(&app, "/api/backup").await.body.to_vec();
    for name in ["browser.db-wal", "browser.db-journal"] {
        let members = [
            file("browser.db", database.clone()),
            file(name, "changes"),
            file("covers/a.jpg", "other"),
        ];
        let reply = app.send(upload("a.tar.gz", &archive(&members))).await;
        assert_eq!(reply.status, 400);
        assert!(detail(&reply).contains("未合并"), "{}", detail(&reply));
        assert!(detail(&reply).contains("重新备份"));
    }
    assert!(!rig.data.join("covers").exists());
    fs::write(rig.data.join("copy.db"), &database).unwrap();
    fs::write(rig.data.join("copy.db-wal"), "changes").unwrap();
    let path = json!({ "path": rig.data.join("copy.db") });
    let reply = app.post("/api/restore", path).await;
    assert!(detail(&reply).contains("未合并"));

    // 空的日志没有内容，可以恢复。
    let members = [
        file("browser.db", database),
        file("browser.db-wal", ""),
        file("browser.db-shm", "index"),
    ];
    let reply = app.send(upload("a.tar.gz", &archive(&members))).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    rig.assert_no_leftovers();
}

#[tokio::test(flavor = "multi_thread")]
async fn records_without_a_movie_are_kept_and_explained() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let database = download(&app, "/api/backup").await.body;
    rig.world
        .storaged()
        .respond("admin.restore", json!({ "orphan_count": 3 }));
    let reply = app.send(upload("a.db", &database)).await;
    let body = reply.json();
    assert_eq!(body["orphan_count"], 3);
    assert_eq!(
        body["notice"],
        "备份里有 3 条标签、观看记录或收藏找不到对应的影片，已原样保留，不影响使用"
    );
}
