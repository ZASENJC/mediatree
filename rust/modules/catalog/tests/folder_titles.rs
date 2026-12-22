//! DIFF-106：没刮削的文件夹用扫描得到的片名，前提是里面的正片片名都相同。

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
            unscraped("Nameless", "Tenet"),
            unscraped("Nameless", ""),
        ],
        "",
    )
    .await;
    assert_eq!(names[film], "Interstellar 2014");
    assert_eq!(names[season], "Hyouka");
    assert_eq!(names["Mixed [1080p]"], "Mixed [1080p]");
    assert_eq!(names["Nameless"], "Nameless");
}

// DIFF-106
#[tokio::test]
async fn a_real_code_does_not_replace_the_folder_name() {
    let names = shown(
        &[
            unscraped("ABP-123 某标题", "ABP-123"),
            ("SSNI-456", "SSNI-456 另一部", "SSNI-456"),
        ],
        "",
    )
    .await;
    assert_eq!(names["ABP-123 某标题"], "ABP-123 某标题");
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
            unscraped("Show/S01", "Hyouka"),
            unscraped("Show/S02", "Hyouka"),
            unscraped("Movies/[G] Dune", "Dune"),
            unscraped("Movies/[G] Tenet", "Tenet"),
            unscraped("Loose", "Alien"),
            unscraped("Loose/[G] Heat", "Heat"),
            unscraped("Loose/[G] Heat/CD2", "Heat"),
        ],
        "",
    )
    .await;
    let expected = [
        ("Loose", "Loose"),
        ("Loose/[G] Heat", "Heat"),
        ("Loose/[G] Heat/CD2", "Heat"),
        ("Movies", "Movies"),
        ("Movies/[G] Dune", "Dune"),
        ("Movies/[G] Tenet", "Tenet"),
        ("Show", "Hyouka"),
        ("Show/S01", "Hyouka"),
        ("Show/S02", "Hyouka"),
    ];
    let expected = expected.map(|(path, name)| (path.to_owned(), name.to_owned()));
    assert_eq!(names, BTreeMap::from(expected));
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
            // 分类目录里有的已刮削，有的没有；分类目录按原来的规则取下级的标题。
            unscraped("Movies/[G] Alien", "Alien"),
            ("Movies/[G] Dune", "沙丘", "Dune"),
            unscraped("Movies/[G] Tenet", "Tenet"),
        ],
        "",
    )
    .await;
    assert_eq!(names["[G] Frieren"], "葬送的芙莉莲");
    assert_eq!((&*names["Show"], &*names["Show/S01"]), ("冰菓", "Hyouka"));
    assert_eq!(names["Movies"], "沙丘");
    assert_eq!(names["Movies/[G] Alien"], "Alien");
    assert_eq!(names["Movies/[G] Tenet"], "Tenet");
}
