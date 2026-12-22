//! 事件驱动的封面下载与清理。

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::time::Duration;

use artwork::keys;
use image::ImageFormat;
use sdk::testkit::eventually;
use sdk::EventType;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use support::{listing, picture, size, video, Fixture};

const POSTER: &str = "https://image.tmdb.org/t/p/poster.jpg";
const SET_COVER: &str = "artwork.set_cover_local";

impl Fixture {
    fn applied(&self, movie_ids: &[i64], url: &str) -> u64 {
        let data = json!({
            "media_root": self.library(), "movie_ids": movie_ids,
            "cover_remote": url, "replace": false,
        });
        let key = format!("library:{}", self.library());
        self.world
            .host()
            .emit(EventType::MetadataApplied, &key, data)
    }

    async fn handled(&self, kind: EventType, seq: u64) {
        let committed = || self.world.host().committed(kind) >= seq;
        eventually("the event is committed", committed).await;
    }

    async fn scanned(&self, library: &str, cleanup_skipped: Value) {
        let library = self.media(library);
        let library = library.to_str().unwrap();
        let data = json!({
            "media_root": library, "trigger": "manual", "total": 1, "removed": 0,
            "cleanup_skipped": cleanup_skipped,
        });
        let key = format!("library:{library}");
        let seq = self.world.host().emit(EventType::ScanCompleted, &key, data);
        self.handled(EventType::ScanCompleted, seq).await;
        // 清理在后台进行。
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// DIFF-008：元数据先落库，封面随后单独写入。DIFF-074：只写事件列出的影片，不波及同级目录。
#[tokio::test]
async fn an_applied_cover_is_stored_for_exactly_the_listed_movies() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(POSTER, picture(1000, 1500, ImageFormat::Jpeg));
    let _app = fixture.mount().await;
    fixture.applied(&[2], "");
    fixture.applied(&[2], "https://image.tmdb.org/t/p/none.jpg");
    fixture.applied(&[2, 6], POSTER);
    // 同一事件重复投递时不再下载。
    let last = fixture.applied(&[2, 6], POSTER);
    fixture.handled(EventType::MetadataApplied, last).await;
    let written = json!({
        "media_root": fixture.library(), "movie_ids": [2, 6],
        "cover_remote": POSTER, "cover_local": keys::digest(POSTER),
    });
    let commands = fixture.world.storaged().args_of(SET_COVER);
    assert_eq!(commands, [written.clone(), written]);
    assert_eq!(fixture.upstream.hits(), 2);
    let cover = fixture.data(&format!("covers/{}.jpg", keys::digest(POSTER)));
    assert_eq!(size(&std::fs::read(cover).unwrap()), (500, 750));
}

#[tokio::test]
async fn a_cover_waits_until_storage_is_back() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(POSTER, picture(300, 450, ImageFormat::Jpeg));
    fixture.world.storaged().reject(SET_COVER, 500, "internal");
    let _app = fixture.mount().await;
    let seq = fixture.applied(&[2], POSTER);
    let tried = || fixture.world.storaged().args_of(SET_COVER).len();
    eventually("the command is tried again", || tried() >= 2).await;
    assert!(fixture.world.host().committed(EventType::MetadataApplied) < seq);
    fixture
        .world
        .storaged()
        .respond(SET_COVER, json!({ "updated": 1 }));
    fixture.handled(EventType::MetadataApplied, seq).await;
    assert_eq!(fixture.upstream.hits(), 1);
}

/// 独立进程只能回放录制，这里现做一份：每个网址都是同一张图片。
fn record(directory: &Path, urls: &[String], body: &[u8]) {
    std::fs::create_dir_all(directory).unwrap();
    std::fs::write(directory.join("body.bin"), body).unwrap();
    let digest = format!("{:x}", Sha256::digest(body));
    let lines = urls.iter().map(|url| {
        let line = json!({
            "replay_key": mt_net::replay_key("GET", &url.parse().unwrap()), "status": 200,
            "content_type": "image/png", "body_path": "body.bin", "body_sha256": digest,
        });
        format!("{line}\n")
    });
    std::fs::write(directory.join("tape.jsonl"), lines.collect::<String>()).unwrap();
}

