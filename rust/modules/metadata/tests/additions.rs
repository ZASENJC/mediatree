//! 已经匹配过的目录后来加入影片，规则见 README。

mod support;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sdk::testkit::eventually;
use sdk::{Task, TaskState};
use serde_json::{json, Map, Value};
use support::{delta, fail, found, nothing, Movies, Rig, Seed};

const PROGRAM: &str = env!("CARGO_BIN_EXE_mod-metadata");
const ROOT: &str = "/media/anime";
const SEASON: &str = "葬送的芙莉莲/Season 1";

/// 扫描新见到的一集：只有从文件名得来的资料。
fn scanned(episode: i64) -> Value {
    json!({ "title": "Sousou no Frieren", "clean_title": "Sousou no Frieren",
        "episode_number": episode, "tmdb_type": "tv", "tmdb_season": 1, "tmdb_episode": episode })
}

fn matched(episode: i64) -> Value {
    json!({ "title": "葬送的芙莉莲", "clean_title": "Sousou no Frieren", "episode_number": episode,
        "cover_remote": "https://image.tmdb.org/season-1.jpg", "scraper_source": "tmdb",
        "source_id": "209867", "tmdb_id": 209_867, "tmdb_type": "tv", "tmdb_season": 1,
        "tmdb_episode": episode, "episode_title": format!("第 {episode} 集") })
}

fn file(episode: i64) -> String {
    format!("[ANi] Sousou no Frieren - {episode:02} [1080P].mkv")
}

fn path(folder: &str, episode: i64) -> String {
    format!("{ROOT}/{folder}/{}", file(episode))
}

fn library() -> Seed {
    Seed::default().library(ROOT, "auto")
}

fn season(seed: Seed, folder: &str, matched_to: i64, new: i64) -> Seed {
    let old = (1..=matched_to).fold(seed, |seed, n| {
        seed.movie(ROOT, folder, &file(n), &matched(n))
    });
    (matched_to + 1..=matched_to + new).fold(old, |seed, n| {
        seed.movie(ROOT, folder, &file(n), &scanned(n))
    })
}

/// 第 1 季有 `episodes` 集。
async fn rig(seed: Seed, episodes: i64) -> Rig {
    let rig = Rig::new(seed).await;
    rig.artwork();
    answer(&rig, move |call| tmdb(call, episodes));
    rig
}

fn answer(
    rig: &Rig,
    tmdb: impl Fn(&Value) -> axum::response::Response + Send + Sync + Clone + 'static,
) {
    let host = rig.world.host();
    let bangumi = tmdb.clone();
    rig.plugins
        .script(host, "tmdb", move |call| Some(tmdb(call)));
    rig.plugins
        .script(host, "bangumi", move |call| Some(bangumi(call)));
}

fn tmdb(call: &Value, episodes: i64) -> axum::response::Response {
    let args = call["args_json"].as_str().unwrap_or("{}");
    let args: Value = serde_json::from_str(args).unwrap();
    match (call["op"].as_str().unwrap(), call["kind"].as_str()) {
        ("detail", _) => {
            let id = call["source_id"].as_str().unwrap();
            let kind = call["media_type"].as_str().unwrap();
            let bangumi = call["ctx"]["scraper_name"] == "bangumi";
            found(json!({
                "title": format!("资料 {id}"), "original-title": "原名", "overview": "简介",
                "release-date": "2023-09-29", "genre": "动画", "studios": [], "source-id": id,
                "tmdb-id": if bangumi { Value::Null } else { json!(id.parse::<i64>().unwrap()) },
                "bangumi-id": if bangumi { json!(id) } else { Value::Null },
                "tmdb-type": if bangumi { Value::Null } else { json!(kind) },
                "scraper-source": if bangumi { "bangumi" } else { "tmdb" },
                "cover-remote": "https://image.tmdb.org/show.jpg",
                "cast": [{ "name": "全剧演员" }], "crew": [],
                "scraper-raw": json!({ "seasons": [{ "season_number": 1 }] }).to_string(),
            }))
        }
        ("extras", Some("season")) if args["season_num"] == 1 => {
            let listed = (1..=episodes).map(|n| {
                json!({ "episode_number": n, "name": format!("第 {n} 集"),
                    "still_path": format!("https://image.tmdb.org/{n}.jpg") })
            });
            found(json!({ "episodes": listed.collect::<Vec<_>>() }))
        }
        ("extras", _) => nothing(),
        _ => panic!("不应该搜索：{call}"),
    }
}

