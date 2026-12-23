//! 恢复途中中断：数据库和封面要么一起换成功，要么一起还原，成功了就一定有通知。

mod support;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::Request;
use backup::Backup;
use mt_store::removed::{library_folder, now_ms};
use sdk::testkit::{eventually, ModuleProcess};
use sdk::{EventType, InternalClient};
use serde_json::{json, Value};
use support::{count, detail, download, upload, Damage, Rig};

const PROGRAM: &str = env!("CARGO_BIN_EXE_mod-backup");
const COVERS: usize = 300;

#[derive(Clone, Default)]
struct Hold {
    worked: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
}

/// 一份完整备份，以及备份之后又改过的数据目录。
struct Library {
    rig: Rig,
    archive: Vec<u8>,
    saved_categories: u64,
    /// 清理存档的文件名。
    batches: [String; 3],
}

impl Library {
    /// 数据库约 `megabytes` 大，让换库持续到来得及打断。
    async fn new(megabytes: usize) -> Self {
        let rig = Rig::new().await;
        for index in 0..megabytes.div_ceil(8) {
            rig.add_category(&format!("{index}{}", "x".repeat(8 << 20)));
        }
        fs::create_dir_all(rig.data.join("covers/ab")).unwrap();
        for index in 0..COVERS {
            fs::write(rig.data.join(format!("covers/ab/{index}.jpg")), "saved").unwrap();
        }
        let batches = [0, 1, 2].map(|number| format!("{}-{number}.jsonl", now_ms()));
        rig.save_removed(&batches[0], 901);
        rig.save_removed(&batches[1], 902);
        let archive = {
            let app = rig.app().await;
            download(&app, "/api/backup?backup_type=full").await.body
        };
        let saved_categories = count(&rig.database(), "categories");

        let library = Self {
            rig,
            archive: archive.to_vec(),
            saved_categories,
            batches,
        };
        library.change();
        library
    }

    /// 备份之后的修改：封面和清理存档各有一份改了、一份没了，存档还多出一份。
    fn change(&self) {
        self.rig.add_category("later");
        for index in 0..COVERS {
            let cover = self.rig.data.join(format!("covers/ab/{index}.jpg"));
            if index % 2 == 0 {
                fs::write(cover, "current").unwrap();
            } else {
                fs::remove_file(cover).unwrap();
            }
        }
        let folder = self.rig.data.join(library_folder("/gone"));
        self.rig.save_removed(&self.batches[0], 903);
        fs::remove_file(folder.join(&self.batches[1])).unwrap();
        self.rig.save_removed(&self.batches[2], 904);
    }

    async fn spawn(&self, generation: u64) -> ModuleProcess {
        let mut process = self.rig.world.spawn(PROGRAM, generation);
        process.wait_ready().await;
        process
    }

    /// 上传备份，不等结果。
    fn restore(&self, client: &InternalClient) -> tokio::task::JoinHandle<Option<(u16, String)>> {
        let client = client.clone().with_timeout(Duration::from_secs(60));
        let (mut parts, body) = upload("backup.tar.gz", &self.archive).into_parts();
        parts.headers.insert("x-mt-auth", "app".parse().unwrap());
        tokio::spawn(async move {
            use http_body_util::BodyExt as _;
            let answer = client.send(Request::from_parts(parts, body)).await.ok()?;
            let status = answer.status().as_u16();
            let body = answer.into_body().collect().await.ok()?.to_bytes();
            Some((status, String::from_utf8(body.to_vec()).unwrap()))
        })
    }

