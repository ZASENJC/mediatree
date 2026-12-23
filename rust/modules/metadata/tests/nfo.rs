//! DIFF-130：有 NFO 和海报的影片也联网补全资料。真实的扫描见 `scans.rs`。

mod support;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::response::Response;
use sdk::testkit::eventually;
use sdk::{Task, TaskState};
use serde_json::{json, Map, Value};
use support::{fail, found, nothing, resolved, Rig, Seed};

const PLAIN: &str = "<movie><title>本地标题</title></movie>";
const LISTED: &str = r#"<movie><title>本地标题</title><premiered>2001-02-03</premiered>
    <runtime>95</runtime><uniqueid type="tmdb">7</uniqueid></movie>"#;
const SERIES: &str = "<tvshow><title>本地剧名</title><tmdbid>1399</tmdbid></tvshow>";
const EPISODE: &str =
    r#"<episodedetails><title>启程</title><uniqueid type="tmdb">63056</uniqueid></episodedetails>"#;

/// 磁盘上的媒体库，和扫描给它写的影片行。
struct Disk {
    media: tempfile::TempDir,
    seed: Seed,
    scraper: &'static str,
}

impl Disk {
    fn new(scraper: &'static str) -> Self {
        Self {
            media: tempfile::tempdir().unwrap(),
            seed: Seed::default(),
            scraper,
        }
    }

    fn root(&self) -> String {
        // 这个名字不能当作片名去搜索。
        let root = self.media.path().join("动漫");
        root.to_str().unwrap().to_owned()
    }

    fn put(&self, path: &str, content: &str) {
        let file = Path::new(&self.root()).join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    /// `folder` 里的影片。`nfo` 是扫描读到的标题，`more` 是另外的列。
    fn movie(mut self, folder: &str, file: &str, nfo: Option<&str>, more: &Value) -> Self {
        let root = self.root();
        let at = |name: &str| Path::new(folder).join(name).to_str().unwrap().to_owned();
        self.put(&at(file), "video");
        self.put(&at("poster.jpg"), "image");
        let stem = file.trim_end_matches(".mkv");
        let title = nfo.map(|title| json!({ "nfo": { "title": title } }));
        let mut row = json!({
            "title": nfo.unwrap_or(stem), "clean_title": stem,
            "cover_local": format!("{root}/{folder}/poster.jpg"),
            "local_metadata": title.unwrap_or(json!({})).to_string(),
        });
        row.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let folder = if folder.is_empty() { "." } else { folder };
        row["path"] = json!(format!("{root}/{}", at(file)));
        self.seed = self.seed.movie(&root, folder, file, &row);
        self
    }

    fn nfo(self, path: &str, content: &str) -> Self {
        self.put(path, content);
        self
    }

    async fn rig<F>(&self, tmdb: F) -> Rig
    where
        F: Fn(&Value) -> Option<Response> + Send + Sync + 'static,
    {
        let seed = self.seed.clone().library(&self.root(), self.scraper);
        let rig = Rig::build(None, seed, self.media.path().to_owned()).await;
        rig.plugins.script(rig.world.host(), "tmdb", tmdb);
        rig.plugins
            .script(rig.world.host(), "bangumi", |_| Some(nothing()));
        rig
    }

    async fn scan(&self, rig: &Rig, count: usize) -> Task {
        rig.scanned(&self.root(), "watcher");
        rig.finished(count).await
    }

    fn row(&self, rig: &Rig, path: &str) -> Map<String, Value> {
        rig.movies()[&format!("{}/{path}", self.root())].clone()
    }
}

fn film() -> Value {
    json!({ "title": "来源的标题", "overview": "简介", "genre": "动作", "release_date": "1999-01-01",
        "duration": 120, "tmdb-id": 7, "tmdb-type": "movie", "source-id": "7",
        "scraper-source": "tmdb", "cover-remote": "https://x/7.jpg", "actress": "来源的演员" })
}

fn matched(call: &Value) -> Option<Response> {
    Some(if call["op"] == "resolve" {
        resolved(film(), true, false)
    } else {
        nothing()
    })
}

/// 交给 TMDB 插件的名字里，写着编号的那些。
fn markers(rig: &Rig) -> Vec<String> {
    let calls = rig.plugins.calls_of("tmdb", "resolve");
    let names = calls.iter().flat_map(|call| {
        let names = call["input"]["candidate_names"].as_array().unwrap();
        names.iter().map(|name| name.as_str().unwrap().to_owned())
    });
    names.filter(|name| name.contains("id=")).collect()
}

fn columns(row: &Map<String, Value>, names: &[&str]) -> Value {
    names.iter().map(|&name| row[name].clone()).collect()
}

const FILLED: [&str; 8] = [
    "title",
    "release_date",
    "duration",
    "overview",
    "genre",
    "actress",
    "tmdb_id",
    "cover_remote",
];

// DIFF-130：联网只补空缺。旧版扫描过的影片标题还是文件名，也换成 NFO 的；用户改过的留着。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_the_network_only_fills_the_gaps() {
    let edited = json!({ "title": "我的标题", "actress": "我写的", "release_date": "2020-02-02" });
    let old = json!({ "title": "旧片", "clean_title": "旧片" });
    let disk = Disk::new("tmdb_movie")
        .movie("新片", "新片.mkv", Some("本地标题"), &json!({}))
        .movie("旧片", "旧片.mkv", Some("本地标题"), &old)
        .movie("改过", "改过.mkv", Some("本地标题"), &edited)
        .nfo("新片/movie.nfo", LISTED)
        .nfo("旧片/movie.nfo", LISTED)
        .nfo(
            "改过/movie.nfo",
            "<movie><title>本地标题</title><runtime>0</runtime></movie>",
        );
    let rig = disk.rig(matched).await;
    let _app = rig.app().await;
    let task = disk.scan(&rig, 1).await;
    assert_eq!(task.result["success"], 3, "{:?}", task.result);
    let local = json!([
        "本地标题",
        "2001-02-03",
        95,
        "简介",
        "动作",
        "来源的演员",
        7,
        null
    ]);
    assert_eq!(columns(&disk.row(&rig, "新片/新片.mkv"), &FILLED), local);
    assert_eq!(columns(&disk.row(&rig, "旧片/旧片.mkv"), &FILLED), local);
    let edited = json!([
        "我的标题",
        "2020-02-02",
        120,
        "简介",
        "动作",
        "我写的",
        7,
        null
    ]);
    assert_eq!(columns(&disk.row(&rig, "改过/改过.mkv"), &FILLED), edited);
    // 补齐之后就不再处理。
    let task = disk.scan(&rig, 2).await;
    assert_eq!(task.result["skipped"], 3);
}