async fn scan(rig: &Rig, count: usize) -> Task {
    rig.scanned(ROOT, "watcher");
    rig.finished(count).await
}

/// 每次扫描发出的请求数。
async fn requests(rig: &Rig, scans: usize) -> Vec<usize> {
    let mut counts = Vec::new();
    for count in 1..=scans {
        let before = rig.plugins.calls().len();
        scan(rig, count).await;
        counts.push(rig.plugins.calls().len() - before);
    }
    counts
}

fn changed(before: &Movies, rig: &Rig) -> Vec<String> {
    delta(before, &rig.movies()).into_keys().collect()
}

fn columns(movie: &Map<String, Value>, names: &[&str]) -> Value {
    names.iter().map(|name| movie[*name].clone()).collect()
}

const EPISODE: [&str; 6] = [
    "title",
    "tmdb_id",
    "tmdb_season",
    "tmdb_episode",
    "episode_title",
    "cover_remote",
];

fn filled(episode: i64) -> Value {
    json!([
        "资料 209867",
        209_867,
        1,
        episode,
        format!("第 {episode} 集"),
        "https://image.tmdb.org/season-1.jpg"
    ])
}

// DIFF-114：文件名是罗马音、目录名是中文，新集照样沿用目录的匹配；其他集一列都不动。
#[tokio::test(flavor = "multi_thread")]
async fn a_new_episode_uses_the_match_of_its_folder() {
    let rig = rig(season(library(), SEASON, 2, 1), 28).await;
    let before = rig.movies();
    let _app = rig.app().await;
    let counts = requests(&rig, 2).await;
    // 详情、这一季、这一集的演职员；补上之后不再请求。
    assert_eq!(counts, [3, 0]);
    let new = path(SEASON, 3);
    assert_eq!(changed(&before, &rig), [new.as_str()]);
    let movies = rig.movies();
    assert_eq!(columns(&movies[&new], &EPISODE), filled(3));
    assert_eq!(movies[&new]["episode_still_local"], "/stills/3.jpg");
    let applied = rig.applied();
    let expected = json!({ "media_root": ROOT, "movie_ids": [movies[&new]["id"]], "replace": false,
        "cover_remote": "https://image.tmdb.org/season-1.jpg" });
    assert_eq!(applied, [expected]);
}

// DIFF-114：改名后识别结果变了，资料被清空，由下一次刮削补上。代表目录的第一集也一样。
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_episode_is_filled_again() {
    let seed = library().movie(ROOT, SEASON, &file(9), &scanned(9));
    let rig = rig(season(seed, SEASON, 2, 0), 28).await;
    let before = rig.movies();
    let _app = rig.app().await;
    assert_eq!(requests(&rig, 2).await, [3, 0]);
    assert_eq!(changed(&before, &rig), [path(SEASON, 9)]);
    let movie = &rig.movies()[&path(SEASON, 9)];
    assert_eq!(columns(movie, &EPISODE), filled(9));
}

