//! 事件驱动的封面下载与清理。

#[path = "support/mod.rs"]
mod support;

use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::Duration;

use artwork::keys;
use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::Request;
use image::ImageFormat;
use sdk::testkit::eventually;
use sdk::EventType;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use support::{form, listing, picture, size, video, Fixture};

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
    fixture.applied(&[5], "");
    fixture.applied(&[5], "https://image.tmdb.org/t/p/none.jpg");
    fixture.applied(&[5, 6], POSTER);
    // 同一事件重复投递时不再下载。
    let last = fixture.applied(&[5, 6], POSTER);
    fixture.handled(EventType::MetadataApplied, last).await;
    let written = json!({
        "media_root": fixture.library(), "movie_ids": [5, 6],
        "cover_remote": POSTER, "cover_local": keys::digest(POSTER),
    });
    let commands = fixture.world.storaged().args_of(SET_COVER);
    assert_eq!(commands, [written.clone(), written]);
    assert_eq!(fixture.upstream.hits(), 2);
    let cover = fixture.data(&format!("covers/{}.jpg", keys::digest(POSTER)));
    assert_eq!(size(&std::fs::read(cover).unwrap()), (500, 750));
}

/// 影片 2 的封面是目录里的 `poster.jpg`，影片 5 用的是别的图片。
#[tokio::test]
async fn diff_134_only_rescraping_replaces_a_cover_in_the_folder() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(POSTER, picture(300, 450, ImageFormat::Jpeg));
    let still = fixture.media("Anime/S_1/scene.jpg");
    fixture.write(&format!(
        "UPDATE movies SET cover_local='{}' WHERE id=5",
        still.display()
    ));
    let _app = fixture.mount().await;
    fixture.applied(&[2], POSTER);
    fixture.applied(&[2, 5], POSTER);
    let data = json!({
        "media_root": fixture.library(), "movie_ids": [2, 5],
        "cover_remote": POSTER, "replace": true,
    });
    let host = fixture.world.host();
    let last = host.emit(EventType::MetadataApplied, "", data);
    fixture.handled(EventType::MetadataApplied, last).await;
    let written = fixture.world.storaged().args_of(SET_COVER);
    let written: Vec<_> = written.iter().map(|args| &args["movie_ids"]).collect();
    assert_eq!(written, [&json!([5]), &json!([2, 5])]);
}

/// 扫描去掉了误用的图片，来源封面还在缓存里。
#[tokio::test]
async fn diff_134_a_scan_brings_back_the_scraped_cover() {
    let fixture = Fixture::new().await;
    let _app = fixture.mount().await;
    fixture.scanned("Anime", Value::Null).await;
    assert!(fixture.world.storaged().args_of(SET_COVER).is_empty());

    let gone = "https://image.tmdb.org/t/p/gone.jpg";
    let key = keys::digest(gone);
    fixture.put(&format!("covers/{key}.jpg"), b"picture", 0);
    fixture.scanned("Off", Value::Null).await;
    fixture.scanned("Anime", json!("媒体根目录不可用")).await;
    let expected = json!({
        "media_root": fixture.library(), "movie_ids": [6], "cover_remote": gone,
        "cover_local": key,
    });
    assert_eq!(fixture.world.storaged().args_of(SET_COVER), [expected]);
    assert_eq!(fixture.upstream.hits(), 0);
}

