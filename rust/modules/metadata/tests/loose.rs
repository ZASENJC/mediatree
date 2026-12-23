//! DIFF-122：直接放在媒体库根目录的影片，和混放着几部电影的目录。
//! 影片行按扫描的写法填，`installation.rs` 另有一次真实的扫描。

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::response::Response;
use metadata::Metadata;
use mt_naming::parse_anime_filename;
use sdk::testkit::{eventually, TestApp};
use sdk::{Task, TaskState};
use serde_json::{json, Map, Value};
use support::{delta, found, nothing, resolved, Movies, Rig, Seed};

const PROGRAM: &str = env!("CARGO_BIN_EXE_mod-metadata");
const APPLY: &str = "metadata.apply_movie";
const ROOT: &str = "/media/library";
const SHOW: i64 = 700;

/// TMDB 上的电影：搜索词里有哪个片名，就是哪一部。
const FILMS: [(&str, i64); 6] = [
    ("沙丘", 1),
    ("千与千寻", 2),
    ("盗梦空间", 3),
    ("Heat", 4),
    ("ABC-001", 5),
    ("ABC-002", 6),
];

fn film(id: i64) -> Value {
    json!({ "title": format!("电影 {id}"), "overview": "简介", "tmdb-id": id, "tmdb-type": "movie",
        "source-id": id.to_string(), "scraper-source": "tmdb",
        "cover-remote": format!("https://x/{id}.jpg") })
}

/// 《某部剧》在 TMDB 上只有第 1 季 24 集和第 3 季，本地的第 2 季并在第 1 季里。
fn show() -> Value {
    let seasons = [1, 3].map(|number| json!({ "season_number": number }));
    json!({ "title": "某部剧", "overview": "整部剧的简介", "tmdb-id": SHOW, "tmdb-type": "tv",
        "source-id": SHOW.to_string(), "scraper-source": "tmdb",
        "cover-remote": "https://x/show.jpg", "cast": [], "crew": [], "studios": [],
        "scraper-raw": json!({ "seasons": seasons }).to_string() })
}

fn tmdb(call: &Value) -> Option<Response> {
    let args: Value = serde_json::from_str(call["args_json"].as_str().unwrap_or("{}")).unwrap();
    let answer = match (call["op"].as_str().unwrap(), call["kind"].as_str()) {
        ("resolve", _) => {
            let input = &call["input"];
            let name = input["search_name"].as_str().unwrap();
            let movie: Value = serde_json::from_str(input["movie_json"].as_str().unwrap()).unwrap();
            let known = FILMS.iter().find(|(title, _)| name.contains(title));
            match (movie["tmdb_id"].as_i64(), known) {
                (Some(id), _) if id < SHOW => resolved(film(id), true, false),
                (None, Some((_, id))) => resolved(film(*id), true, false),
                _ if name.contains("某部剧") => resolved(show(), true, false),
                _ => nothing(),
            }
        }
        ("detail", _) => found(show()),
        (_, Some("season")) => {
            let season = args["season_num"].as_i64().unwrap();
            let count = [0, 24, 0, 12].get(usize::try_from(season).unwrap());
            let listed = (1..=*count.unwrap_or(&0)).map(|n| {
                json!({ "episode_number": n, "name": format!("S{season} 之 {n}"),
                    "still_path": format!("https://x/s{season}e{n}.jpg") })
            });
            found(json!({ "episodes": listed.collect::<Vec<_>>() }))
        }
        _ => nothing(),
    };
    Some(answer)
}

/// 扫描写的影片行。同目录的影片都用第一部的番号和目录里的第一张图。
fn scanned(folder: &str, file: &str) -> Value {
    let names = parse_anime_filename(file);
    let mut row = json!({
        "title": names.clean_title, "clean_title": names.clean_title, "code": "目录里的第一部",
        "display_title": names.display_title,
        "cover_local": format!("{ROOT}/{folder}/cover.jpg"),
        "local_metadata": json!({ "anime_naming": { "clean_title": names.clean_title } }).to_string(),
    });
    if !names.episode_label.is_empty() {
        row["tmdb_type"] = json!("tv");
        row["tmdb_season"] = json!(names.season.unwrap_or(1));
        row["episode_number"] = json!(names.episode);
        row["tmdb_episode"] = json!(names.episode);
    }
    row
}