// DIFF-114：手动匹配过的目录，新集用同样的来源和编号；用户改过的内容不动。
#[tokio::test(flavor = "multi_thread")]
async fn a_manual_match_is_kept() {
    let mut manual = matched(1);
    for (name, value) in [
        ("title", json!("用户改的片名")),
        ("scraper_source", json!("bangumi")),
        ("source_id", json!("400602")),
        ("bangumi_id", json!("400602")),
        ("tmdb_id", Value::Null),
    ] {
        manual[name] = value;
    }
    let mut edited = scanned(3);
    edited["title"] = json!("用户给新集起的名字");
    edited["release_date"] = json!("2000-01-01");
    edited["cover_local"] = json!("0011223344556677");
    let seed = library()
        .movie(ROOT, "芙莉莲", &file(1), &manual)
        .movie(ROOT, "芙莉莲", &file(2), &scanned(2))
        .movie(ROOT, "芙莉莲", &file(3), &edited);
    let rig = rig(seed, 28).await;
    let before = rig.movies();
    let _app = rig.app().await;
    assert_eq!(requests(&rig, 2).await, [1, 0]);
    let (second, third) = (path("芙莉莲", 2), path("芙莉莲", 3));
    assert_eq!(changed(&before, &rig), [second.clone(), third.clone()]);
    let movies = rig.movies();
    let names = [
        "title",
        "scraper_source",
        "source_id",
        "release_date",
        "overview",
        "cover_remote",
    ];
    let cover = "https://image.tmdb.org/season-1.jpg";
    assert_eq!(
        columns(&movies[&second], &names),
        json!([
            "资料 400602",
            "bangumi",
            "400602",
            "2023-09-29",
            "简介",
            cover
        ])
    );
    // 已有封面的影片不换封面，也不让 artwork 去下载。
    assert_eq!(
        columns(&movies[&third], &names),
        json!([
            "用户给新集起的名字",
            "bangumi",
            "400602",
            "2000-01-01",
            "简介",
            null
        ])
    );
    let covers: BTreeSet<_> = rig
        .applied()
        .iter()
        .map(|event| json!([event["movie_ids"], event["cover_remote"]]).to_string())
        .collect();
    let id = |path: &String| movies[path]["id"].clone();
    let expected = [json!([[id(&second)], cover]), json!([[id(&third)], ""])];
    assert_eq!(covers, expected.iter().map(ToString::to_string).collect());
}

// DIFF-114：来源里没有的集只写整部剧的资料，不会每次扫描都去问。
#[tokio::test(flavor = "multi_thread")]
async fn an_episode_the_source_lacks_is_asked_once() {
    let rig = rig(season(library(), SEASON, 2, 1), 2).await;
    let _app = rig.app().await;
    assert_eq!(requests(&rig, 3).await, [2, 0, 0]);
    let movie = &rig.movies()[&path(SEASON, 3)];
    let names = ["title", "tmdb_id", "episode_title", "scraper_source"];
    assert_eq!(
        columns(movie, &names),
        json!(["资料 209867", 209_867, null, "tmdb"])
    );
}

// DIFF-114：条目已经从来源删除，或者刮削器停用了，就照抄同目录的影片。
#[tokio::test(flavor = "multi_thread")]
async fn a_match_that_is_gone_is_copied() {
    for (disabled, expected) in [(false, [1, 0]), (true, [0, 0])] {
        let mut seed = season(library(), SEASON, 2, 1);
        if disabled {
            for name in ["tmdb_tv", "tmdb_movie"] {
                seed = seed.insert(
                    "scraper_plugins",
                    &json!({ "name": name, "version": "1.0.0", "label": name, "enabled": 0,
                        "builtin": 1, "entrypoint": "", "class_name": "", "installed_path": "" }),
                );
            }
        }
        let rig = Rig::new(seed).await;
        answer(&rig, |_| nothing());
        let _app = rig.app().await;
        assert_eq!(requests(&rig, 2).await, expected, "{disabled}");
        let movie = &rig.movies()[&path(SEASON, 3)];
        let names = ["title", "tmdb_id", "source_id", "episode_title"];
        assert_eq!(
            columns(movie, &names),
            json!(["葬送的芙莉莲", 209_867, "209867", null])
        );
    }
}