#[tokio::test]
async fn a_cover_waits_until_storage_is_back() {
    let fixture = Fixture::new().await;
    fixture
        .upstream
        .image(POSTER, picture(300, 450, ImageFormat::Jpeg));
    fixture.world.storaged().reject(SET_COVER, 500, "internal");
    let _app = fixture.mount().await;
    let seq = fixture.applied(&[6], POSTER);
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
        last = fixture.applied(&[6], url);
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
        let left_over = ["covers/", "covers/user-", "stills/", "stills/continue/"]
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

// DIFF-117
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

// DIFF-117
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

// DIFF-117
#[tokio::test]
async fn a_database_that_does_not_match_the_covers_removes_nothing() {
    let fixture = Fixture::new().await;
    fixture.put("covers/00000000000000ff.jpg", b"picture", 30);
    let _app = fixture.mount().await;
    // 影片 1 引用的封面不在目录里。
    fixture.scanned("Anime", Value::Null).await;
    assert!(fixture.data("covers/00000000000000ff.jpg").exists());
}

// DIFF-105、DIFF-117：打开页面补回来的封面，不能让清理误以为两者是一套。
#[tokio::test]
async fn covers_put_back_by_a_page_do_not_start_the_cleanup() {
    let fixture = Fixture::new().await;
    fixture.put("covers/00000000000000ff.jpg", b"picture", 30);
    fixture.put("covers/00000000000000aa.jpg", b"picture", 0);
    let _app = fixture.mount().await;
    fixture.scanned("Anime", Value::Null).await;
    assert!(fixture.data("covers/00000000000000ff.jpg").exists());
}

// DIFF-117：用户上传的封面只要还有影片在用，放多久都不删；换下来的才清理。
#[tokio::test]
async fn an_uploaded_cover_is_kept_as_long_as_a_movie_uses_it() {
    let fixture = Fixture::new().await;
    let app = fixture.mount().await;
    let mut names = Vec::new();
    for width in [40, 50] {
        let raw = picture(width, 60, ImageFormat::Png);
        let (content_type, body) = form("file", Some("cover.png"), &raw);
        let request = Request::post("/api/movies/1/cover").header(CONTENT_TYPE, content_type);
        let reply = app.send(request.body(Body::from(body)).unwrap()).await;
        let key = reply.json()["cover_local"].as_str().unwrap().to_owned();
        // 替身不写数据库，这里代它写。
        let update = "UPDATE movies SET cover_remote=NULL, cover_local=";
        fixture.write(&format!("{update}'{key}' WHERE id=1"));
        let name = format!("covers/{key}.jpg");
        let saved = std::fs::read(fixture.data(&name)).unwrap();
        fixture.put(&name, &saved, 400);
        names.push(name);
    }
    fixture.scanned("Anime", Value::Null).await;
    assert!(!fixture.data(&names[0]).exists());
    assert!(fixture.data(&names[1]).exists());
    let reply = app.get("/api/cover/1").await;
    assert_eq!(size(&reply.body), (50, 60));
}

/// 影片存档里的一批。
fn archived_batch(fixture: &Fixture) -> std::path::PathBuf {
    let folder = fixture.data(&mt_store::removed::library_folder("/media/Anime"));
    std::fs::create_dir_all(&folder).unwrap();
    folder.join("1700000000000-0.jsonl")
}

// DIFF-117、DIFF-121：移除的影片还能恢复，存档里提到的图片不能清理。
#[tokio::test]
async fn pictures_of_removed_movies_are_kept_while_they_can_be_restored() {
    let fixture = Fixture::new().await;
    Shelves::fill(&fixture);
    let archived = ["covers/00000000000000a1.jpg", "stills/00000000000000a2.jpg"];
    for name in archived {
        fixture.put(name, b"picture", 400);
    }
    let movie = json!({ "movie": {
        "id": 9,
        "path": "/media/Anime/gone.mkv",
        "cover_local": "00000000000000a1",
        "episode_still_local": "00000000000000a2",
    } });
    let batch = mt_store::removed::sealed(&movie.to_string());
    std::fs::write(archived_batch(&fixture), batch).unwrap();
    let _app = fixture.mount().await;
    fixture.scanned("Anime", Value::Null).await;
    assert!(!fixture.data("covers/00000000000000ff.jpg").exists());
    for name in archived {
        assert!(fixture.data(name).exists(), "{name}");
    }
}

// DIFF-117、DIFF-121
#[tokio::test]
async fn an_unreadable_archive_stops_the_cleanup() {
    let fixture = Fixture::new().await;
    let shelves = Shelves::fill(&fixture);
    std::fs::create_dir(archived_batch(&fixture)).unwrap();
    let _app = fixture.mount().await;
    fixture.scanned("Anime", Value::Null).await;
    shelves.check(&fixture, false);
}

// DIFF-117：目录或文件是链接时，链接指向的内容不动。
#[tokio::test]
async fn the_cleanup_never_follows_a_link_out_of_the_cache() {
    let fixture = Fixture::new().await;
    let shelves = Shelves::fill(&fixture);
    let outside = fixture.media("Anime/Pictures");
    let place = |folder: &str| {
        let name = format!("../media/Anime/Pictures/{folder}/00000000000000ff.jpg");
        fixture.put(&name, b"mine", 400)
    };
    let mut mine = vec![place("."), place("continue")];
    // 剧照目录整个换成链接，`stills/continue` 也随之指向外面。
    std::fs::remove_dir_all(fixture.data("stills")).unwrap();
    symlink(&outside, fixture.data("stills")).unwrap();
    // 封面目录里的一个文件是链接，另一个名字相符的是目录。
    symlink(&mine[0], fixture.data("covers/00000000000000fd.jpg")).unwrap();
    mine.push(fixture.put("covers/00000000000000fc.jpg/inside.jpg", b"mine", 400));
    mine.push(fixture.put("covers/deeper/00000000000000ff.jpg", b"mine", 400));

    let _app = fixture.mount().await;
    fixture.scanned("Anime", Value::Null).await;
    assert!(!fixture.data(&shelves.left_over[0]).exists());
    for path in mine {
        assert_eq!(std::fs::read(&path).unwrap(), b"mine", "{}", path.display());
    }
}

// DIFF-117：封面目录是链接时整个跳过，中断写入的清扫也一样。
#[tokio::test]
async fn a_linked_cover_folder_is_left_alone() {
    let fixture = Fixture::new().await;
    let elsewhere = fixture.media("Anime/Pictures");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::create_dir_all(fixture.data("")).unwrap();
    symlink(&elsewhere, fixture.data("covers")).unwrap();
    let names = [
        "00000000000000aa.jpg",
        "00000000000000ff.jpg",
        ".mt-mine.tmp",
    ];
    for name in names {
        fixture.put(&format!("covers/{name}"), b"mine", 400);
    }
    let _app = fixture.mount().await;
    fixture.scanned("Anime", Value::Null).await;
    for name in names {
        assert!(elsewhere.join(name).exists(), "{name}");
    }
}

// DIFF-117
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