// DIFF-130：NFO 里的编号按文件夹名里的写法交给插件，文件夹名自己有编号时以它为准。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_an_id_in_the_nfo_is_used_like_one_in_the_name() {
    let imdb = "<movie><id>tt0133093</id></movie>";
    let unclear = "<movie><id>7</id><uniqueid type=\"tvdb\">8</uniqueid></movie>";
    for (scraper, folder, nfo, expected) in [
        ("auto", "片", LISTED, vec!["[tmdbid=movie:7]"]),
        ("tmdb_movie", "片", LISTED, vec!["[tmdbid=movie:7]"]),
        ("tmdb_tv", "片", LISTED, vec![]),
        ("tmdb_movie", "片", imdb, vec!["[imdbid=tt0133093]"]),
        ("tmdb_movie", "片", unclear, vec![]),
        ("tmdb_movie", "片 [tmdbid=9]", LISTED, vec!["片 [tmdbid=9]"]),
        ("tmdb_movie", "片 tt0245429", LISTED, vec![]),
        ("tmdb_movie", "片", SERIES, vec![]),
        ("tmdb_tv", "片", SERIES, vec!["[tmdbid=tv:1399]"]),
        // 单集的 NFO 写的是这一集的编号。
        ("tmdb_tv", "片", EPISODE, vec![]),
    ] {
        let disk = Disk::new(scraper)
            .movie(folder, "01.mkv", Some("本地标题"), &json!({}))
            .nfo(&format!("{folder}/movie.nfo"), nfo);
        let rig = disk.rig(|_| Some(nothing())).await;
        let _app = rig.app().await;
        disk.scan(&rig, 1).await;
        let mut found = markers(&rig);
        found.dedup();
        assert_eq!(found, expected, "{scraper} {folder} {nfo}");
    }
}