// DIFF-114：从 Python 升级来的库，以前漏掉的集一次补齐。旧数据没有记录来源。
#[tokio::test(flavor = "multi_thread")]
async fn episodes_missed_before_the_upgrade_are_filled() {
    let mut old = matched(1);
    old["scraper_source"] = Value::Null;
    old["source_id"] = Value::Null;
    let seed = library().movie(ROOT, SEASON, &file(1), &old);
    let seed = (2..=28).fold(seed, |seed, n| {
        seed.movie(ROOT, SEASON, &file(n), &scanned(n))
    });
    let rig = rig(seed, 28).await;
    let _app = rig.app().await;
    let counts = requests(&rig, 2).await;
    assert_eq!(counts, [2 + 27, 0], "每集各问一次演职员");
    let movies = rig.movies();
    for n in 2..=28 {
        assert_eq!(columns(&movies[&path(SEASON, n)], &EPISODE), filled(n));
    }
}

// DIFF-114：并进前面一季的目录，新集接着原来的偏移；查不到时不写，下次再试。
#[tokio::test(flavor = "multi_thread")]
async fn a_new_episode_of_a_merged_season_keeps_the_offset() {
    const SECOND: &str = "葬送的芙莉莲/Season 2";
    let mut merged = matched(1);
    merged["tmdb_episode"] = json!(3);
    let seed = season(library(), SEASON, 2, 0)
        .movie(ROOT, SECOND, &file(1), &merged)
        .movie(ROOT, SECOND, &file(2), &scanned(2));
    let rig = rig(seed, 28).await;
    let broken = Arc::new(AtomicBool::new(true));
    let is_broken = Arc::clone(&broken);
    answer(&rig, move |call| {
        if call["kind"] == "season" && is_broken.load(Ordering::SeqCst) {
            return fail("rate-limited", "");
        }
        tmdb(call, 28)
    });
    let before = rig.movies();
    let _app = rig.app().await;
    let task = scan(&rig, 1).await;
    assert_eq!(task.result["failed"], 1, "{}", task.result);
    assert_eq!(changed(&before, &rig), [""; 0]);

    broken.store(false, Ordering::SeqCst);
    scan(&rig, 2).await;
    assert_eq!(changed(&before, &rig), [path(SECOND, 2)]);
    let movie = &rig.movies()[&path(SECOND, 2)];
    let names = ["tmdb_season", "tmdb_episode", "episode_title"];
    assert_eq!(columns(movie, &names), json!([1, 4, "第 4 集"]));
}

fn film(title: &str, id: i64) -> Value {
    json!({ "title": title, "cover_remote": "u", "scraper_source": "tmdb",
        "source_id": id.to_string(), "tmdb_id": id, "tmdb_type": "movie" })
}

// DIFF-114：同一部电影的另一个版本补上；同目录的其他电影不沿用，不请求，算作跳过。
#[tokio::test(flavor = "multi_thread")]
async fn another_film_never_gets_the_match() {
    let new = |file: &str| {
        let title = file.trim_end_matches(".mkv");
        json!({ "title": title, "clean_title": title })
    };
    // 已有的文件、它的片名、新文件、是不是同一部。
    let cases = [
        (
            "Iron Man (2008).mkv",
            "钢铁侠",
            "Iron Man (2008) 2160p.mkv",
            true,
        ),
        (
            "Inception.2010.1080p.mkv",
            "盗梦空间",
            "盗梦空间.2010.2160p.mkv",
            true,
        ),
        (
            "Iron Man (2008).mkv",
            "钢铁侠",
            "Iron Man 2 (2010).mkv",
            false,
        ),
        ("Iron Man (2008).mkv", "钢铁侠", "Iron Man 2.mkv", false),
        (
            "The Lion King (1994).mkv",
            "狮子王",
            "The Lion King (2019).mkv",
            false,
        ),
        ("Toy Story.mkv", "玩具总动员", "Up.mkv", false),
    ];
    for (old, title, file, same) in cases {
        // 新影片排在前面时它代表整个目录，这时也不能去搜索整个目录。
        for new_first in [false, true] {
            let label = format!("{old} {file} {new_first}");
            let matched = |seed: Seed| seed.movie(ROOT, "电影", old, &film(title, 1726));
            let added = |seed: Seed| seed.movie(ROOT, "电影", file, &new(file));
            let seed = if new_first {
                matched(added(library()))
            } else {
                added(matched(library()))
            };
            let rig = rig(seed, 0).await;
            let before = rig.movies();
            let _app = rig.app().await;
            let task = scan(&rig, 1).await;
            assert_eq!(task.state, TaskState::Done);
            let path = format!("{ROOT}/电影/{file}");
            let expected: &[String] = if same { &[path] } else { &[] };
            assert_eq!(changed(&before, &rig), expected, "{label}");
            assert_eq!(rig.plugins.calls().len(), usize::from(same), "{label}");
            let counts = columns(
                task.result.as_object().unwrap(),
                &["success", "failed", "skipped"],
            );
            let expected = if same { [1, 0, 0] } else { [0, 0, 1] };
            assert_eq!(counts, json!(expected), "{label}");
        }
    }
}