fn with(mut row: Value, more: Value) -> Value {
    let more = more.as_object().unwrap().clone();
    row.as_object_mut().unwrap().extend(more);
    row
}

/// `library` 是媒体库，影片都直接在 `folder` 里。
fn files(seed: Seed, folder: &str, files: &[&str]) -> Seed {
    files.iter().fold(seed, |seed, file| {
        seed.movie(ROOT, folder, file, &scanned(folder, file))
    })
}

fn library(scraper: &str) -> Seed {
    Seed::default().library(ROOT, scraper)
}

async fn rig(seed: Seed) -> Rig {
    let rig = Rig::new(seed).await;
    rig.artwork();
    let host = rig.world.host();
    rig.plugins.script(host, "tmdb", tmdb);
    rig.plugins.script(host, "bangumi", |_| Some(nothing()));
    rig
}

async fn scan(rig: &Rig, count: usize) -> Task {
    rig.scanned(ROOT, "watcher");
    let task = rig.finished(count).await;
    assert_eq!(task.state, TaskState::Done, "{:?}", task.result);
    task
}

/// 成功、没找到、跳过的数量。
fn counts(task: &Task) -> Value {
    ["success", "failed", "skipped"]
        .map(|name| task.result[name].clone())
        .into()
}

/// 影片最后匹配到哪一部，按文件名。
fn matches(rig: &Rig) -> BTreeMap<String, Value> {
    let file = |path: &str| path.rsplit('/').next().unwrap().to_owned();
    let movies = rig.movies().into_iter();
    movies
        .map(|(path, movie)| (file(&path), movie["tmdb_id"].clone()))
        .collect()
}

fn expected(files: &[(&str, Value)]) -> BTreeMap<String, Value> {
    let files = files.iter();
    files
        .map(|(file, id)| ((*file).to_owned(), id.clone()))
        .collect()
}

/// 每次搜索用的名字，去掉重复的。
fn searches(rig: &Rig) -> BTreeSet<String> {
    let calls = rig.plugins.calls_of("tmdb", "resolve").into_iter();
    calls
        .map(|call| call["input"]["search_name"].as_str().unwrap().to_owned())
        .collect()
}

fn columns(movie: &Map<String, Value>, names: &[&str]) -> Value {
    names.iter().map(|name| movie[*name].clone()).collect()
}

fn changed(before: &Movies, rig: &Rig) -> Vec<String> {
    delta(before, &rig.movies()).into_keys().collect()
}

// 根目录有 `.`、空字符串和 `NULL` 三种写法。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_films_in_the_root_are_scraped_one_by_one() {
    let film = |file: &str, folder: Value| {
        with(
            scanned(".", file),
            json!({ "path": format!("{ROOT}/{file}"), "folder_levels": folder, "media_root": ROOT }),
        )
    };
    let seed = library("tmdb_movie")
        .insert("movies", &film("沙丘 (2021).mkv", json!(".")))
        .insert("movies", &film("沙丘 (2021) 4K.mkv", json!(".")))
        .insert("movies", &film("千与千寻.mkv", json!("")))
        .insert("movies", &film("盗梦空间.2010.2160p.mkv", Value::Null))
        .insert("movies", &film("没有这部.mkv", json!(".")));
    let rig = rig(seed).await;
    let _app = rig.app().await;
    let task = scan(&rig, 1).await;
    assert_eq!(counts(&task), json!([4, 1, 0]));
    assert_eq!(task.result["total"], 5);
    let wanted = [
        ("沙丘 (2021).mkv", json!(1)),
        ("沙丘 (2021) 4K.mkv", json!(1)),
        ("千与千寻.mkv", json!(2)),
        ("盗梦空间.2010.2160p.mkv", json!(3)),
        ("没有这部.mkv", Value::Null),
    ];
    assert_eq!(matches(&rig), expected(&wanted));
    let movie = &rig.movies()[&format!("{ROOT}/千与千寻.mkv")];
    let names = ["title", "overview", "cover_remote", "tmdb_episode"];
    let film = json!(["电影 2", "简介", "https://x/2.jpg", null]);
    assert_eq!(columns(movie, &names), film);

    // 匹配到的不再请求。
    let known = rig.plugins.calls_of("tmdb", "resolve").len();
    assert_eq!(counts(&scan(&rig, 2).await), json!([0, 1, 4]));
    let calls = rig.plugins.calls_of("tmdb", "resolve").split_off(known);
    assert!(calls
        .iter()
        .all(|call| call["input"]["search_name"] == "没有这部"));
}