    /// storaged 收到恢复命令后，先做 `work`，然后一直不回答，直到返回的开关打开。
    fn hold_the_answer(&self, work: impl Fn(&Value) + Send + Sync + 'static) -> Hold {
        let hold = Hold::default();
        let shared = hold.clone();
        self.rig.world.storaged().on("admin.restore", move |args| {
            tokio::task::block_in_place(|| {
                work(args);
                shared.worked.store(true, Ordering::SeqCst);
                while !shared.released.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            Err((503, String::new()))
        });
        hold
    }

    fn journals(&self) -> Vec<PathBuf> {
        let entries = fs::read_dir(self.rig.data.join(".restore"));
        let entries = entries.into_iter().flatten().flatten();
        entries.map(|entry| entry.path()).collect()
    }

    fn beside(&self, suffix: &str) -> PathBuf {
        self.rig.data.join(format!("browser.db{suffix}"))
    }

    /// 数据库换过没有。封面和清理存档必须与它一致。
    fn was_restored(&self) -> bool {
        let categories = count(&self.rig.database(), "categories");
        let restored = categories == self.saved_categories;
        assert!(restored || categories == self.saved_categories + 1);
        assert_eq!(self.rig.movies(), 24);
        for index in 0..COVERS {
            let cover = self.rig.data.join(format!("covers/ab/{index}.jpg"));
            let expected = match (restored, index % 2) {
                (true, _) => Some("saved"),
                (false, 0) => Some("current"),
                (false, _) => None,
            };
            let found = fs::read_to_string(cover).ok();
            assert_eq!(found.as_deref(), expected, "cover {index}");
        }
        let expected = if restored {
            [(0, "901"), (1, "902")]
        } else {
            [(0, "903"), (2, "904")]
        };
        let found = self.rig.removed("removed");
        assert_eq!(found.len(), 2, "{found:?}");
        for (batch, movie) in expected {
            assert!(found[&self.batches[batch]].contains(movie), "{found:?}");
        }
        restored
    }

    fn announcements(&self) -> usize {
        let published = self.rig.world.host().published();
        let restored = |event: &&sdk::EventEnvelope| event.kind == EventType::DatabaseRestored;
        published.iter().filter(restored).count()
    }

    async fn settled(&self) {
        eventually("the restore is settled", || self.journals().is_empty()).await;
    }
}

async fn reached(what: &str, condition: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !condition() {
        assert!(
            std::time::Instant::now() < deadline,
            "never happened: {what}"
        );
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn storaged_killed_before_the_commit_keeps_everything_old() {
    let library = Library::new(64).await;
    let process = library.spawn(1).await;
    for (generation, scratch) in [".restore-candidate", ".restore-undo"].iter().enumerate() {
        let answer = library.restore(process.client());
        reached(scratch, || library.beside(scratch).exists()).await;
        library.rig.storaged.kill();
        assert!(library.beside(scratch).exists(), "the kill came too late");
        library.rig.storaged.restart();
        let (status, body) = answer.await.unwrap().unwrap();
        assert_eq!(status, 500, "{generation}: {body}");
        assert!(body.contains("原数据未改动"), "{body}");
        assert!(!library.was_restored());
        assert!(library.journals().is_empty());
        assert_eq!(library.announcements(), 0);
    }

    let (status, body) = library.restore(process.client()).await.unwrap().unwrap();
    assert_eq!(status, 200, "{body}");
    assert!(library.was_restored());
    assert_eq!(library.announcements(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_is_settled_later_when_storaged_stays_away() {
    let library = Library::new(64).await;
    let app = library
        .rig
        .world
        .mount(|platform| {
            Backup::new(platform)
                .unwrap()
                .with_patience(Duration::from_millis(500))
        })
        .await;
    let (reply, ()) = tokio::join!(app.send(upload("a.tar.gz", &library.archive)), async {
        reached("the undo image", || {
            library.beside(".restore-undo").exists()
        })
        .await;
        library.rig.storaged.kill();
    });
    assert_eq!(reply.status, 503);
    assert!(detail(&reply).contains("还不能确定"), "{}", detail(&reply));
    // 没有了结之前不做别的备份和恢复。
    let busy = download(&app, "/api/backup").await;
    assert_eq!(busy.status, 503);
    assert_eq!(detail(&busy), "正在备份或恢复，请稍后再试");

    library.rig.storaged.restart();
    library.settled().await;
    assert!(!library.was_restored());
    assert_eq!(download(&app, "/api/backup").await.status, 200);
    assert_eq!(library.announcements(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn killed_while_covers_are_moved_puts_them_back() {
    let library = Library::new(0).await;
    // 库没有换：storaged 停在回答之前。
    library.rig.world.storaged().set_down(true);
    for generation in 1..=5 {
        let mut process = library.spawn(generation).await;
        library.settled().await;
        assert!(!library.was_restored());
        let _answer = library.restore(process.client());
        reached("a cover is replaced", || {
            library
                .journals()
                .iter()
                .any(|staging| staging.join("replaced").exists())
        })
        .await;
        process.kill();
        assert_eq!(library.journals().len(), 1, "the kill came too late");
    }
    let _process = library.spawn(6).await;
    library.settled().await;
    assert!(!library.was_restored());
    assert_eq!(library.announcements(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn killed_during_the_swap_follows_what_storaged_did() {
    let library = Library::new(64).await;
    let mut generation = 0;
    // storaged 会自己做完：封面跟着换，并且补发通知。
    for scratch in [".restore-candidate", ".restore-undo"] {
        generation += 1;
        let mut process = library.spawn(generation).await;
        library.settled().await;
        let before = library.announcements();
        let _answer = library.restore(process.client());
        reached(scratch, || library.beside(scratch).exists()).await;
        process.kill();
        assert!(library.beside(scratch).exists(), "the kill came too late");
        generation += 1;
        let _process = library.spawn(generation).await;
        library.settled().await;
        assert!(library.was_restored());
        assert_eq!(library.announcements(), before + 1);
        library.change();
    }

    // 两个进程一起被杀：都还原，没有通知。
    let before = library.announcements();
    let mut process = library.spawn(generation + 1).await;
    let _answer = library.restore(process.client());
    reached("the undo image", || {
        library.beside(".restore-undo").exists()
    })
    .await;
    library.rig.storaged.kill();
    process.kill();
    assert!(library.beside(".restore-undo").exists());
    let _process = library.spawn(generation + 2).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        library.journals().len(),
        1,
        "nothing is decided without storaged"
    );
    library.rig.storaged.restart();
    library.settled().await;
    assert!(!library.was_restored());
    assert_eq!(library.announcements(), before);
}

/// 恢复损坏的库时，换成功的标志是新增一个留底文件夹，`.pre-restore` 不变。
#[tokio::test(flavor = "multi_thread")]
async fn a_power_cut_right_after_the_commit_keeps_new_covers_with_the_new_database() {
    let library = Library::new(0).await;
    let mut generation = 0;
    for damaged in [false, true, true] {
        let before = library.announcements();
        let copies = library.rig.damaged_copies().len();
        if damaged {
            library.rig.damage(Damage::Header);
        }
        generation += 1;
        let mut process = library.spawn(generation).await;
        let storaged = Arc::clone(&library.rig.storaged);
        let hold = library.hold_the_answer(move |args| {
            storaged.command("backup", "admin.restore", args).unwrap();
        });
        let _answer = library.restore(process.client());
        reached("the commit", || hold.worked.load(Ordering::SeqCst)).await;
        process.kill();
        hold.released.store(true, Ordering::SeqCst);
        assert_eq!(library.journals().len(), 1);

        generation += 1;
        let _process = library.spawn(generation).await;
        library.settled().await;
        assert!(library.was_restored(), "damaged: {damaged}");
        assert_eq!(library.announcements(), before + 1);
        let expected = copies + usize::from(damaged);
        assert_eq!(library.rig.damaged_copies().len(), expected);
        library.change();
    }

    // 断在提交之前：以前的留底文件夹不能当成这次的。
    let content = library.rig.damage(Damage::Header);
    let before = library.announcements();
    let mut process = library.spawn(generation + 1).await;
    let hold = library.hold_the_answer(|_| {});
    let _answer = library.restore(process.client());
    reached("the command", || hold.worked.load(Ordering::SeqCst)).await;
    process.kill();
    hold.released.store(true, Ordering::SeqCst);
    let _process = library.spawn(generation + 2).await;
    library.settled().await;
    assert_eq!(fs::read(library.rig.database()).unwrap(), content);
    assert_eq!(library.announcements(), before);
    let cover = library.rig.data.join("covers/ab/0.jpg");
    assert_eq!(fs::read_to_string(cover).unwrap(), "current");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_still_tells_where_the_damaged_database_is() {
    let library = Library::new(0).await;
    library.rig.damage(Damage::Movies);
    let process = library.spawn(1).await;
    let storaged = Arc::clone(&library.rig.storaged);
    let hold = library.hold_the_answer(move |args| {
        storaged.command("backup", "admin.restore", args).unwrap();
    });
    hold.released.store(true, Ordering::SeqCst);
    let (status, body) = library.restore(process.client()).await.unwrap().unwrap();
    assert_eq!(status, 200, "{body}");
    let kept = library.rig.damaged_copies().pop().unwrap();
    assert!(
        body.contains(kept.file_name().unwrap().to_str().unwrap()),
        "{body}"
    );
    assert!(library.was_restored());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_is_announced_even_when_killed_before_the_event_is_sent() {
    let library = Library::new(0).await;
    let mut process = library.spawn(1).await;
    library.rig.world.host().set_down(true);
    let (status, body) = library.restore(process.client()).await.unwrap().unwrap();
    assert_eq!(status, 200, "{body}");
    assert_eq!(library.announcements(), 0);
    let journal = library.journals()[0].join("journal.json");
    let journal = fs::read_to_string(journal).unwrap();
    assert_eq!(journal, r#"{"state":"restored"}"#);
    process.kill();

    library.rig.world.host().set_down(false);
    let _process = library.spawn(2).await;
    library.settled().await;
    assert_eq!(library.announcements(), 1);
    let event = &library.rig.world.host().published()[0];
    assert_eq!(
        (event.key.as_str(), &event.data),
        ("global", &serde_json::Map::new())
    );
    assert!(library.was_restored());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_event_that_cannot_be_sent_is_retried() {
    let rig = Rig::new().await;
    let app = rig.app().await;
    let database = download(&app, "/api/backup").await.body;
    rig.world.host().set_down(true);
    let reply = app.send(upload("a.db", &database)).await;
    assert_eq!(reply.status, 200);
    // 通知发不出去不影响后面的操作。
    assert_eq!(download(&app, "/api/backup").await.status, 200);
    rig.world.host().set_down(false);
    eventually("the restore is announced", || {
        !rig.world.host().published().is_empty()
    })
    .await;
    eventually("nothing is left", || {
        fs::read_dir(rig.data.join(".restore")).unwrap().count() == 0
    })
    .await;
    assert_eq!(
        app.get("/api/backups").await.json()["note"].is_string(),
        json!(true)
    );
}