// DIFF-130：同目录的几个版本各补各的空缺。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_every_version_keeps_what_the_user_wrote() {
    let edited = json!({ "title": "我的标题", "genre": "我写的" });
    let disk = Disk::new("tmdb_movie")
        .movie("片", "片 1080p.mkv", Some("本地标题"), &json!({}))
        .movie("片", "片 2160p.mkv", Some("本地标题"), &edited)
        .nfo("片/movie.nfo", LISTED);
    let rig = disk.rig(matched).await;
    let _app = rig.app().await;
    assert_eq!(disk.scan(&rig, 1).await.result["success"], 1);
    let names = ["title", "genre", "overview", "tmdb_id"];
    for (file, expected) in [
        ("片/片 1080p.mkv", json!(["本地标题", "动作", "简介", 7])),
        ("片/片 2160p.mkv", json!(["我的标题", "我写的", "简介", 7])),
    ] {
        assert_eq!(columns(&disk.row(&rig, file), &names), expected);
    }
}

// DIFF-130：剧的 NFO 在季目录的上一级，单集的 NFO 不套到整季（DIFF-093）。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_a_season_uses_the_nfo_of_its_series() {
    let disk = Disk::new("tmdb_tv")
        .movie("剧/Season 1", "S01E01.mkv", Some("启程"), &json!({}))
        .nfo("剧/tvshow.nfo", SERIES)
        .nfo("剧/Season 1/S01E01.nfo", EPISODE);
    let show = json!({ "title": "来源的剧名", "tmdb-id": 1399, "tmdb-type": "tv",
        "source-id": "1399", "scraper-source": "tmdb" });
    let answer = move |call: &Value| {
        Some(match call["op"].as_str() {
            Some("resolve") => resolved(show.clone(), true, false),
            _ => nothing(),
        })
    };
    let rig = disk.rig(answer).await;
    let _app = rig.app().await;
    disk.scan(&rig, 1).await;
    assert_eq!(markers(&rig), ["[tmdbid=tv:1399]"]);
    let row = disk.row(&rig, "剧/Season 1/S01E01.mkv");
    assert_eq!(
        columns(&row, &["title", "tmdb_id"]),
        json!(["来源的剧名", 1399])
    );
}

// DIFF-130：平铺存放的影片只认与自己同名的 NFO，编号和标题都是。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_a_loose_film_uses_its_own_nfo() {
    let disk = Disk::new("tmdb_movie")
        .movie("", "甲.mkv", None, &json!({}))
        .movie("", "乙.mkv", None, &json!({}))
        .nfo("甲.nfo", LISTED);
    let rig = disk.rig(matched).await;
    let _app = rig.app().await;
    disk.scan(&rig, 1).await;
    assert_eq!(markers(&rig), ["[tmdbid=movie:7]"]);
    assert_eq!(disk.row(&rig, "甲.mkv")["title"], "本地标题");
    assert_eq!(disk.row(&rig, "乙.mkv")["title"], "来源的标题");
}

// DIFF-130：不与影片同名的 NFO，只有看得出说的是谁才用。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_a_shared_nfo_needs_a_single_work() {
    let (film, show) = ("movie.nfo", "tvshow.nfo");
    let (listed, series) = (vec!["[tmdbid=movie:7]"], vec!["[tmdbid=tv:1399]"]);
    for (folder, files, nfo, content, expected) in [
        ("", vec!["甲.mkv"], film, LISTED, listed),
        ("", vec!["甲.mkv", "乙.mkv"], film, LISTED, vec![]),
        // 媒体库就是这部剧的目录，文件名和目录名里都没有片名。
        ("", vec!["S01E01.mkv", "S01E02.mkv"], show, SERIES, series),
        ("", vec!["S01E01.mkv", "乙.mkv"], show, SERIES, vec![]),
        (
            "Season 1",
            vec!["S01E01.mkv", "S01E02.mkv"],
            film,
            LISTED,
            vec![],
        ),
    ] {
        let mut disk = Disk::new("auto");
        for file in &files {
            disk = disk.movie(folder, file, None, &json!({}));
        }
        let disk = disk.nfo(nfo, content);
        let rig = disk.rig(|_| Some(nothing())).await;
        let _app = rig.app().await;
        disk.scan(&rig, 1).await;
        assert_eq!(markers(&rig), expected, "{folder} {files:?}");
    }
}

