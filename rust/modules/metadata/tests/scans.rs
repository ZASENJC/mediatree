//! 真实的扫描和刮削：host、storaged、扫描模块和插件都是真的，上游按录制的应答回放。

mod support;

use std::fs;
use std::path::Path;

use sdk::web::percent_encode;
use serde_json::{json, Map, Value};
use support::{repository, Installation, Seed};

/// 在媒体目录里放一个空视频，返回它的路径。
fn put(media: &Path, path: &str) {
    let file = media.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, "video").unwrap();
}

fn library(seed: Seed, media: &Path, name: &str, scraper: &str) -> Seed {
    seed.library(media.join(name).to_str().unwrap(), scraper)
}

/// 扫描一个媒体库，等到 `is_done`。
fn scan(home: &Installation, name: &str, is_done: impl Fn(&Installation) -> bool) {
    let root = home.media().join(name);
    let root = percent_encode(root.to_str().unwrap());
    let (status, answer) = home.get(&format!("/api/scan?media_root={root}"));
    assert_eq!(status, 200, "{answer}");
    home.until("the scrape", is_done);
}

/// 刮削任务，新的在前。
fn scrapes(home: &Installation) -> Vec<Value> {
    let (status, answer) = home.get("/api/tasks");
    assert_eq!(status, 200, "{answer}");
    let tasks = answer["tasks"].as_array().unwrap().iter();
    let scrapes = tasks.filter(|task| task["kind"] == "scrape");
    scrapes.cloned().collect()
}

fn movie(home: &Installation, path: &str) -> Map<String, Value> {
    home.movies()[home.media().join(path).to_str().unwrap()].clone()
}

fn columns(row: &Map<String, Value>, names: &[&str]) -> Value {
    names.iter().map(|&name| row[name].clone()).collect()
}

const EPISODE: [&str; 5] = [
    "folder_levels",
    "tmdb_id",
    "tmdb_season",
    "tmdb_episode",
    "episode_title",
];

#[test]
fn diff_122_films_and_shows_in_the_root_of_a_library() {
    let named_after_its_show = "权力的游戏 [tmdbid=tv:1399]";
    let home = Installation::with_scans(|media| {
        for path in [
            "综合/千与千寻.mkv",
            "综合/攻壳机动队.mkv",
            "综合/权力的游戏 [tmdbid=tv:1399] S01E01.mkv",
            "综合/权力的游戏 [tmdbid=tv:1399] S02E03.1080p.mkv",
            "综合/S01E09.mkv",
            "综合/合集/黑客帝国 [tmdbid=603].mkv",
            "综合/合集/沙丘 (2021) [tmdbid=438631].mkv",
        ] {
            put(media, path);
        }
        for episode in ["S01E01.mkv", "S01E02.mkv"] {
            put(media, &format!("{named_after_its_show}/{episode}"));
        }
        fs::write(media.join("综合/poster.jpg"), "image").unwrap();
        let seed = library(Seed::default(), media, "综合", "auto");
        library(seed, media, named_after_its_show, "auto")
    });
    let has_matched = |count: usize| {
        move |home: &Installation| {
            let movies = home.movies().into_values();
            movies
                .filter(|movie| movie["tmdb_id"] != Value::Null)
                .count()
                == count
        }
    };
    scan(&home, "综合", has_matched(8));
    scan(&home, named_after_its_show, has_matched(8));

    for (path, wanted) in [
        ("综合/千与千寻.mkv", json!([".", 129, null, null, null])),
        (
            "综合/攻壳机动队.mkv",
            json!([".", 315_837, null, null, null]),
        ),
        (
            "综合/合集/黑客帝国 [tmdbid=603].mkv",
            json!(["合集", 603, null, null, null]),
        ),
        (
            "综合/合集/沙丘 (2021) [tmdbid=438631].mkv",
            json!(["合集", 438_631, null, null, null]),
        ),
        ("综合/S01E09.mkv", json!([".", null, 1, 9, null])),
    ] {
        assert_eq!(columns(&movie(&home, path), &EPISODE), wanted, "{path}");
    }
    let show = named_after_its_show;
    for (path, season, episode, title) in [
        (format!("综合/{show} S01E01.mkv"), 1, 1, "凛冬将至"),
        (format!("综合/{show} S02E03.1080p.mkv"), 2, 3, "逝者未亡"),
        (format!("{show}/S01E01.mkv"), 1, 1, "凛冬将至"),
        (format!("{show}/S01E02.mkv"), 1, 2, "国王大道"),
    ] {
        let wanted = json!([".", 1399, season, episode, title]);
        assert_eq!(columns(&movie(&home, &path), &EPISODE), wanted, "{path}");
    }
}

const FILM: &str = "The.Matrix.1999.1080p.BluRay.x264";

