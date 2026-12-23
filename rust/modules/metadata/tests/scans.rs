//! 真实的扫描和刮削：host、storaged、扫描模块和插件都是真的，上游按录制的应答回放。

mod support;

use std::fs;
use std::path::Path;

use sdk::web::percent_encode;
use serde_json::{json, Map, Value};
use support::{Installation, Seed};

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
