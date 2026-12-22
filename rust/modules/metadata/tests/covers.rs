//! DIFF-042：有本地资料的影片，封面确实丢失时重新刮削。

mod support;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sdk::testkit::eventually;
use sdk::TaskState;
use serde_json::{json, Value};
use support::{nothing, Rig, Seed};

const KEY: &str = "0011223344556677";

/// 磁盘上真实存在的媒体库。
struct Disk {
    media: tempfile::TempDir,
    seed: Seed,
}

impl Disk {
    fn new() -> Self {
        let media = tempfile::tempdir().unwrap();
        fs::create_dir(media.path().join("library")).unwrap();
        let mut disk = Self {
            media,
            seed: Seed::default(),
        };
        disk.seed = Seed::default().library(&disk.root(), "tmdb_movie");
        disk
    }

    fn root(&self) -> String {
        self.path("").trim_end_matches('/').to_owned()
    }

    fn path(&self, inside: &str) -> String {
        let library: PathBuf = self.media.path().join("library");
        library.join(inside).to_str().unwrap().to_owned()
    }

    /// 有本地资料的影片，视频文件在磁盘上。
    fn movie(self, folder: &str, cover: &str) -> Self {
        let local = json!({ "nfo": { "title": "本地标题" } }).to_string();
        self.movie_with(folder, json!(cover), &local)
    }

    fn movie_with(mut self, folder: &str, cover: Value, local: &str) -> Self {
        fs::create_dir_all(self.path(folder)).unwrap();
        fs::write(self.path(&format!("{folder}/movie.mkv")), "x").unwrap();
        let row = json!({ "cover_local": cover, "local_metadata": local });
        let root = self.root();
        self.seed = self.seed.movie(&root, folder, "movie.mkv", &row);
        self
    }

    fn file(self, inside: &str) -> Self {
        fs::write(self.path(inside), "jpeg").unwrap();
        self
    }

    /// 启动后还没有扫描。封面目录里只有 `KEY`。
    async fn rig(&mut self) -> Rig {
        let seed = std::mem::take(&mut self.seed);
        let rig = Rig::build(None, seed, self.media.path().to_owned()).await;
        fs::create_dir(rig.covers()).unwrap();
        fs::write(rig.covers().join(format!("{KEY}.jpg")), "jpeg").unwrap();
        for plugin in ["tmdb", "bangumi"] {
            rig.plugins
                .script(rig.world.host(), plugin, |_| Some(nothing()));
        }
        rig
    }

    /// 扫描一次，返回重新刮削了哪些目录。
    async fn scraped(&self, rig: &Rig) -> Vec<String> {
        let _app = rig.app().await;
        rig.scanned(&self.root(), "startup");
        let task = rig.finished(1).await;
        assert_eq!(task.state, TaskState::Done);
        let name = |call: Value| call["input"]["search_name"].as_str().unwrap().to_owned();
        let calls = rig.plugins.calls_of("tmdb", "resolve");
        let mut names: Vec<_> = calls.into_iter().map(name).collect();
        names.sort();
        assert_eq!(task.result["failed"], names.len());
        names
    }
}

// DIFF-042：裸缓存键看 `covers/<key>.jpg` 在不在，不再因为写法短就算有封面。
#[tokio::test(flavor = "multi_thread")]
async fn a_cache_key_counts_only_while_its_file_exists() {
    let mut disk = Disk::new()
        .movie("Kept", KEY)
        .movie("Lost", "ffffffffffffffff")
        .movie("Empty", "eeeeeeeeeeeeeeee");
    let rig = disk.rig().await;
    fs::write(rig.covers().join("eeeeeeeeeeeeeeee.jpg"), "").unwrap();
    assert_eq!(disk.scraped(&rig).await, ["Empty", "Lost"]);
}

// DIFF-042：同一个键，文件删掉之后结果就变了。
#[tokio::test(flavor = "multi_thread")]
async fn the_same_key_is_lost_once_its_file_is_gone() {
    let mut disk = Disk::new().movie("Show", KEY);
    let rig = disk.rig().await;
    fs::remove_file(rig.covers().join(format!("{KEY}.jpg"))).unwrap();
    assert_eq!(disk.scraped(&rig).await, ["Show"]);
}

// DIFF-042：普通路径检查文件本身，长短一样。
#[tokio::test(flavor = "multi_thread")]
async fn a_path_counts_only_while_its_file_exists() {
    let long = "长".repeat(70);
    let disk = Disk::new();
    let at = |folder: &str| disk.path(&format!("{folder}/cover.jpg"));
    let (kept, lost) = (at("Kept"), at("Lost"));
    let (long_kept, long_lost) = (at(&format!("K{long}")), at(&format!("L{long}")));
    assert!(kept.chars().count() <= 64 && long_lost.chars().count() > 64);
    let mut disk = disk
        .movie("Kept", &kept)
        .movie("Lost", &lost)
        .movie(&format!("K{long}"), &long_kept)
        .movie(&format!("L{long}"), &long_lost)
        .file("Kept/cover.jpg")
        .file(&format!("K{long}/cover.jpg"));
    let rig = disk.rig().await;
    assert_eq!(
        disk.scraped(&rig).await,
        ["Lost".to_owned(), format!("L{long}")]
    );
}