/// 影片、它旁边的 NFO 的文件名和内容。每部都有海报。
const WITH_NFO: [(&str, &str, &str); 9] = [
    (
        "按编号/片.mkv",
        "movie.nfo",
        r#"<movie><title>本地标题</title><uniqueid type="tmdb">438631</uniqueid></movie>"#,
    ),
    (
        "按 IMDb/片.mkv",
        "片.nfo",
        "<movie><title>本地标题</title><id>tt0245429</id></movie>",
    ),
    (
        "目录 [tmdbid=movie:315837]/片.mkv",
        "movie.nfo",
        "<movie><tmdbid>603</tmdbid></movie>",
    ),
    (
        "zzzz no such anime zzzz/zzzz no such anime zzzz.mkv",
        "movie.nfo",
        "<movie><title>zzzz no such anime zzzz</title></movie>",
    ),
    (
        "平铺/甲 (1999).mkv",
        "甲 (1999).nfo",
        "<movie><tmdbid>603</tmdbid></movie>",
    ),
    (
        "平铺/乙 (2001).mkv",
        "乙 (2001).nfo",
        "<movie><imdbid>tt0245429</imdbid></movie>",
    ),
    (
        "某剧/Season 1/S01E01.mkv",
        "S01E01.nfo",
        r#"<episodedetails><title>第一集</title><uniqueid type="tmdb">63056</uniqueid></episodedetails>"#,
    ),
    (
        "某剧/Season 2/S02E03.mkv",
        "S02E03.nfo",
        r#"<episodedetails><title>第三集</title><uniqueid type="tmdb">63066</uniqueid></episodedetails>"#,
    ),
    (
        "../不联网/片/片.mkv",
        "movie.nfo",
        "<movie><title>本地标题</title><tmdbid>603</tmdbid></movie>",
    ),
];

// DIFF-130：扫描读到 NFO 和海报之后照样联网，NFO 写明的内容和海报都还在。
#[test]
fn diff_130_scanned_films_with_an_nfo_are_completed() {
    let home = Installation::with_scans(|media| {
        let fixture = repository().join("fixtures/media/Movies/2019").join(FILM);
        let matrix = media.join("影片/2019").join(FILM);
        fs::create_dir_all(&matrix).unwrap();
        for file in [&format!("{FILM}.mkv"), "movie.nfo", "poster.jpg"] {
            fs::copy(fixture.join(file), matrix.join(file)).unwrap();
        }
        fs::create_dir(media.join("不联网")).unwrap();
        for (film, nfo, content) in WITH_NFO {
            let film = format!("影片/{film}");
            put(media, &film);
            let folder = media.join(film).parent().unwrap().to_owned();
            fs::write(folder.join(nfo), content).unwrap();
            fs::write(folder.join("poster.jpg"), "image").unwrap();
        }
        let series = "<tvshow><title>某剧</title><tmdbid>1399</tmdbid></tvshow>";
        fs::write(media.join("影片/某剧/tvshow.nfo"), series).unwrap();
        let seed = library(Seed::default(), media, "影片", "auto");
        library(seed, media, "不联网", "none")
    });
    let lookups = |home: &Installation| home.logs().matches("没有刮削到").count();
    home.until("the scrape", |home| {
        let movies = home.movies().into_values();
        movies
            .filter(|movie| movie["tmdb_id"] != Value::Null)
            .count()
            == 8
            && lookups(home) == 1
    });

    let path = format!("影片/2019/{FILM}/{FILM}.mkv");
    let matrix = movie(&home, &path);
    let names = [
        "tmdb_id",
        "title",
        "release_date",
        "duration",
        "cover_local",
    ];
    let poster = home.media().join("影片/2019").join(FILM).join("poster.jpg");
    let wanted = json!([603, "The Matrix (Fixture)", "1999-03-31", 2, poster]);
    assert_eq!(columns(&matrix, &names), wanted);
    for name in ["overview", "genre", "cast", "scraper_source"] {
        let value = matrix[name].as_str().unwrap_or("");
        assert!(!value.is_empty() && value != "[]", "{name}");
    }
    for (film, id) in [
        ("影片/按编号/片.mkv", json!(438_631)),
        ("影片/按 IMDb/片.mkv", json!(129)),
        ("影片/目录 [tmdbid=movie:315837]/片.mkv", json!(315_837)),
        (
            "影片/zzzz no such anime zzzz/zzzz no such anime zzzz.mkv",
            Value::Null,
        ),
        ("影片/平铺/甲 (1999).mkv", json!(603)),
        ("影片/平铺/乙 (2001).mkv", json!(129)),
        ("影片/某剧/Season 1/S01E01.mkv", json!(1399)),
        ("影片/某剧/Season 2/S02E03.mkv", json!(1399)),
        ("不联网/片/片.mkv", Value::Null),
    ] {
        assert_eq!(movie(&home, film)["tmdb_id"], id, "{film}");
    }
    assert_eq!(movie(&home, "影片/按编号/片.mkv")["title"], "本地标题");
    let episode = movie(&home, "影片/某剧/Season 2/S02E03.mkv");
    let names = ["title", "tmdb_season", "tmdb_episode", "episode_title"];
    assert_eq!(
        columns(&episode, &names),
        json!(["权力的游戏", 2, 3, "逝者未亡"])
    );

    // 来源里没有的那部不再查，其余的也不动。
    let before = home.movies();
    let count = scrapes(&home).len();
    scan(&home, "影片", |home| {
        let tasks = scrapes(home);
        tasks.len() > count && tasks.iter().all(|task| task["state"] == "done")
    });
    let last = &scrapes(&home)[0]["result"];
    assert_eq!((&last["success"], &last["failed"]), (&json!(0), &json!(0)));
    assert_eq!(lookups(&home), 1);
    for (path, row) in home.movies() {
        let names = ["title", "tmdb_id", "release_date", "cover_local"];
        assert_eq!(
            columns(&row, &names),
            columns(&before[&path], &names),
            "{path}"
        );
    }
}
