//! DIFF-111: `scan.move_movies` keeps the row of a renamed file.

mod support;

use serde_json::{json, Value as Json};
use storage_api::MAX_UPSERT_ITEMS;
use storaged::{ErrorCode, Service};
use support::{acquire, rows, seed, service, Lease, Scratch};

const NAME: &str = "scan.move_movies";
const LIBRARY: &str = "
INSERT INTO movies (id, path, code, media_root, folder_levels, clean_title, title, tmdb_id,
    scraper_source, overview, cover_local, cover_remote, fanart_local, episode_still_local) VALUES
  (1, '/a/x/1.mkv', '1', '/a', 'x', 'One', 'Scraped', 42, 'tmdb', 'Text',
   '0123456789abcdef', 'https://img/1.jpg', 'https://img/b.jpg', '/a/x/1-thumb.jpg'),
  (2, '/a/x/2.mkv', '2', '/a', 'x', 'Two', 'Two', NULL, NULL, NULL,
   '/a/x/poster.jpg', NULL, '/a/x/fanart.jpg', NULL),
  (3, '/b/1.mkv', '1', '/b', '.', 'One', 'One', NULL, NULL, NULL, NULL, NULL, NULL, NULL);
INSERT INTO user_data (user_id, item_id, playback_position_ticks, is_favorite)
  VALUES ('web', '1', 700, 1), ('web', '2', 900, 0);
INSERT INTO tags (movie_id, tag) VALUES (1, 'favorite'), (2, 'watched');
INSERT INTO categories (name, movie_ids) VALUES ('mine', '[1, 2]');";

fn change(from: &str, to: &str, forget_scraped: bool) -> Json {
    json!({ "from": from, "to": to, "forget_scraped": forget_scraped })
}

fn args(moves: impl Into<Json>) -> Json {
    json!({ "media_root": "/a", "moves": moves.into() })
}

fn started(scratch: &Scratch) -> (Service, Lease) {
    let service = service(scratch);
    seed(&service, LIBRARY);
    let lease = acquire(&service, "/a", "scan@1");
    (service, lease)
}

fn history(service: &Service) -> Vec<Vec<Json>> {
    [
        "SELECT * FROM user_data ORDER BY item_id",
        "SELECT * FROM tags ORDER BY movie_id",
        "SELECT * FROM categories",
    ]
    .map(|sql| rows(service, sql))
    .to_vec()
}

#[test]
fn diff_111_a_renamed_movie_keeps_its_id_and_what_users_did() {
    let scratch = Scratch::new("move");
    let (service, lease) = started(&scratch);
    let before = history(&service);
    let moves = json!([
        change("/a/x/1.mkv", "/a/x/01.mkv", false),
        change("/a/x/2.mkv", "/a/y/2.mkv", false),
        change("/a/unknown.mkv", "/a/new.mkv", false),
    ]);
    let done = lease.run(&service, NAME, args(moves.clone()));
    assert_eq!(done, json!({ "moved": 2 }));
    // A scan that was killed after this command may send it again.
    assert_eq!(
        lease.run(&service, NAME, args(moves)),
        json!({ "moved": 0 })
    );
    assert_eq!(history(&service), before);

    let sql = "SELECT id, path, title, tmdb_id, overview, cover_local, cover_remote, \
               fanart_local, episode_still_local FROM movies WHERE media_root='/a' ORDER BY id";
    let (key, cover, backdrop) = ("0123456789abcdef", "https://img/1.jpg", "https://img/b.jpg");
    assert_eq!(
        rows(&service, sql),
        [
            // In the same folder only the still was named after the file.
            json!([
                1,
                "/a/x/01.mkv",
                "Scraped",
                42,
                "Text",
                key,
                cover,
                backdrop,
                null
            ]),
            // The title was the old file name; both pictures stayed in the old folder.
            json!([2, "/a/y/2.mkv", null, null, null, null, null, null, null]),
        ]
    );
}