// DIFF-042：没有封面，或者本地资料无效，都不算有本地资料。
#[tokio::test(flavor = "multi_thread")]
async fn a_cover_or_metadata_alone_is_not_enough() {
    let local = json!({ "nfo": { "title": "本地标题" } }).to_string();
    let mut disk = Disk::new()
        .movie("No cover", "")
        .movie_with("Null cover", Value::Null, &local)
        .movie_with("No metadata", json!(KEY), "{}")
        .movie_with("Broken metadata", json!(KEY), "{");
    let rig = disk.rig().await;
    let expected = ["Broken metadata", "No cover", "No metadata", "Null cover"];
    assert_eq!(disk.scraped(&rig).await, expected);
}

// DIFF-042：媒体盘没挂上，挂载点是空目录或者根本不在，都不重刮。
#[tokio::test(flavor = "multi_thread")]
async fn an_offline_library_is_not_scraped_again() {
    for mounted in [true, false] {
        let disk = Disk::new();
        let beside = disk.path("A/cover.jpg");
        let mut disk = disk.movie("A", &beside).movie("B", "ffffffffffffffff");
        let rig = disk.rig().await;
        fs::remove_dir_all(disk.root()).unwrap();
        if mounted {
            fs::create_dir(disk.root()).unwrap();
        }
        assert!(disk.scraped(&rig).await.is_empty(), "mounted: {mounted}");
    }
}

// DIFF-042：只有一个子挂载掉线时，只跳过它里面的影片。
#[tokio::test(flavor = "multi_thread")]
async fn an_offline_submount_is_not_scraped_again() {
    let disk = Disk::new();
    let beside = disk.path("disk2/A/cover.jpg");
    let mut disk = disk
        .movie("disk2/A", &beside)
        .movie("disk2/B", "ffffffffffffffff")
        .movie("Online", "ffffffffffffffff");
    let rig = disk.rig().await;
    fs::remove_dir_all(disk.path("disk2")).unwrap();
    fs::create_dir(disk.path("disk2")).unwrap();
    assert_eq!(disk.scraped(&rig).await, ["Online"]);
}

// DIFF-042：封面读取出错不等于丢失。符号链接成环对 root 也会报错。
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_cover_is_not_lost() {
    let disk = Disk::new();
    let looped = disk.path("A/cover.jpg");
    let mut disk = disk.movie("A", &looped).movie("B", "ffffffffffffffff");
    std::os::unix::fs::symlink("cover.jpg", &looped).unwrap();
    let rig = disk.rig().await;
    fs::remove_dir_all(rig.covers()).unwrap();
    std::os::unix::fs::symlink("covers", rig.covers()).unwrap();
    assert!(fs::read_dir(rig.covers()).is_err());
    assert!(disk.scraped(&rig).await.is_empty());
}

// DIFF-042：只恢复了核心备份时整库封面都丢了。重刮照常受并发限制，看得到数量，可以取消。
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_cover_directory_is_an_ordinary_cancellable_task() {
    for emptied in [true, false] {
        let mut disk = Disk::new();
        for n in 0..60 {
            disk = disk.movie(&format!("Show {n:02}"), &format!("{n:016x}"));
        }
        let rig = disk.rig().await;
        fs::remove_dir_all(rig.covers()).unwrap();
        if emptied {
            fs::create_dir(rig.covers()).unwrap();
        }
        let host = rig.world.host();
        host.set_config("scrape_concurrency_per_library", json!(3));
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (counted, highest) = (Arc::clone(&now), Arc::clone(&most));
        rig.plugins.provide(host, "tmdb", move |_| {
            let (now, most) = (Arc::clone(&counted), Arc::clone(&highest));
            async move {
                most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(150)).await;
                now.fetch_sub(1, Ordering::SeqCst);
                nothing()
            }
        });
        let _app = rig.app().await;
        rig.scanned(&disk.root(), "startup");
        let progress = || {
            host.tasks()
                .first()
                .map(|task| task.progress.clone())
                .unwrap_or_default()
        };
        eventually("the amount shows", || progress()["done"].as_u64() > Some(0)).await;
        let shown = progress();
        assert_eq!(
            (&shown["total"], &shown["skipped"]),
            (&json!(60), &json!(0))
        );
        host.cancel_task(&host.tasks()[0].id);
        assert_eq!(rig.finished(1).await.state, TaskState::Cancelled);
        let asked = rig.plugins.calls_of("tmdb", "resolve").len();
        assert!(asked < 60, "{asked} were asked");
        assert_eq!(most.load(Ordering::SeqCst), 3);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(rig.plugins.calls_of("tmdb", "resolve").len(), asked);
    }
}