// DIFF-130：来源里没有的不会每次扫描都找，换了 NFO 就再找一次。出错的不算没有。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_a_film_the_source_lacks_is_not_looked_up_again() {
    let disk = Disk::new("tmdb_movie")
        .movie("片", "片.mkv", Some("本地标题"), &json!({}))
        .nfo("片/movie.nfo", PLAIN);
    let is_down = Arc::new(AtomicBool::new(true));
    let down = Arc::clone(&is_down);
    let rig = disk
        .rig(move |_| {
            Some(if down.load(Ordering::SeqCst) {
                fail("unreachable", "连不上")
            } else {
                nothing()
            })
        })
        .await;
    let asked = |rig: &Rig| rig.plugins.calls_of("tmdb", "resolve").len();
    let app = rig.app().await;
    disk.scan(&rig, 1).await;
    is_down.store(false, Ordering::SeqCst);
    let before = asked(&rig);
    let task = disk.scan(&rig, 2).await;
    assert_eq!(task.result["failed"], 1);
    let after = asked(&rig);
    assert!(after > before);
    drop(app);
    // 记录在任务里，重启之后也还在。
    let _app = rig.app().await;
    for count in 3..=4 {
        let task = disk.scan(&rig, count).await;
        assert_eq!(task.result["skipped"], 1);
    }
    assert_eq!(asked(&rig), after);
    disk.put("片/movie.nfo", LISTED);
    let task = disk.scan(&rig, 5).await;
    assert_eq!(task.result["failed"], 1);
    assert!(asked(&rig) > after);
    // 已经不在的影片不再记着。
    rig.edit("UPDATE movies SET id = 99");
    let task = disk.scan(&rig, 6).await;
    let missing = task.checkpoint["missing"].as_object().unwrap();
    assert_eq!(missing.keys().collect::<Vec<_>>(), ["99"]);
}

// DIFF-130：平铺的影片也一样，别的影片不受影响。换了刮削器就再找一次。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_a_new_scraper_looks_up_every_film_again() {
    let disk = Disk::new("tmdb_movie")
        .movie("", "甲.mkv", Some("本地标题"), &json!({}))
        .movie("", "乙.mkv", None, &json!({}))
        .nfo("甲.nfo", PLAIN);
    let rig = disk.rig(|_| Some(nothing())).await;
    let _app = rig.app().await;
    for (count, scraper, failed) in [(1, "", 2), (2, "", 1), (3, "tmdb_tv", 2), (4, "", 1)] {
        if !scraper.is_empty() {
            rig.edit(&format!(
                "UPDATE library_settings SET scraper = '{scraper}'"
            ));
        }
        assert_eq!(
            disk.scan(&rig, count).await.result["failed"],
            failed,
            "{count}"
        );
    }
}

// DIFF-130：没有 NFO 的影片照旧，每次扫描都找。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_other_films_are_looked_up_every_time() {
    let disk = Disk::new("tmdb_movie").movie("片", "片.mkv", None, &json!({}));
    let rig = disk.rig(|_| Some(nothing())).await;
    let _app = rig.app().await;
    for count in 1..=2 {
        assert_eq!(disk.scan(&rig, count).await.result["failed"], 1);
    }
}

// DIFF-130：扫描读到过 NFO，现在目录却是空的，说明这块盘掉线了。等它回来才知道编号。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_an_offline_film_waits_for_its_nfo() {
    let mut disk = Disk::new("tmdb_movie");
    for file in [
        "盘一/片/片.mkv",
        "盘二/片/片.mkv",
        "盘二/甲 (1999).mkv",
        "盘二/乙 (2001).mkv",
    ] {
        let (folder, file) = file.rsplit_once('/').unwrap();
        disk = disk
            .movie(folder, file, Some("本地标题"), &json!({}))
            .nfo(&format!("{folder}/{}", file.replace("mkv", "nfo")), LISTED);
    }
    let rig = disk.rig(matched).await;
    let (mounted, gone) = (
        Path::new(&disk.root()).join("盘二"),
        rig.data().join("盘二"),
    );
    fs::rename(&mounted, &gone).unwrap();
    fs::create_dir(&mounted).unwrap();
    let _app = rig.app().await;
    let task = disk.scan(&rig, 1).await;
    let counts = (&task.result["success"], &task.result["skipped"]);
    assert_eq!(counts, (&json!(1), &json!(3)));
    fs::remove_dir(&mounted).unwrap();
    fs::rename(&gone, &mounted).unwrap();
    assert_eq!(disk.scan(&rig, 2).await.result["success"], 3);
}

