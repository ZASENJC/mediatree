//! DIFF-106：没刮削的文件夹显示什么名字。

mod common;

use std::collections::BTreeMap;

use common::*;
use serde_json::Value;

/// 目录、片名、番号。没识别出番号时，扫描把片名也写进番号。
type Row<'a> = (&'a str, &'a str, &'a str);

/// 库里只有这些影片时，各目录显示的名字。
async fn shown(movies: &[Row<'_>], more: &str) -> BTreeMap<String, String> {
    let (world, app) = golden().await;
    let (conn, _) = mt_store::open_and_migrate(&world.dir().join("browser.db")).unwrap();
    let mut sql = String::from("DELETE FROM movies;");
    for (index, (folder, title, code)) in movies.iter().enumerate() {
        sql += &format!(
            "INSERT INTO movies (path, folder_levels, title, code, media_root)
             VALUES ('/lib/{folder}/{index}.mkv', '{folder}', '{title}', '{code}', '/lib');"
        );
    }
    conn.execute_batch(&(sql + more)).unwrap();
    let mut names = BTreeMap::new();
    let folders = app.get("/api/folders").await.json();
    collect(&folders["tree"], &mut names);
    names
}

fn collect(nodes: &Value, names: &mut BTreeMap<String, String>) {
    for node in nodes.as_array().unwrap() {
        let text = |key: &str| node[key].as_str().unwrap().to_owned();
        names.insert(text("path"), text("display_title"));
        collect(&node["children"], names);
    }
}

fn unscraped<'a>(folder: &'a str, title: &'a str) -> Row<'a> {
    (folder, title, title)
}

fn assert_names(names: &BTreeMap<String, String>, expected: &[(&str, &str)]) {
    let expected = expected
        .iter()
        .map(|(path, name)| ((*path).to_owned(), (*name).to_owned()));
    assert_eq!(*names, expected.collect());
}

// DIFF-106
#[tokio::test]
async fn an_unscraped_folder_shows_the_title_its_movies_share() {
    let film = "Interstellar.2014.1080p.BluRay.x264-GRP";
    let season = "[VCB-Studio] Hyouka [Ma10p_1080p]";
    let names = shown(
        &[
            unscraped(film, "Interstellar 2014"),
            unscraped(season, "Hyouka"),
            unscraped(season, "Hyouka"),
            unscraped("Mixed [1080p]", "Inception"),
            unscraped("Mixed [1080p]", "Tenet"),
            unscraped("[G] Nameless", "Tenet"),
            unscraped("[G] Nameless", ""),
        ],
        "",
    )
    .await;
    assert_eq!(names[film], "Interstellar 2014");
    assert_eq!(names[season], "Hyouka");
    assert_eq!(names["Mixed [1080p]"], "Mixed [1080p]");
    assert_eq!(names["[G] Nameless"], "[G] Nameless");
}

// DIFF-106
#[tokio::test]
async fn a_real_code_does_not_replace_the_folder_name() {
    let names = shown(
        &[
            unscraped("[G] ABP-123 某标题", "ABP-123"),
            ("SSNI-456", "SSNI-456 另一部", "SSNI-456"),
        ],
        "",
    )
    .await;
    assert_eq!(names["[G] ABP-123 某标题"], "[G] ABP-123 某标题");
    assert_eq!(names["SSNI-456"], "SSNI-456 另一部");
}

// DIFF-106
#[tokio::test]
async fn extras_do_not_count() {
    let names = shown(
        &[
            unscraped("[G] Hyouka", "Hyouka"),
            unscraped("[G] Hyouka", "Making of"),
            unscraped("[G] Hyouka/SPs", "NCOP"),
        ],
        "UPDATE movies SET content_role='special' WHERE title IN ('Making of', 'NCOP');",
    )
    .await;
    assert_eq!(names["[G] Hyouka"], "Hyouka");
}

// DIFF-106
#[tokio::test]
async fn the_whole_subtree_must_agree() {
    let names = shown(
        &[
            unscraped("[G] Hyouka/S01", "Hyouka"),
            unscraped("[G] Hyouka/S02", "Hyouka"),
            unscraped("[G] 合集/Dune", "Dune"),
            unscraped("[G] 合集/Tenet", "Tenet"),
            unscraped("[G] Loose", "Alien"),
            unscraped("[G] Loose/[G] Heat", "Heat"),
            unscraped("[G] Loose/[G] Heat/CD2", "Heat"),
        ],
        "",
    )
    .await;
    assert_names(
        &names,
        &[
            ("[G] Hyouka", "Hyouka"),
            ("[G] Hyouka/S01", "S01"),
            ("[G] Hyouka/S02", "S02"),
            ("[G] Loose", "[G] Loose"),
            ("[G] Loose/[G] Heat", "Heat"),
            ("[G] Loose/[G] Heat/CD2", "CD2"),
            ("[G] 合集", "[G] 合集"),
            ("[G] 合集/Dune", "Dune"),
            ("[G] 合集/Tenet", "Tenet"),
        ],
    );
}

// DIFF-106
#[tokio::test]
async fn an_episode_number_is_not_part_of_the_title() {
    let single = "[ANi] Sousou no Frieren - 01 [1080P][Baha][WEB-DL][AAC AVC][CHT]";
    let names = shown(
        &[
            unscraped(single, "Sousou no Frieren - 01"),
            unscraped("[ANi] 86 [1080P]", "86 - 01"),
            unscraped("[ANi] 86 [1080P]", "86 - 02v2"),
            unscraped("Mob.Psycho.100.1080p", "Mob Psycho 100"),
            unscraped("[G] Mob Psycho 100", "Mob Psycho 100"),
            unscraped("[G] Mob Psycho 100", "Mob Psycho 100"),
        ],
        "UPDATE movies SET episode_number = 100 WHERE title = 'Mob Psycho 100';",
    )
    .await;
    assert_eq!(names[single], "Sousou no Frieren");
    assert_eq!(names["[ANi] 86 [1080P]"], "86");
    assert_eq!(names["Mob.Psycho.100.1080p"], "Mob Psycho 100");
    assert_eq!(names["[G] Mob Psycho 100"], "Mob Psycho 100");
}

// DIFF-106
#[tokio::test]
async fn a_folder_named_by_a_person_keeps_its_name() {
    let kept = [
        "2021",
        "沙丘 Dune (2021)",
        "沙丘 [tmdbid=438631]",
        "[tmdbid=438631] 沙丘",
        ".hidden",
        "4K 电影",
    ];
    let names = shown(&kept.map(|folder| unscraped(folder, "别的片名")), "").await;
    assert_names(&names, &kept.map(|folder| (folder, folder)));
}

// DIFF-106
#[tokio::test]
async fn scraped_titles_come_first() {
    let names = shown(
        &[
            unscraped("[G] Frieren", "Sousou no Frieren"),
            ("[G] Frieren", "葬送的芙莉莲", "Sousou no Frieren"),
            unscraped("Show/S01", "Hyouka"),
            ("Show/S02", "冰菓", "Hyouka"),
            // 分类目录里有的已刮削，有的没有。
            unscraped("Movies/[G] Alien", "Alien"),
            ("Movies/[G] Dune", "沙丘", "Dune"),
            unscraped("Movies/[G] Tenet", "Tenet"),
        ],
        "",
    )
    .await;
    assert_names(
        &names,
        &[
            ("Movies", "Movies"),
            ("Movies/[G] Alien", "Alien"),
            ("Movies/[G] Dune", "沙丘"),
            ("Movies/[G] Tenet", "Tenet"),
            ("Show", "冰菓"),
            ("Show/S01", "S01"),
            ("Show/S02", "冰菓"),
            ("[G] Frieren", "葬送的芙莉莲"),
        ],
    );
}

// DIFF-106
#[tokio::test]
async fn a_loose_movie_does_not_name_the_folders_beside_it() {
    let names = shown(
        &[
            ("Movies", "沙丘", "Dune"),
            unscraped("Movies/Alien (1979)", "Alien"),
            unscraped("Movies/[G] Heat", "Heat"),
            unscraped("Movies/科幻/Arrival", "Arrival"),
            ("Movies/科幻/Tenet", "信条", "Tenet"),
        ],
        "UPDATE movies SET tmdb_type = 'movie' WHERE title = '沙丘';",
    )
    .await;
    assert_names(
        &names,
        &[
            ("Movies", "Movies"),
            ("Movies/Alien (1979)", "Alien (1979)"),
            ("Movies/[G] Heat", "Heat"),
            ("Movies/科幻", "科幻"),
            ("Movies/科幻/Arrival", "Arrival"),
            ("Movies/科幻/Tenet", "信条"),
        ],
    );
}

// DIFF-106
#[tokio::test]
async fn seasons_and_extras_take_the_title_above() {
    let names = shown(
        &[
            ("Frieren", "葬送的芙莉莲", "Frieren"),
            unscraped("Frieren/Season 1", "Frieren"),
            unscraped("Frieren/第2季", "Frieren"),
            unscraped("Frieren/SP", "Frieren"),
            // 其他子目录即使在剧集下面也用自己的名字。
            ("Hyouka", "冰菓", "Hyouka"),
            unscraped("Hyouka/Season 1", "Hyouka"),
            unscraped("Hyouka/其他", "Hyouka"),
        ],
        "UPDATE movies SET tmdb_type = 'tv', episode_number = 3 WHERE title = '冰菓';",
    )
    .await;
    assert_names(
        &names,
        &[
            ("Frieren", "葬送的芙莉莲"),
            ("Frieren/SP", "葬送的芙莉莲"),
            ("Frieren/Season 1", "葬送的芙莉莲"),
            ("Frieren/第2季", "葬送的芙莉莲"),
            ("Hyouka", "Hyouka"),
            ("Hyouka/Season 1", "冰菓"),
            ("Hyouka/其他", "其他"),
        ],
    );
}

// DIFF-106
#[tokio::test]
async fn a_category_keeps_its_name() {
    let names = shown(
        &[
            ("Movies/Dune", "沙丘", "Dune"),
            ("Movies/诺兰/Inception", "盗梦空间", "Inception"),
            ("Movies/诺兰/Tenet", "信条", "Tenet"),
            ("Fate/Fate Zero/Season 1", "Fate/Zero", "Fate Zero"),
            ("Fate/Fate Zero/Season 2", "Fate/Zero 第二季", "Fate Zero"),
            ("Fate/UBW", "Fate/stay night UBW", "Fate UBW"),
            // 季目录旁边还有别的影片。
            ("Hyouka/Season 1", "冰菓", "Hyouka"),
            unscraped("Hyouka/剧场版", "Hyouka Movie"),
        ],
        "",
    )
    .await;
    for category in ["Movies", "Movies/诺兰", "Fate", "Hyouka"] {
        let name = category.rsplit('/').next().unwrap();
        assert_eq!(names[category], name);
    }
    assert_eq!(names["Movies/Dune"], "沙丘");
    assert_eq!(names["Fate/Fate Zero"], "Fate/Zero");
    assert_eq!(names["Fate/Fate Zero/Season 2"], "Fate/Zero 第二季");
}

// DIFF-106
#[tokio::test]
async fn different_movies_in_one_folder_do_not_name_it() {
    let names = shown(
        &[
            ("Two", "沙丘", "Dune"),
            ("Two", "信条", "Tenet"),
            ("Half", "沙丘", "Dune"),
            unscraped("Half", "Alien"),
            // 只有一部分集刮削过，仍是同一部剧集。
            ("Frieren", "葬送的芙莉莲", "Sousou no Frieren - 01"),
            ("Frieren", "葬送的芙莉莲", "Sousou no Frieren - 02"),
            unscraped("Frieren", "Sousou no Frieren - 03"),
            // 上级的片名不会盖过自己的影片。
            ("Show", "冰菓", "Hyouka"),
            ("Show/SP", "沙丘", "Dune"),
            ("Show/SP", "信条", "Tenet"),
        ],
        "",
    )
    .await;
    assert_names(
        &names,
        &[
            ("Frieren", "葬送的芙莉莲"),
            ("Half", "Half"),
            ("Show", "冰菓"),
            ("Show/SP", "SP"),
            ("Two", "Two"),
        ],
    );
}

// DIFF-106
#[tokio::test]
async fn a_folder_without_movies_uses_the_title_its_folders_agree_on() {
    let names = shown(
        &[
            // 各季标题不同时取第一个。
            ("Mouban/Season 1", "某番", "Mouban"),
            ("Mouban/Season 2", "某番 第二季", "Mouban"),
            ("Hyouka/上", "冰菓", "Hyouka"),
            ("Hyouka/下", "冰菓", "Hyouka"),
            // 直接放着没刮削的影片，旁边的目录说明不了它是什么。
            unscraped("Loose", "Alien"),
            ("Loose/Dune", "沙丘", "Dune"),
        ],
        "",
    )
    .await;
    assert_names(
        &names,
        &[
            ("Hyouka", "冰菓"),
            ("Hyouka/上", "冰菓"),
            ("Hyouka/下", "冰菓"),
            ("Loose", "Loose"),
            ("Loose/Dune", "沙丘"),
            ("Mouban", "某番"),
            ("Mouban/Season 1", "某番"),
            ("Mouban/Season 2", "某番 第二季"),
        ],
    );
}

// DIFF-106
#[tokio::test]
async fn a_category_with_a_single_folder_keeps_its_name() {
    let names = shown(
        &[
            ("Movies/Dune", "沙丘", "Dune"),
            // 发布目录里只有一层子目录时，它不是分类。
            ("New/Tenet.2020.1080p.x265-GRP/Tenet", "信条", "Tenet"),
            unscraped("New/[G] Heat/CD1", "Heat"),
        ],
        "",
    )
    .await;
    assert_names(
        &names,
        &[
            ("Movies", "Movies"),
            ("Movies/Dune", "沙丘"),
            ("New", "New"),
            ("New/Tenet.2020.1080p.x265-GRP", "信条"),
            ("New/Tenet.2020.1080p.x265-GRP/Tenet", "信条"),
            ("New/[G] Heat", "Heat"),
            ("New/[G] Heat/CD1", "CD1"),
        ],
    );
}