// 混放的目录逐部刮削；同一部的另一个版本和 CD1、CD2 各自也能找到。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_mixed_folder_is_scraped_film_by_film() {
    let names = [
        "沙丘 (2021).mkv",
        "沙丘 (2021) 2160p.mkv",
        "千与千寻.2001.CD1.mkv",
        "千与千寻.2001.CD2.mkv",
    ];
    let rig = rig(files(library("auto"), "电影", &names)).await;
    let _app = rig.app().await;
    assert_eq!(counts(&scan(&rig, 1).await), json!([4, 0, 0]));
    let wanted = [(names[0], 1), (names[1], 1), (names[2], 2), (names[3], 2)];
    assert_eq!(
        matches(&rig),
        expected(&wanted.map(|(file, id)| (file, json!(id))))
    );
}

// 用户改过片名的、匹配过的和本地资料齐全的不动。以前写成同一部的也不自动改。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_partly_edited_folder_keeps_what_is_there() {
    let folder = "电影";
    let row = |file: &str, more: Value| with(scanned(folder, file), more);
    let old = json!({ "title": "电影 1", "tmdb_id": 1, "tmdb_type": "movie", "source_id": "1",
        "scraper_source": "tmdb" });
    let edited = "盗梦空间 (2010).mkv";
    let seed = library("auto")
        .movie(
            ROOT,
            folder,
            "沙丘 (2021).mkv",
            &row("沙丘 (2021).mkv", old.clone()),
        )
        .movie(
            ROOT,
            folder,
            "千与千寻 (2001).mkv",
            &row("千与千寻 (2001).mkv", old),
        )
        .movie(
            ROOT,
            folder,
            edited,
            &row(edited, json!({ "title": "我改的名字" })),
        )
        .movie(
            ROOT,
            folder,
            "Heat (1995).mkv",
            &scanned(folder, "Heat (1995).mkv"),
        );
    let rig = rig(seed).await;
    let before = rig.movies();
    let _app = rig.app().await;
    assert_eq!(counts(&scan(&rig, 1).await), json!([1, 0, 3]));
    let heat = format!("{ROOT}/{folder}/Heat (1995).mkv");
    assert_eq!(changed(&before, &rig), [heat.as_str()]);
    assert_eq!(rig.movies()[&heat]["tmdb_id"], 4);
}

// 同一部的几个版本、拿不准的和剧集目录照旧按目录名搜索一次，写整个目录。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_other_folders_are_scraped_as_before() {
    for (folder, names) in [
        ("沙丘", ["沙丘 (2021) 1080p.mkv", "沙丘 (2021) 2160p.mkv"]),
        ("沙丘", ["沙丘.2021.CD1.mkv", "沙丘.2021.CD2.mkv"]),
        ("沙丘", ["Dune.mkv", "千与千寻.mkv"]),
        (
            "沙丘",
            ["沙丘 S01E01 启程 (2020).mkv", "沙丘 S01E02 归来 (2021).mkv"],
        ),
        ("沙丘 [tmdbid=1]", ["甲 (2020).mkv", "乙 (2021).mkv"]),
    ] {
        let rig = rig(files(library("tmdb_movie"), folder, &names)).await;
        let _app = rig.app().await;
        assert_eq!(counts(&scan(&rig, 1).await), json!([1, 0, 0]), "{names:?}");
        assert_eq!(searches(&rig), BTreeSet::from([folder.to_owned()]));
        let wanted = names.map(|file| (file, json!(1)));
        assert_eq!(matches(&rig), expected(&wanted));
    }
}