#[test]
fn diff_111_forgetting_clears_what_clear_scraped_clears() {
    let scratch = Scratch::new("forget");
    let (service, lease) = started(&scratch);
    let columns = rows(&service, "SELECT name FROM pragma_table_info('movies')");
    let columns: Vec<_> = columns.iter().map(|row| row[0].as_str().unwrap()).collect();
    // Every column gets a value, so that one the command misses shows up.
    let kept = ["id", "path", "media_root", "folder_levels", "content_role"];
    let filled: Vec<_> = columns.iter().filter(|name| !kept.contains(name)).collect();
    let filled: Vec<_> = filled.iter().map(|name| format!("\"{name}\"=7")).collect();
    seed(
        &service,
        &format!("UPDATE movies SET {} WHERE id IN (1, 2)", filled.join(", ")),
    );
    seed(
        &service,
        "UPDATE movies SET media_root='/c', path='/c/2.mkv' WHERE id=2",
    );
    let clear = json!({ "media_root": "/c", "reason": "scraper_disabled" });
    acquire(&service, "/c", "metadata@1").run(&service, "metadata.clear_scraped", clear);
    let moves = json!([change("/a/x/1.mkv", "/a/x/01.mkv", true)]);
    lease.run(&service, NAME, args(moves));

    let from_the_name = ["clean_title", "display_title", "episode_number"];
    for name in columns {
        let sql = format!("SELECT \"{name}\" FROM movies WHERE id IN (1, 2) ORDER BY id");
        let values = rows(&service, &sql);
        if from_the_name.contains(&name) {
            assert_eq!(values[0], json!([null]), "{name}");
        } else if !["id", "path", "media_root", "updated_at"].contains(&name)
            && !["fanart_local"].contains(&name)
        {
            assert_eq!(values[0], values[1], "{name}");
        }
    }
}

#[test]
fn diff_111_pictures_the_user_chose_outlive_a_new_identity() {
    let scratch = Scratch::new("chosen");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "UPDATE movies SET cover_local='fedcba9876543210', cover_remote='', \
         fanart_local='00112233445566ff' WHERE id=2",
    );
    let moves = json!([
        change("/a/x/1.mkv", "/a/y/1.mkv", true),
        change("/a/x/2.mkv", "/a/y/2.mkv", true),
    ]);
    lease.run(&service, NAME, args(moves));
    let sql = "SELECT cover_local, cover_remote, fanart_local FROM movies \
               WHERE media_root='/a' ORDER BY id";
    assert_eq!(
        rows(&service, sql),
        [
            json!([null, null, null]),
            json!(["fedcba9876543210", null, "00112233445566ff"]),
        ]
    );
}

#[test]
fn diff_111_a_taken_target_keeps_both_rows() {
    let scratch = Scratch::new("taken");
    let (service, lease) = started(&scratch);
    let (movies, before) = (
        rows(&service, "SELECT * FROM movies ORDER BY id"),
        history(&service),
    );
    let moves = json!([change("/a/x/1.mkv", "/a/x/2.mkv", true)]);
    assert_eq!(
        lease.run(&service, NAME, args(moves)),
        json!({ "moved": 0 })
    );
    assert_eq!(rows(&service, "SELECT * FROM movies ORDER BY id"), movies);
    assert_eq!(history(&service), before);
}

#[test]
fn diff_111_a_move_stays_inside_its_library() {
    let scratch = Scratch::new("inside");
    let (service, lease) = started(&scratch);
    let rejected = |args: Json| {
        let error = service.dispatch(NAME, &lease.request(args)).unwrap_err();
        error.code
    };
    for to in ["/b/2.mkv", "/ab/1.mkv", "/a/", "/a", "/a/../b/2.mkv", ""] {
        let moves = json!([
            change("/a/x/2.mkv", "/a/ok.mkv", false),
            change("/a/x/1.mkv", to, false),
        ]);
        assert_eq!(rejected(args(moves)), ErrorCode::ScopeMismatch, "{to}");
    }
    let other = json!({ "media_root": "/b", "moves": [] });
    assert_eq!(rejected(other), ErrorCode::ScopeMismatch);
    let many = vec![change("/a/x/1.mkv", "/a/x/1.mkv", false); MAX_UPSERT_ITEMS + 1];
    assert_eq!(rejected(args(many)), ErrorCode::InvalidArguments);

    // Another library's movie is not found under this one.
    let moves = json!([change("/b/1.mkv", "/a/1.mkv", false)]);
    assert_eq!(
        lease.run(&service, NAME, args(moves)),
        json!({ "moved": 0 })
    );
    let paths = rows(&service, "SELECT path FROM movies ORDER BY id");
    assert_eq!(
        paths,
        [
            json!(["/a/x/1.mkv"]),
            json!(["/a/x/2.mkv"]),
            json!(["/b/1.mkv"])
        ]
    );
}