// DIFF-130：NFO 指定了编号，来源却连不上时，不改用别的来源按片名找（DIFF-108）。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_a_listed_film_waits_for_its_source() {
    for (nfo, asks_others) in [(LISTED, false), (PLAIN, true)] {
        let disk = Disk::new("tmdb_movie")
            .movie("片", "片.mkv", Some("本地标题"), &json!({}))
            .nfo("片/movie.nfo", nfo);
        let rig = disk.rig(|_| Some(fail("unreachable", "连不上"))).await;
        let _app = rig.app().await;
        assert_eq!(disk.scan(&rig, 1).await.result["failed"], 1);
        let others = rig.plugins.calls_of("bangumi", "resolve");
        assert_eq!(!others.is_empty(), asks_others, "{nfo}");
    }
}

// DIFF-130：同目录后来加入的版本沿用已有的匹配（DIFF-114），标题也还是 NFO 的。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_an_added_version_keeps_the_title_of_the_nfo() {
    let known = json!({ "tmdb_id": 7, "tmdb_type": "movie", "source_id": "7",
        "scraper_source": "tmdb" });
    let disk = Disk::new("tmdb_movie")
        .movie("片", "片 (2001) 1080p.mkv", Some("本地标题"), &known)
        .movie("片", "片 (2001) 2160p.mkv", Some("本地标题"), &json!({}))
        .nfo("片/movie.nfo", LISTED);
    let rig = disk
        .rig(|call| (call["op"] == "detail").then(|| found(film())))
        .await;
    let _app = rig.app().await;
    assert_eq!(disk.scan(&rig, 1).await.result["success"], 1);
    let row = disk.row(&rig, "片/片 (2001) 2160p.mkv");
    let wanted = json!([
        "本地标题",
        "2001-02-03",
        95,
        "简介",
        "动作",
        "来源的演员",
        7,
        null
    ]);
    assert_eq!(columns(&row, &FILLED), wanted);
}

// DIFF-042：封面不再影响要不要刮削，写法多短、文件在不在都一样。
#[tokio::test(flavor = "multi_thread")]
async fn diff_042_a_cover_does_not_stop_the_scrape() {
    let mut disk = Disk::new("tmdb_movie");
    for (folder, cover) in [("有", None), ("丢了", Some("0011223344556677"))] {
        let more = cover.map_or(json!({}), |cover| json!({ "cover_local": cover }));
        disk = disk
            .movie(folder, "片.mkv", Some("本地标题"), &more)
            .nfo(&format!("{folder}/movie.nfo"), LISTED);
    }
    let rig = disk.rig(matched).await;
    let _app = rig.app().await;
    assert_eq!(disk.scan(&rig, 1).await.result["success"], 2);
}

// DIFF-130：用户点重新刮削时也按 NFO 的编号找，标题也还是 NFO 的。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_a_manual_rescrape_follows_the_nfo() {
    let disk = Disk::new("tmdb_movie")
        .movie("片", "片.mkv", Some("本地标题"), &json!({ "id": 1 }))
        .nfo("片/movie.nfo", LISTED);
    let rig = disk.rig(matched).await;
    let app = rig.app().await;
    let reply = app.post("/api/movies/1/rescrape", Value::Null).await;
    assert_eq!(reply.status, 200, "{}", reply.json());
    assert_eq!(markers(&rig), ["[tmdbid=movie:7]"]);
    let row = disk.row(&rig, "片/片.mkv");
    assert_eq!(
        columns(&row, &FILLED[..3]),
        json!(["本地标题", "2001-02-03", 95])
    );
}

// DIFF-130：升级后第一次会刮削以前跳过的全部影片，照常限制并发，看得到数量，可以取消。
#[tokio::test(flavor = "multi_thread")]
async fn diff_130_the_first_scrape_after_an_upgrade_can_be_cancelled() {
    let mut disk = Disk::new("tmdb_movie");
    for n in 0..60 {
        disk = disk
            .movie(&format!("片 {n}"), "片.mkv", Some("本地标题"), &json!({}))
            .nfo(&format!("片 {n}/movie.nfo"), PLAIN);
    }
    let rig = disk.rig(matched).await;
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