// 番号库平铺：每部用自己的番号。扫描给它们填的都是第一部的。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_flat_library_of_codes_uses_each_code() {
    for folder in [".", "合集"] {
        let names = ["ABC-001.mp4", "ABC-001 4K.mp4", "ABC-002.mp4"];
        let rig = rig(files(library("javdatabase"), folder, &names)).await;
        rig.plugins.script(rig.world.host(), "javdatabase", |call| {
            let input = &call["input"];
            let movie: Value = serde_json::from_str(input["movie_json"].as_str().unwrap()).unwrap();
            let local: Value =
                serde_json::from_str(movie["local_metadata"].as_str().unwrap()).unwrap();
            assert_eq!(local["jav_code_explicit"], true);
            let fields = json!({ "title": "片", "source-id": input["code"],
                "scraper-source": "javdatabase", "javdb-id": input["code"] });
            Some(resolved(fields, true, false))
        });
        let _app = rig.app().await;
        assert_eq!(counts(&scan(&rig, 1).await), json!([3, 0, 0]), "{folder}");
        for (path, movie) in rig.movies() {
            assert!(
                path.contains(movie["source_id"].as_str().unwrap()),
                "{path}"
            );
        }
    }
}

const EPISODE: [&str; 5] = [
    "tmdb_id",
    "tmdb_season",
    "tmdb_episode",
    "episode_title",
    "episode_still_local",
];

fn episode(season: i64, number: i64) -> Value {
    json!([
        SHOW,
        season,
        number,
        format!("S{season} 之 {number}"),
        format!("/stills/s{season}e{number}.jpg")
    ])
}

// 根目录里的剧只搜索一次，每集写自己的。TMDB 没有的季接在前面的季之后。电影各管各的。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_episodes_in_the_root_belong_to_one_show() {
    let names = [
        "某部剧.S01E01.1080p.mkv",
        "某部剧 S01E12 归来.mkv",
        "[组] 某部剧 S2 - 01 [1080P].mkv",
        "沙丘 (2021).mkv",
        "某部剧.S03E02.mkv",
    ];
    let rig = rig(files(library("auto"), ".", &names)).await;
    let _app = rig.app().await;
    assert_eq!(counts(&scan(&rig, 1).await), json!([2, 0, 0]));
    let wanted = ["某部剧", "沙丘 (2021)"].map(str::to_owned);
    assert_eq!(searches(&rig), BTreeSet::from(wanted));
    assert_eq!(rig.plugins.calls_of("tmdb", "resolve").len(), 2);
    let movies = rig.movies();
    for (file, wanted) in [
        (names[0], episode(1, 1)),
        (names[1], episode(1, 12)),
        (names[2], episode(1, 13)),
        (names[4], episode(3, 2)),
    ] {
        let movie = &movies[&format!("{ROOT}/./{file}")];
        assert_eq!(columns(movie, &EPISODE), wanted, "{file}");
        assert_eq!(movie["title"], "某部剧");
    }
    assert_eq!(movies[&format!("{ROOT}/./{}", names[3])]["tmdb_id"], 1);
}

