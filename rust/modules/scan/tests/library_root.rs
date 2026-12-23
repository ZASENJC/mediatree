//! Movies directly in the root of a library, as a scan stores them and the pages read them.

mod support;

use std::collections::BTreeMap;

use mt_naming::{has_complete_scraped_data, ScrapedColumns};
use mt_store::queries::{get_folder_tree_from_db, get_movies, FolderTreeOptions, MovieQuery};
use mt_store::sql::is_library_root;
use mt_store::{open_readonly, ReadGrant};
use serde_json::json;
use support::Rig;

// DIFF-122
#[tokio::test(flavor = "multi_thread")]
async fn a_scan_stores_the_root_as_the_pages_look_it_up() {
    let rig = Rig::new().await;
    let root = rig.library("Films").await;
    for name in [
        "沙丘 (2021).mkv",
        "攻壳机动队 (1995).mkv",
        "合集/A.mkv",
        "合集/B.mkv",
    ] {
        rig.touch(&format!("Films/{name}"));
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;

    let database = rig.world.dir().join("data/browser.db");
    let grant = ReadGrant::all_tables([
        "movies",
        "tags",
        "user_data",
        "categories",
        "folder_special_settings",
    ]);
    let store = open_readonly(&database, grant).unwrap();
    let list = |query: &MovieQuery| {
        let page = get_movies(store.connection(), query).unwrap();
        let folders = page.movies.iter().map(|movie| {
            let folder = movie.text("folder_levels");
            assert_eq!(is_library_root(folder), query.loose_in.is_some());
            folder.map(str::to_owned)
        });
        (page.total, folders.collect::<Vec<_>>())
    };
    let loose = MovieQuery {
        loose_in: Some(vec![root.clone()]),
        ..MovieQuery::default()
    };
    let stored = Some(".".to_owned());
    assert_eq!(list(&loose), (2, vec![stored.clone(), stored]));
    let folder = MovieQuery {
        folder: "合集".to_owned(),
        ..MovieQuery::default()
    };
    assert_eq!(list(&folder).0, 2);

    // Installed Android apps find the movies of the root in this node.
    let options = FolderTreeOptions::default();
    let tree = get_folder_tree_from_db(store.connection(), &root, options).unwrap();
    let nodes: Vec<_> = tree
        .iter()
        .map(|node| (node.path.as_str(), node.movie_count))
        .collect();
    assert_eq!(nodes, [(".", 2), ("合集", 2)]);
}

/// The covers by file name, below the library.
fn covers(rig: &Rig, root: &str) -> BTreeMap<String, Option<String>> {
    let sql = "SELECT path || '|' || COALESCE(cover_local, '-') FROM movies";
    let covers = rig.column(sql).into_iter().map(|line| {
        let (path, cover) = line.split_once('|').unwrap();
        let name = path.rsplit('/').next().unwrap().to_owned();
        let cover = cover.strip_prefix(&format!("{root}/")).unwrap_or(cover);
        (name, (cover != "-").then(|| cover.to_owned()))
    });
    covers.collect()
}

fn needs_cover(rig: &Rig, name: &str) -> bool {
    let column = |column: &str| {
        let sql = format!("SELECT COALESCE({column}, '') FROM movies WHERE path LIKE '%/{name}'");
        rig.column(&sql).remove(0)
    };
    let (local, remote) = (column("cover_local"), column("cover_remote"));
    !has_complete_scraped_data(&ScrapedColumns {
        title: Some("a"),
        cover_local: Some(&local),
        cover_remote: Some(&remote),
        source_id: Some("1"),
        ..ScrapedColumns::default()
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_122_a_scan_leaves_the_covers_of_films_in_one_folder_alone() {
    let rig = Rig::new().await;
    let root = rig.library("Films").await;
    let films = [
        "沙丘 (2021).mkv",
        "合集/攻壳机动队 (1995).mkv",
        "合集/阿基拉 (1988).mkv",
        "合集/红辣椒 (2006).mkv",
    ];
    let pictures = [
        "poster.jpg",
        "随便一张.jpg",
        "合集/a.jpg",
        "合集/cover.jpg",
        "合集/红辣椒 (2006)-poster.jpg",
    ];
    for name in films.iter().chain(&pictures) {
        rig.touch(&format!("Films/{name}"));
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    let own = Some("合集/红辣椒 (2006)-poster.jpg".to_owned());
    let mut expected = BTreeMap::from([
        ("沙丘 (2021).mkv".to_owned(), None),
        ("攻壳机动队 (1995).mkv".to_owned(), None),
        ("阿基拉 (1988).mkv".to_owned(), None),
        ("红辣椒 (2006).mkv".to_owned(), own),
    ]);
    assert_eq!(covers(&rig, &root), expected);

    for movie in rig.movies() {
        let name = movie.path.rsplit('/').next().unwrap();
        let (address, key) = (
            format!("https://image.example/{}", movie.id),
            "0123456789abcdef",
        );
        if name.starts_with("攻壳机动队") {
            let upload = json!({ "movie_id": movie.id, "cover_local": key });
            rig.command("artwork", "artwork.set_movie_cover", upload)
                .await;
        } else if expected[name].is_none() {
            let fields = json!({
                "title": "刮削到的片名", "cover_remote": address, "tmdb_id": movie.id,
                "tmdb_type": "movie", "scraper_source": "tmdb",
            });
            let scraped = json!({
                "movie_id": movie.id, "media_root": root, "fields": fields, "replace": true,
            });
            rig.command("metadata", "metadata.apply_movie", scraped)
                .await;
            let cover = json!({
                "media_root": root, "movie_ids": [movie.id], "cover_remote": address,
                "cover_local": key,
            });
            rig.command("artwork", "artwork.set_cover_local", cover)
                .await;
        } else {
            continue;
        }
        expected.insert(name.to_owned(), Some(key.to_owned()));
    }
    assert_eq!(covers(&rig, &root), expected);
    for _ in 0..2 {
        rig.scan(&module, &root).await;
        assert_eq!(covers(&rig, &root), expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_122_covers_that_earlier_versions_shared_are_removed() {
    let rig = Rig::new().await;
    let root = rig.library("Films").await;
    for name in [
        "沙丘 (2021).mkv",
        "降临 (2016).mkv",
        "降临 (2016).jpg",
        "poster.jpg",
        "单片/阿凡达 (2009).mkv",
        "单片/poster.jpg",
    ] {
        rig.touch(&format!("Films/{name}"));
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    rig.edit(&format!(
        "UPDATE movies SET cover_local='{root}/poster.jpg', scraper_source='tmdb', source_id='1' \
         WHERE folder_levels='.'"
    ));
    assert!(!needs_cover(&rig, "沙丘 (2021).mkv"));

    rig.scan(&module, &root).await;
    let cover = |name: &str| Some(name.to_owned());
    let expected = BTreeMap::from([
        ("沙丘 (2021).mkv".to_owned(), None),
        ("降临 (2016).mkv".to_owned(), cover("降临 (2016).jpg")),
        ("阿凡达 (2009).mkv".to_owned(), cover("单片/poster.jpg")),
    ]);
    assert_eq!(covers(&rig, &root), expected);
    assert!(needs_cover(&rig, "沙丘 (2021).mkv"));
    assert!(!needs_cover(&rig, "降临 (2016).mkv"));
}
