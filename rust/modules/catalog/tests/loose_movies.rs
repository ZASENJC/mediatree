//! DIFF-122：直接放在媒体库根目录的影片。

mod common;

use common::*;
use sdk::testkit::{TestApp, TestWorld};
use serde_json::{json, Value};

type App = TestApp<catalog::Catalog>;

/// `/a` 根目录有三部，`/b` 有一部；其余的在子目录里，或是特殊集。扫描存的是 `.`，另两种来自旧数据。
const LOOSE: &str = "
    INSERT INTO movies (id, code, path, folder_levels, title, media_root, created_at, release_date) VALUES
      (1, '', '/a/C.mkv', '.',  'C', '/a', '2026-01-01', '2003-01-01'),
      (2, '', '/a/A.mkv', '.',  'A', '/a', '2026-01-03', '2001-01-01'),
      (3, '', '/a/B.mkv', '',   'B', '/a', '2026-01-02', '2002-01-01'),
      (4, '', '/b/D.mkv', NULL, 'D', '/b', '2026-01-04', '2004-01-01');
    INSERT INTO tags (movie_id, tag) VALUES (2, 'favorite');";
const FOLDERS: &str = "
    INSERT INTO movies (id, code, path, folder_levels, title, media_root, content_role, special_parent_levels) VALUES
      (10, '', '/a/Show/1.mkv',    'Show',    'S', '/a', 'main',    NULL),
      (11, '', '/a/Show/sp/1.mkv', 'Show/sp', 'P', '/a', 'special', 'Show'),
      (12, '', '/c/Show/1.mkv',    'Show',    'S', '/c', 'main',    NULL),
      (13, '', '/d/sp1.mkv',       '.',       'P', '/d', 'special', '');";

async fn library(sql: &str) -> (TestWorld, App) {
    let (world, app) = golden().await;
    let (conn, _) = mt_store::open_and_migrate(&world.dir().join("browser.db")).unwrap();
    conn.execute_batch(&format!("DELETE FROM movies; {sql}"))
        .unwrap();
    (world, app)
}

async fn get(app: &App, uri: &str) -> Value {
    let reply = app.get(uri).await;
    assert_eq!(reply.status, 200, "{uri}: {}", reply.text());
    reply.json()
}

/// 列出的影片 ID 和总数。
async fn listed(app: &App, query: &str) -> (Vec<i64>, i64) {
    let page = get(app, &format!("/api/loose-movies{query}")).await;
    let movies = page["movies"].as_array().unwrap().iter();
    let ids = movies.map(|movie| movie["id"].as_i64().unwrap());
    (ids.collect(), page["total"].as_i64().unwrap())
}

// DIFF-122
#[tokio::test]
async fn diff_122_movies_in_the_root_are_listed_per_library() {
    let (_world, app) = library(&[LOOSE, FOLDERS].concat()).await;
    assert_eq!(listed(&app, "?media_root=/a").await, (vec![2, 3, 1], 3));
    assert_eq!(listed(&app, "?media_root=/b").await, (vec![4], 1));
    assert_eq!(listed(&app, "").await, (vec![4, 2, 3, 1], 4));
}

// DIFF-122：不指定库时与目录树一样，不列已经不在的库。
#[tokio::test]
async fn diff_122_libraries_that_are_gone_are_not_listed() {
    let media = tempfile::tempdir().unwrap();
    let root = media.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("a")).unwrap();
    let world = world(&golden_db(), &root).await;
    let (conn, _) = mt_store::open_and_migrate(&world.dir().join("browser.db")).unwrap();
    let rows = LOOSE.replace("'/", &format!("'{}/", root.display()));
    conn.execute_batch(&format!("DELETE FROM movies; {rows}"))
        .unwrap();
    let app = mount(&world).await;
    assert_eq!(listed(&app, "").await, (vec![2, 3, 1], 3));
}