// DIFF-139：片名里的年份不加括号，插件才分得出 `Wonder Woman 1984` 不是 1984 年的《神奇女侠》。
#[tokio::test(flavor = "multi_thread")]
async fn only_years_in_brackets_are_passed_on_in_brackets() {
    let cases = [
        ("沙丘 (1984).mkv", "沙丘 (1984)"),
        ("Wonder.Woman.1984.1080p.mkv", "Wonder.Woman 1984"),
        ("2001 A Space Odyssey.mkv", "2001 A Space Odyssey"),
    ];
    let names = cases.map(|(file, _)| file);
    let rig = rig(files(library("auto"), ".", &names)).await;
    let _app = rig.app().await;
    scan(&rig, 1).await;
    let wanted = cases.map(|(_, name)| name.to_owned());
    assert_eq!(searches(&rig), BTreeSet::from(wanted));
}

// 没有标记的 `某部剧 - 01` 连着几集时也是剧集。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_files_that_only_count_are_episodes() {
    let names = ["某部剧 - 01.mkv", "某部剧 - 02.mkv"];
    let rig = rig(files(library("auto"), ".", &names)).await;
    let _app = rig.app().await;
    assert_eq!(counts(&scan(&rig, 1).await), json!([1, 0, 0]));
    let movies = rig.movies().into_values();
    let found: Vec<_> = movies.map(|movie| columns(&movie, &EPISODE)).collect();
    assert_eq!(found, [episode(1, 1), episode(1, 2)]);
}

// 文件名里没有片名时用媒体库的目录名，目录名也不是片名就跳过，不拿 `S01E02` 去搜索。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_episodes_without_a_title() {
    let names = ["S01E01.mkv", "S01E02 启程.mkv"];
    for (root, more, is_found) in [
        ("/media/某部剧", None, true),
        ("/media/anime1", None, false),
        // 还有别的影片，目录名就不是这部剧的。
        ("/media/某部剧", Some("沙丘 (2021).mkv"), false),
    ] {
        let seed = Seed::default().library(root, "auto");
        let all = names.iter().copied().chain(more);
        let seed = all.fold(seed, |seed, file| {
            seed.movie(root, ".", file, &scanned(".", file))
        });
        let rig = rig(seed).await;
        let _app = rig.app().await;
        rig.scanned(root, "watcher");
        let task = rig.finished(1).await;
        let films = i64::from(more.is_some());
        let wanted = if is_found { [1, 0, 0] } else { [films, 1, 0] };
        assert_eq!(counts(&task), json!(wanted), "{root} {more:?}");
        let is_title = |name: &String| !name.is_empty() && !name.contains("S01");
        assert!(searches(&rig).iter().all(is_title));
        for (number, file) in (1..).zip(names) {
            let movie = &rig.movies()[&format!("{root}/./{file}")];
            let wanted = if is_found { json!(SHOW) } else { Value::Null };
            assert_eq!(movie["tmdb_id"], wanted, "{root} {file}");
            if is_found {
                assert_eq!(columns(movie, &EPISODE), episode(1, number));
            }
        }
    }
}

// 后来加入的集沿用这部剧已有的匹配，不再搜索，也不改已有的集。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_new_episode_in_the_root_uses_the_known_match() {
    let old = json!({ "title": "用户选的", "tmdb_id": SHOW, "tmdb_type": "tv", "tmdb_season": 1,
        "tmdb_episode": 1, "source_id": SHOW.to_string(), "scraper_source": "tmdb" });
    let (first, second) = ("别的名字 S01E01.mkv", "别的名字 S02E03.mkv");
    let seed = library("auto")
        .movie(ROOT, ".", first, &with(scanned(".", first), old))
        .movie(ROOT, ".", second, &scanned(".", second));
    let rig = rig(seed).await;
    let before = rig.movies();
    let _app = rig.app().await;
    assert_eq!(counts(&scan(&rig, 1).await), json!([1, 0, 0]));
    assert!(searches(&rig).is_empty());
    let path = format!("{ROOT}/./{second}");
    assert_eq!(changed(&before, &rig), [path.as_str()]);
    // 第 1 季只有第 1 集，第 2 季第 3 集算作它之后的第 3 集。
    assert_eq!(columns(&rig.movies()[&path], &EPISODE), episode(1, 4));
    assert_eq!(counts(&scan(&rig, 2).await), json!([0, 0, 1]));
}