#[tokio::test]
async fn killed_processes_leave_no_partial_cover_and_the_next_one_goes_on() {
    let mut fixture = Fixture::new().await;
    let tape = fixture.world.dir().join("tape");
    let urls: Vec<_> = (0..12)
        .map(|number| format!("https://image.tmdb.org/t/p/{number}.png"))
        .collect();
    record(&tape, &urls, &picture(800, 1200, ImageFormat::Png));
    fixture.world = fixture.world.with_env("MT_NET_REPLAY_DIR", &tape);
    let mut last = 0;
    for url in &urls {
        last = fixture.applied(&[2], url);
    }
    let covers = fixture.data("covers");
    let committed = || {
        let host = fixture.world.host();
        host.committed(EventType::MetadataApplied)
    };
    let mut kills = 0;
    while committed() < last {
        let before = committed();
        kills += 1;
        let mut process = fixture
            .world
            .spawn(env!("CARGO_BIN_EXE_mod-artwork"), kills);
        process.wait_ready().await;
        // 至少前进一步，再在随后的某个时刻杀掉。
        eventually("one more cover is stored", || committed() > before).await;
        tokio::time::sleep(Duration::from_millis(kills * 37 % 150)).await;
        process.kill();
        for name in listing(&covers) {
            if name.ends_with(".jpg") {
                let cover = std::fs::read(covers.join(&name)).unwrap();
                assert_eq!(size(&cover), (500, 750));
            } else {
                assert!(name.starts_with(".mt-"), "{name}");
            }
        }
    }
    assert!(kills > 3, "only {kills} processes were killed");
    for url in &urls {
        let cover = covers.join(format!("{}.jpg", keys::digest(url)));
        assert!(cover.exists(), "{url}");
    }
    let written = fixture.world.storaged().args_of(SET_COVER);
    assert!(written.len() >= urls.len());
}

#[tokio::test]
async fn interrupted_writes_are_swept_at_start() {
    let fixture = Fixture::new().await;
    let stale = [
        "covers/.mt-1-a.tmp",
        "stills/.mt-1-b.tmp",
        "stills/continue/x.tmp.jpg",
    ];
    for name in stale {
        fixture.put(name, b"half", 1);
    }
    let writing = fixture.put("covers/.mt-1-c.tmp", b"half", 0);
    let _app = fixture.mount().await;
    let left = || stale.iter().any(|name| fixture.data(name).exists());
    eventually("the leftovers are gone", || !left()).await;
    assert!(writing.exists());
}

/// 每类图片各放一张在用的和一张遗留的，都已存放很久。
struct Shelves {
    used: Vec<String>,
    left_over: Vec<String>,
}

