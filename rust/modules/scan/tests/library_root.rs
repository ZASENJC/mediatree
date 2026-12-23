//! Movies directly in the root of a library, as a scan stores them and the pages read them.

mod support;

use mt_store::queries::{get_folder_tree_from_db, get_movies, FolderTreeOptions, MovieQuery};
use mt_store::sql::is_library_root;
use mt_store::{open_readonly, ReadGrant};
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