// DIFF-107：已经并进第 1 季的第 2 季按它自己的偏移算，特别篇不算在前面的季里。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_season_follows_an_already_merged_one() {
    let matched = |season: i64, episode: i64| {
        json!({ "tmdb_id": SHOW, "tmdb_type": "tv", "tmdb_season": season,
            "tmdb_episode": episode, "source_id": SHOW.to_string(), "scraper_source": "tmdb" })
    };
    let mut seed = library("auto");
    for (file, row) in [
        ("某部剧 S00E09.mkv", matched(0, 9)),
        ("某部剧 S01E10.mkv", matched(1, 10)),
        ("某部剧 S02E02.mkv", matched(1, 14)),
        ("某部剧 S04E01.mkv", json!({})),
    ] {
        seed = seed.movie(ROOT, ".", file, &with(scanned(".", file), row));
    }
    let rig = rig(seed).await;
    let _app = rig.app().await;
    assert_eq!(counts(&scan(&rig, 1).await), json!([1, 0, 0]));
    let row = &rig.movies()[&format!("{ROOT}/./某部剧 S04E01.mkv")];
    assert_eq!(columns(row, &EPISODE), episode(1, 15));
}

// storaged 的请求有大小上限，长篇剧集分几次写。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_long_series_is_written_in_parts() {
    let names: Vec<_> = (1..=320)
        .map(|n| format!("某部剧 S01E{n:03}.mkv"))
        .collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let rig = rig(files(library("auto"), ".", &names)).await;
    let _app = rig.app().await;
    assert_eq!(counts(&scan(&rig, 1).await), json!([1, 0, 0]));
    assert!(matches(&rig).values().all(|id| *id == SHOW));
    let mut batches: BTreeMap<_, usize> = BTreeMap::new();
    let commands = rig.world.storaged().commands().into_iter();
    for command in commands.filter(|command| command.name == APPLY) {
        *batches.entry(command.batch).or_default() += 1;
    }
    assert_eq!(batches.into_values().collect::<Vec<_>>(), [300, 20]);
}

// 提交途中被杀：已经写进去的不重做，没写进去的重新刮。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_killed_process_resumes_film_by_film() {
    for lands in [true, false] {
        let names = [
            "沙丘 (2021).mkv",
            "某部剧 S01E01.mkv",
            "千与千寻 (2001).mkv",
            "某部剧 S01E02.mkv",
        ];
        let rig = rig(files(library("auto"), ".", &names)).await;
        let mut first = rig.world.spawn(PROGRAM, 1);
        first.wait_ready().await;
        let (killed, written) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let (is_killed, has_written) = (Arc::clone(&killed), Arc::clone(&written));
        let storaged = Arc::clone(&rig.storaged);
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
        assert_eq!(task.state, TaskState::Done);
        let result = &task.result;
        assert_eq!(
            (&result["total"], &result["failed"]),
            (&json!(3), &json!(0)),
            "{result}"
        );
        let wanted = [
            (names[0], 1),
            (names[1], SHOW),
            (names[2], 2),
            (names[3], SHOW),
        ];
        assert_eq!(
            matches(&rig),
            expected(&wanted.map(|(file, id)| (file, json!(id))))
        );
        let second = &rig.movies()[&format!("{ROOT}/./{}", names[3])];
        assert_eq!(columns(second, &EPISODE), episode(1, 2));
    }
}

type App = TestApp<Metadata>;

async fn on_folder(app: &App, path: &str, folder: &str, extra: Value) -> (u16, Value) {
    let body = with(json!({ "folder": folder, "media_root": ROOT }), extra);
    let reply = app.post(path, body).await;
    (reply.status.as_u16(), reply.json())
}