// DIFF-114：各自手动匹配过的电影放在一起，新文件找到自己的那一部。
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_finds_its_own_film() {
    let seed = library()
        .movie(ROOT, "电影", "Alien (1979).mkv", &film("异形", 348))
        .movie(ROOT, "电影", "Heat (1995).mkv", &film("盗火线", 949))
        .movie(
            ROOT,
            "电影",
            "Heat (1995) 4K.mkv",
            &json!({ "title": "Heat" }),
        );
    let rig = rig(seed, 0).await;
    let before = rig.movies();
    let _app = rig.app().await;
    assert_eq!(requests(&rig, 2).await, [1, 0]);
    let path = format!("{ROOT}/电影/Heat (1995) 4K.mkv");
    assert_eq!(changed(&before, &rig), [path.as_str()]);
    assert_eq!(rig.movies()[&path]["tmdb_id"], 949);
}

// DIFF-114：番号片只看番号。
#[tokio::test(flavor = "multi_thread")]
async fn a_release_code_decides_for_javdatabase() {
    let old = json!({ "title": "旧片", "cover_remote": "u", "scraper_source": "javdatabase",
        "source_id": "ABC-001", "javdb_id": "ABC-001" });
    let seed = Seed::default()
        .library(ROOT, "javdatabase")
        .movie(ROOT, "合集", "ABC-001.mp4", &old)
        .movie(ROOT, "合集", "ABC-001 4K.mp4", &json!({}))
        .movie(ROOT, "合集", "ABC-002.mp4", &json!({}));
    let rig = Rig::new(seed).await;
    rig.plugins.script(rig.world.host(), "javdatabase", |call| {
        assert_eq!(call["op"], "detail");
        let fields = json!({ "title": "旧片", "source-id": call["source_id"], "studios": [],
                "scraper-source": "javdatabase", "javdb-id": call["source_id"] });
        Some(found(fields))
    });
    let before = rig.movies();
    let _app = rig.app().await;
    assert_eq!(requests(&rig, 2).await, [1, 0]);
    let path = format!("{ROOT}/合集/ABC-001 4K.mp4");
    assert_eq!(changed(&before, &rig), [path.as_str()]);
    assert_eq!(rig.movies()[&path]["source_id"], "ABC-001");
}