impl Shelves {
    fn fill(fixture: &Fixture) -> Self {
        for (name, seconds) in [("Film/film", 2), ("Show/S1/e1", 2), ("Show/S1/sp/extra", 2)] {
            video(&fixture.media(&format!("Anime/{name}.mkv")), seconds);
        }
        for name in ["Only/sp/bonus", "S_1/one", "SX1/two"] {
            let path = fixture.media(&format!("Anime/{name}.mkv"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"video").unwrap();
        }
        let film = fixture.media("Anime/Film/film.mkv");
        let metadata = film.metadata().unwrap();
        let path = film.to_str().unwrap();
        let used = [
            "covers/00000000000000aa".to_owned(),
            format!(
                "covers/{}",
                keys::digest("https://image.tmdb.org/t/p/gone.jpg")
            ),
            format!("stills/{}", keys::video_cover(path)),
            format!("stills/{}", keys::video_still(path, &metadata)),
            format!(
                "stills/continue/{}",
                keys::continue_snapshot(&film, &metadata)
            ),
        ];
        let left_over = ["covers/", "stills/", "stills/continue/"]
            .map(|shelf| format!("{shelf}00000000000000ff"));
        let name = |key: String| format!("{key}.jpg");
        let shelves = Self {
            used: used.map(name).into(),
            left_over: left_over.map(name).into(),
        };
        for name in shelves.used.iter().chain(&shelves.left_over) {
            fixture.put(name, b"picture", 30);
        }
        // 不是本模块命名的文件，以及刚存盘还没写进数据库的图片。
        fixture.put("covers/custom.jpg", b"picture", 30);
        fixture.put("covers/00000000000000fe.jpg", b"picture", 1);
        shelves
    }

    fn check(&self, fixture: &Fixture, cleaned: bool) {
        let kept = ["covers/custom.jpg", "covers/00000000000000fe.jpg"].map(str::to_owned);
        for name in self.used.iter().chain(&kept) {
            assert!(fixture.data(name).exists(), "{name}");
        }
        for name in &self.left_over {
            assert_eq!(fixture.data(name).exists(), !cleaned, "{name}");
        }
    }
}

#[tokio::test]
async fn pictures_no_movie_uses_are_removed_after_a_scan() {
    let fixture = Fixture::new().await;
    let shelves = Shelves::fill(&fixture);
    let _app = fixture.mount().await;
    fixture.scanned("Anime", json!("媒体根目录不可用")).await;
    shelves.check(&fixture, false);
    fixture.scanned("Anime", Value::Null).await;
    shelves.check(&fixture, true);

    // 一天之内不再清理。
    fixture.put(&shelves.left_over[0], b"picture", 30);
    fixture.scanned("Anime", Value::Null).await;
    assert!(fixture.data(&shelves.left_over[0]).exists());
}

#[tokio::test]
async fn stills_are_kept_while_any_video_is_unreachable() {
    let fixture = Fixture::new().await;
    let shelves = Shelves::fill(&fixture);
    std::fs::remove_file(fixture.media("Anime/SX1/two.mkv")).unwrap();
    let _app = fixture.mount().await;
    fixture.scanned("Anime", Value::Null).await;
    assert!(!fixture.data("covers/00000000000000ff.jpg").exists());
    assert!(fixture.data("stills/00000000000000ff.jpg").exists());
    assert!(fixture
        .data("stills/continue/00000000000000ff.jpg")
        .exists());
    assert!(fixture.data(&shelves.used[2]).exists());
}

#[tokio::test]
async fn a_database_that_does_not_match_the_covers_removes_nothing() {
    let fixture = Fixture::new().await;
    fixture.put("covers/00000000000000ff.jpg", b"picture", 30);
    let _app = fixture.mount().await;
    // 影片 1 引用的封面不在目录里。
    fixture.scanned("Anime", Value::Null).await;
    assert!(fixture.data("covers/00000000000000ff.jpg").exists());
}

// DIFF-105：打开页面补回来的封面，不能让清理误以为两者是一套。
#[tokio::test]
async fn covers_put_back_by_a_page_do_not_start_the_cleanup() {
    let fixture = Fixture::new().await;
    fixture.put("covers/00000000000000ff.jpg", b"picture", 30);
    fixture.put("covers/00000000000000aa.jpg", b"picture", 0);
    let _app = fixture.mount().await;
    fixture.scanned("Anime", Value::Null).await;
    assert!(fixture.data("covers/00000000000000ff.jpg").exists());
}

#[tokio::test]
async fn after_a_restore_every_library_is_scanned_before_cleaning() {
    let fixture = Fixture::new().await;
    let shelves = Shelves::fill(&fixture);
    let app = fixture.mount().await;
    let restored = fixture
        .world
        .host()
        .emit(EventType::DatabaseRestored, "", json!({}));
    fixture.handled(EventType::DatabaseRestored, restored).await;
    fixture.scanned("Off", Value::Null).await;
    shelves.check(&fixture, false);

    // 暂停要熬过重启。
    drop(app);
    let _app = fixture.mount_generation(2).await;
    fixture.scanned("Off", Value::Null).await;
    shelves.check(&fixture, false);
    fixture.scanned("Anime", Value::Null).await;
    shelves.check(&fixture, true);
}