async fn on_movie(rig: &Rig, app: &App, path: &str, verb: &str, body: Value) -> (u16, Value) {
    let id = &rig.movies()[&format!("{ROOT}/{path}")]["id"];
    let reply = app.post(&format!("/api/movies/{id}/{verb}"), body).await;
    (reply.status.as_u16(), reply.json())
}

/// 以前按目录写成了同一部。
fn written_together(seed: Seed, folder: &str, names: &[&str]) -> Seed {
    let old = json!({ "title": "电影 1", "tmdb_id": 1, "tmdb_type": "movie", "source_id": "1",
        "scraper_source": "tmdb", "cover_remote": "https://x/1.jpg" });
    names.iter().fold(seed, |seed, file| {
        seed.movie(
            ROOT,
            folder,
            file,
            &with(scanned(folder, file), old.clone()),
        )
    })
}

// 用户手动重刮时，以前写成同一部的各自找回来。子目录里的混放目录也一样。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_manual_rescrape_tells_the_films_apart() {
    let names = [
        "沙丘 (2021).mkv",
        "千与千寻 (2001).mkv",
        "盗梦空间 (2010).mkv",
    ];
    let seed = written_together(library("auto"), "合集/一", &names);
    let seed = files(seed, "合集/二", &["Heat.mkv"]);
    let rig = rig(seed).await;
    let app = rig.app().await;

    let (status, answer) = on_movie(
        &rig,
        &app,
        &format!("合集/一/{}", names[1]),
        "rescrape",
        Value::Null,
    )
    .await;
    assert_eq!(
        (status, &answer["title"]),
        (200, &json!("电影 2")),
        "{answer}"
    );
    let mut wanted = [
        (names[0], json!(1)),
        (names[1], json!(2)),
        (names[2], json!(1)),
        ("Heat.mkv", Value::Null),
    ];
    assert_eq!(matches(&rig), expected(&wanted));

    let (status, answer) = on_folder(&app, "/api/rescrape-folder", "合集", json!({})).await;
    assert_eq!(status, 200, "{answer}");
    // 目录“二”没有片名可搜索，只重刮了混放的三部。
    assert_eq!(
        (&answer["rescraped"], &answer["total"]),
        (&json!(3), &json!(4)),
        "{answer}"
    );
    wanted[2].1 = json!(3);
    assert_eq!(matches(&rig), expected(&wanted));
}

// 用户给混放的目录选了一部作品，照用户的意思写整个目录。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_chosen_work_is_written_to_the_whole_folder() {
    let names = ["沙丘 (2021).mkv", "千与千寻 (2001).mkv"];
    let rig = rig(files(library("auto"), "合集", &names)).await;
    let app = rig.app().await;
    let query = json!({ "query": "盗梦空间" });
    let (status, answer) = on_folder(&app, "/api/rescrape-folder-manual", "合集", query).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(matches(&rig), expected(&names.map(|file| (file, json!(3)))));
}

// 根目录不能选一部作品，重刮则逐部进行。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_the_root_is_never_written_as_one_work() {
    let names = ["沙丘 (2021).mkv", "某部剧 S01E01.mkv", "某部剧 S01E02.mkv"];
    let seed = files(library("auto"), ".", &names);
    let rig = rig(files(seed, "别的目录", &["千与千寻.mkv"])).await;
    let app = rig.app().await;
    let before = rig.movies();
    for (path, extra) in [
        ("/api/rescrape-folder-manual", json!({ "query": "沙丘" })),
        (
            "/api/apply-folder-scrape",
            json!({ "source_id": "1", "source": "tmdb" }),
        ),
    ] {
        let (status, answer) = on_folder(&app, path, ".", extra).await;
        assert_eq!(status, 400);
        let reason = answer["detail"].as_str().unwrap();
        assert!(reason.contains("请打开单部影片进行匹配"), "{reason}");
    }
    assert_eq!(rig.movies(), before);

    let (status, answer) = on_folder(&app, "/api/rescrape-folder", ".", json!({})).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(
        (&answer["rescraped"], &answer["total"]),
        (&json!(3), &json!(3))
    );
    let wanted = [
        (names[0], json!(1)),
        (names[1], json!(SHOW)),
        (names[2], json!(SHOW)),
        ("千与千寻.mkv", Value::Null),
    ];
    assert_eq!(matches(&rig), expected(&wanted));
}