// DIFF-114：提交途中被杀，按影片核对写没写进去。同目录的其他集早就匹配过，不能当作依据。
#[tokio::test(flavor = "multi_thread")]
async fn a_killed_process_resumes_the_missing_episode() {
    const APPLY: &str = "metadata.apply_movie";
    for lands in [true, false] {
        let rig = rig(season(library(), SEASON, 2, 1), 28).await;
        let mut first = rig.world.spawn(PROGRAM, 1);
        first.wait_ready().await;
        let storaged = Arc::clone(&rig.storaged);
        // 替身回答时占着锁，要到杀掉进程之后才能查它收到了什么。
        let written = Arc::new(AtomicBool::new(false));
        let killed = Arc::new(AtomicBool::new(false));
        let (has_written, is_killed) = (Arc::clone(&written), Arc::clone(&killed));
        rig.world.storaged().on(APPLY, move |args| {
            tokio::task::block_in_place(|| {
                let command = storage_api::CommandName::MetadataApplyMovie;
                let answer = lands.then(|| storaged.run(command, args));
                has_written.store(true, Ordering::SeqCst);
                while !is_killed.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                answer.unwrap_or_else(|| Ok(json!({})))
            })
        });
        rig.scanned(ROOT, "startup");
        eventually("the write", || written.load(Ordering::SeqCst)).await;
        first.kill();
        killed.store(true, Ordering::SeqCst);
        rig.storaged.serve(rig.world.storaged());

        rig.world.host().interrupt_tasks();
        let mut second = rig.world.spawn(PROGRAM, 2);
        second.wait_ready().await;
        let task = rig.finished(1).await;
        assert_eq!(task.result["success"], 1, "{lands}: {}", task.result);
        let movie = &rig.movies()[&path(SEASON, 3)];
        assert_eq!(columns(movie, &EPISODE), filled(3), "{lands}");
        let sent = rig.world.storaged().args_of(APPLY).len();
        assert_eq!(sent, if lands { 1 } else { 2 });
        let applied = rig.applied();
        assert_eq!(applied.len(), 1, "{lands}");
        assert_eq!(applied[0]["movie_ids"], json!([movie["id"]]));
    }
}

// DIFF-114：大媒体库分页读入，同一目录的影片可能隔着很多页。
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_may_span_pages() {
    let seed = season(library(), SEASON, 2, 0).statement(
        "INSERT INTO movies (path, code, folder_levels, media_root, title, cover_remote, tmdb_id) \
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2500) \
         SELECT ? || '/其他/' || i || '.mkv', 'X', '其他 ' || (i % 50), ?, '片', 'u', i FROM n",
        &[json!(ROOT), json!(ROOT)],
    );
    let seed = seed.movie(ROOT, SEASON, &file(3), &scanned(3));
    let rig = rig(seed, 28).await;
    let before = rig.movies();
    let _app = rig.app().await;
    let task = scan(&rig, 1).await;
    assert_eq!(changed(&before, &rig), [path(SEASON, 3)]);
    let counts = columns(
        task.result.as_object().unwrap(),
        &["total", "success", "skipped"],
    );
    assert_eq!(counts, json!([51, 1, 50]));
}

// DIFF-114：任务进行中被移到别处的影片，不再沿用原来目录的匹配。
#[tokio::test(flavor = "multi_thread")]
async fn a_movie_moved_meanwhile_is_left_alone() {
    let seed = season(season(library(), "甲", 1, 1), "乙", 1, 1);
    let rig = rig(seed, 28).await;
    let host = rig.world.host();
    host.set_config("scrape_concurrency_per_library", json!(1));
    let held = Arc::new(AtomicBool::new(true));
    let is_held = Arc::clone(&held);
    answer(&rig, move |call| {
        tokio::task::block_in_place(|| {
            while is_held.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        tmdb(call, 28)
    });
    let _app = rig.app().await;
    rig.scanned(ROOT, "watcher");
    eventually("the first folder is on its way", || {
        !rig.plugins.calls().is_empty()
    })
    .await;
    rig.edit(&format!(
        "UPDATE movies SET folder_levels='丙' WHERE path='{}'",
        path("乙", 2)
    ));
    held.store(false, Ordering::SeqCst);
    rig.finished(1).await;
    let movies = rig.movies();
    assert_eq!(movies[&path("甲", 2)]["tmdb_id"], 209_867);
    assert_eq!(movies[&path("乙", 2)]["tmdb_id"], Value::Null);
}