// DIFF-122
#[tokio::test]
async fn diff_122_a_root_without_movies_or_with_specials_only_is_empty() {
    let (_world, app) = library(&[LOOSE, FOLDERS].concat()).await;
    let empty = json!({ "movies": [], "total": 0 });
    for root in ["/c", "/d", "/unknown"] {
        let page = get(&app, &format!("/api/loose-movies?media_root={root}")).await;
        assert_eq!(page, empty, "{root}");
    }
}

// DIFF-122
#[tokio::test]
async fn diff_122_sorting_and_paging_are_those_of_the_movie_list() {
    let (_world, app) = library(LOOSE).await;
    for (sort, expected) in [
        ("created_desc", [4, 2, 3, 1]),
        ("created_asc", [1, 3, 2, 4]),
        ("release_date_desc", [4, 1, 3, 2]),
        ("release_date_asc", [2, 3, 1, 4]),
        ("name", [2, 3, 1, 4]),
        ("unknown", [4, 2, 3, 1]),
    ] {
        let query = format!("?sort={sort}");
        assert_eq!(listed(&app, &query).await, (expected.to_vec(), 4), "{sort}");
        // 库里只有根目录的影片时，两个接口的回答相同。
        let page = get(&app, &format!("/api/loose-movies{query}")).await;
        assert_eq!(page, get(&app, &format!("/api/movies{query}")).await);
    }
    let (mut random, total) = listed(&app, "?sort=random").await;
    random.sort_unstable();
    assert_eq!((random, total), (vec![1, 2, 3, 4], 4));

    let page = "?media_root=/a&sort=name&limit=2";
    assert_eq!(listed(&app, page).await, (vec![2, 3], 3));
    let page = format!("{page}&offset=2");
    assert_eq!(listed(&app, &page).await, (vec![1], 3));
    assert_eq!(app.get("/api/loose-movies?limit=x").await.status, 422);
}

// DIFF-122：旧版 Android 客户端靠名叫 `.` 的节点显示根目录的影片。
#[tokio::test]
async fn diff_122_the_folder_tree_still_has_the_root() {
    let (_world, app) = library(&[LOOSE, FOLDERS].concat()).await;
    let tree = get(&app, "/api/folders?media_root=/a").await;
    let nodes = tree["tree"].as_array().unwrap();
    let names: Vec<_> = nodes.iter().map(|node| &node["name"]).collect();
    assert_eq!(names, [".", "Show"]);
    // Python 在同样的数据上返回的，只有 `display_title` 不同：片名不一致时显示目录名（DIFF-106）。
    let expected = json!({
        "name": ".", "path": ".", "children": [], "movie_count": 2, "video_count": 2,
        "cover": null, "random_cover": null, "backdrop": null, "is_leaf": true,
        "media_root": "/a", "created_max": "2026-01-03", "release_date_max": "2003-01-01",
        "watched_count": 1, "folder_watched": false, "progress_percent": 50,
        "tmdb_id": null, "tmdb_type": null, "special_count": 0, "show_specials": false,
        "display_title": ".",
    });
    assert_eq!(nodes[0], expected);
}

/// 库密码只由界面核对（DIFF-011），这里与其他读接口一样不拦。
// DIFF-122
#[tokio::test]
async fn diff_122_a_library_with_a_password_reads_like_the_movie_list() {
    let (_world, app) = library(
        "INSERT INTO movies (id, code, path, folder_levels, media_root)
         VALUES (1, '', '/media/library/A.mkv', '.', '/media/library');",
    )
    .await;
    let locked = get(&app, "/api/library-passwords").await;
    assert_eq!(locked[0]["media_root"], "/media/library");
    let query = "?media_root=/media/library";
    let page = get(&app, &format!("/api/loose-movies{query}")).await;
    assert_eq!(page["total"], 1);
    assert_eq!(page, get(&app, &format!("/api/movies{query}")).await);
}