// 单集操作按文件名里的季和集号写，只写选中的那一集。没有片名时告诉用户怎么办。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_single_episode_in_the_root() {
    let names = ["某部剧 S01E10.mkv", "某部剧 S02E03.mkv", "S01E01.mkv"];
    let rig = rig(files(library("auto"), ".", &names)).await;
    let app = rig.app().await;
    let (path, untitled) = (format!("./{}", names[1]), format!("./{}", names[2]));
    let stored = |path: &str| columns(&rig.movies()[&format!("{ROOT}/{path}")], &EPISODE);

    let (status, answer) = on_movie(&rig, &app, &path, "rescrape", Value::Null).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(stored(&path), episode(1, 13));
    assert_eq!(matches(&rig)[names[0]], Value::Null);

    let (status, answer) = on_movie(&rig, &app, &untitled, "rescrape", Value::Null).await;
    assert_eq!(status, 400);
    assert_eq!(
        answer["detail"],
        "文件名里没有片名，无法自动刮削，请手动搜索匹配"
    );
    let body = json!({ "query": "某部剧" });
    let (status, answer) = on_movie(&rig, &app, &untitled, "manual-scrape", body).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(stored(&untitled), episode(1, 1));
}

// 只有一个文件时，片名后面的数字不算集号，除非用户自己给它选了剧集。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_number_after_a_title_is_not_an_episode() {
    let rig = rig(files(library("auto"), ".", &["某部剧 12.mkv"])).await;
    let app = rig.app().await;
    let stored = || {
        let movies = rig.movies();
        movies["/media/library/./某部剧 12.mkv"]["tmdb_episode"].clone()
    };
    for (action, body, wanted) in [
        ("rescrape", Value::Null, Value::Null),
        ("manual-scrape", json!({ "query": "某部剧" }), json!(12)),
    ] {
        let (status, answer) = on_movie(&rig, &app, "./某部剧 12.mkv", action, body).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(stored(), wanted, "{action}");
    }
}

// DIFF-119：根目录里的剧也补查，按文件名里的季；混放的电影不查。
#[tokio::test(flavor = "multi_thread")]
async fn diff_122_untitled_episodes_in_the_root_are_checked_again() {
    let old = json!({ "title": "某部剧", "tmdb_id": SHOW, "tmdb_type": "tv", "tmdb_season": 1,
        "tmdb_episode": null, "source_id": SHOW.to_string(), "scraper_source": "tmdb" });
    let row = |folder: &str, file: &str| with(scanned(folder, file), old.clone());
    let (first, third) = ("某部剧 S01E01.mkv", "某部剧 S03E02.mkv");
    let mut seed = library("auto");
    for (folder, file) in [
        (".", first),
        (".", third),
        ("合集", "沙丘 (2021).mkv"),
        ("合集", "Toy Story 3 (2010).mkv"),
    ] {
        seed = seed.movie(ROOT, folder, file, &row(folder, file));
    }
    let rig = rig(seed).await;
    rig.world
        .host()
        .set_config("tmdb_access_token", json!("a-token"));
    let before = rig.movies();
    let build = |platform| {
        let module = Metadata::new(platform).unwrap();
        module.with_recheck(Duration::ZERO, Duration::from_secs(3600))
    };
    let _app = rig.world.mount(build).await;
    eventually("both titles", || changed(&before, &rig).len() == 2).await;
    let movies = rig.movies();
    for (file, wanted) in [(first, episode(1, 1)), (third, episode(3, 2))] {
        assert_eq!(
            columns(&movies[&format!("{ROOT}/./{file}")], &EPISODE),
            wanted
        );
    }
}
