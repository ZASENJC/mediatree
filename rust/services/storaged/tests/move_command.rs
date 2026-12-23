//! DIFF-111: `scan.move_movies` keeps the row of a renamed file.

mod support;

use serde_json::{json, Value as Json};
use storage_api::MAX_MOVES;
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

fn change(id: i64, from: &str, to: &str, forget_scraped: bool) -> Json {
    json!({ "id": id, "from": from, "to": to, "forget_scraped": forget_scraped })
}

fn skipped(id: i64, reason: &str) -> Json {
    json!({ "id": id, "reason": reason })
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

fn everything(service: &Service) -> Vec<Vec<Json>> {
    let mut tables = history(service);
    tables.push(rows(service, "SELECT * FROM movies ORDER BY id"));
    tables
}

#[test]
fn diff_111_a_renamed_movie_keeps_its_id_and_what_users_did() {
    let scratch = Scratch::new("move");
    let (service, lease) = started(&scratch);
    let before = history(&service);
    let moves = json!([
        change(1, "/a/x/1.mkv", "/a/x/01.mkv", false),
        change(2, "/a/x/2.mkv", "/a/y/2.mkv", false),
        change(2, "/a/unknown.mkv", "/a/new.mkv", false),
    ]);
    let done = lease.run(&service, NAME, args(moves.clone()));
    let unknown = skipped(2, "changed");
    assert_eq!(done, json!({ "moved": 2, "skipped": [unknown] }));
    // A scan that was killed after this command may send it again.
    let again = lease.run(&service, NAME, args(moves));
    let changed = [1, 2, 2].map(|id| skipped(id, "changed"));
    assert_eq!(again, json!({ "moved": 0, "skipped": changed }));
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
        r#"UPDATE movies SET scraper_raw='["7", 7]';
           UPDATE movies SET media_root='/c', path='/c/2.mkv' WHERE id=2"#,
    );
    let clear = json!({ "media_root": "/c", "reason": "scraper_disabled" });
    acquire(&service, "/c", "metadata@1").run(&service, "metadata.clear_scraped", clear);
    let moves = json!([change(1, "/a/x/1.mkv", "/a/x/01.mkv", true)]);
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
         fanart_local='00112233445566ff' WHERE id=2;
         UPDATE movies SET cover_local='user-0123456789abcdef', cover_remote='https://img/3.jpg', \
         scraper_source='tmdb', media_root='/a', path='/a/x/3.mkv' WHERE id=3",
    );
    let moves = json!([
        change(1, "/a/x/1.mkv", "/a/y/1.mkv", true),
        change(2, "/a/x/2.mkv", "/a/y/2.mkv", true),
        change(3, "/a/x/3.mkv", "/a/y/3.mkv", true),
    ]);
    lease.run(&service, NAME, args(moves));
    let sql = "SELECT cover_local, cover_remote, fanart_local FROM movies \
               WHERE media_root='/a' ORDER BY id";
    assert_eq!(
        rows(&service, sql),
        [
            json!([null, null, null]),
            json!(["fedcba9876543210", "", "00112233445566ff"]),
            json!(["user-0123456789abcdef", "https://img/3.jpg", null]),
        ]
    );
}

#[test]
fn diff_111_what_the_user_entered_stays_without_a_source() {
    let scratch = Scratch::new("entered");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        r#"UPDATE movies SET title='Mine', actress='Somebody', release_date='2020-01-01',
             tmdb_type='tv', tmdb_season=1, tmdb_episode=2, episode_number=2 WHERE id=2;
           INSERT INTO movies (id, path, code, media_root, clean_title, title, local_metadata)
             VALUES (4, '/a/x/4.mkv', '4', '/a', 'Four', 'From NFO', '{"nfo":{"title":"From NFO"}}');"#,
    );
    let moves = json!([
        change(2, "/a/x/2.mkv", "/a/x/3.mkv", true),
        change(4, "/a/x/4.mkv", "/a/x/5.mkv", true),
    ]);
    lease.run(&service, NAME, args(moves));
    let sql = "SELECT title, actress, release_date, clean_title, tmdb_type, tmdb_season, \
               tmdb_episode, episode_number FROM movies WHERE id IN (2, 4) ORDER BY id";
    let nothing = json!(null);
    assert_eq!(
        rows(&service, sql),
        [
            json!([
                "Mine",
                "Somebody",
                "2020-01-01",
                nothing,
                nothing,
                nothing,
                nothing,
                nothing
            ]),
            json!([nothing, nothing, nothing, nothing, nothing, nothing, nothing, nothing]),
        ]
    );
}

/// An edit and a value from the source look the same, except that the source has not supplied
/// the edit.
#[test]
fn diff_111_what_the_user_changed_on_a_scraped_movie_outlives_a_new_name() {
    let scratch = Scratch::new("edited");
    let (service, lease) = started(&scratch);
    let raw = r#"{"title":"Scraped","tagline":null,"runtime":90,"date":"2020-01-01","cast":["Somebody"]}"#;
    seed(
        &service,
        &format!(
            "INSERT INTO movies (id, path, code, media_root) VALUES (4, '/a/x/4.mkv', '4', '/a');
             UPDATE movies SET scraper_source='tmdb', tmdb_id=7, overview='Text', title='Scraped',
               actress='Somebody', release_date='2020-01-01', duration=90 WHERE media_root='/a';
             UPDATE movies SET scraper_raw='{raw}' WHERE id IN (1, 4);
             UPDATE movies SET title='Mine', release_date='2021-01-01', duration=91 WHERE id=4;"
        ),
    );
    let moves = [1, 2, 4].map(|id| {
        let path = |folder: &str| format!("/a/{folder}/{id}.mkv");
        change(id, &path("x"), &path("y"), true)
    });
    lease.run(&service, NAME, args(moves.to_vec()));
    let sql = "SELECT title, actress, release_date, duration, overview, tmdb_id, scraper_raw \
               FROM movies WHERE media_root='/a' ORDER BY id";
    assert_eq!(
        rows(&service, sql),
        [
            // The source has a list of names, which is not what the column has.
            json!([null, "Somebody", null, null, null, null, null]),
            // Nobody knows what the source has supplied.
            json!(["Scraped", "Somebody", "2020-01-01", 90, null, null, null]),
            json!(["Mine", "Somebody", "2021-01-01", 91, null, null, null]),
        ]
    );
}

/// The ids by path.
fn paths(service: &Service) -> Vec<Json> {
    rows(service, "SELECT path, id FROM movies ORDER BY path")
}

#[test]
fn diff_111_files_may_swap_and_shift_their_names() {
    let scratch = Scratch::new("shift");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root) VALUES
           (4, '/a/s/1.mkv', '1', '/a'), (5, '/a/s/2.mkv', '2', '/a'), (6, '/a/s/3.mkv', '3', '/a')",
    );
    let before = history(&service);
    let moves = json!([
        change(1, "/a/x/1.mkv", "/a/x/2.mkv", false),
        change(2, "/a/x/2.mkv", "/a/x/1.mkv", false),
        change(4, "/a/s/1.mkv", "/a/s/2.mkv", false),
        change(5, "/a/s/2.mkv", "/a/s/3.mkv", false),
        change(6, "/a/s/3.mkv", "/a/s/4.mkv", false),
    ]);
    let done = lease.run(&service, NAME, args(moves.clone()));
    assert_eq!(done, json!({ "moved": 5, "skipped": [] }));
    let after = [
        json!(["/a/s/2.mkv", 4]),
        json!(["/a/s/3.mkv", 5]),
        json!(["/a/s/4.mkv", 6]),
        json!(["/a/x/1.mkv", 2]),
        json!(["/a/x/2.mkv", 1]),
        json!(["/b/1.mkv", 3]),
    ];
    assert_eq!(paths(&service), after);
    // Not shifted once more.
    let again = lease.run(&service, NAME, args(moves));
    assert_eq!(again["moved"], 0);
    assert_eq!(paths(&service), after);
    assert_eq!(history(&service), before);
}

#[test]
fn diff_111_a_row_that_only_scans_have_written_makes_room() {
    let scratch = Scratch::new("room");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        r#"INSERT INTO movies (id, path, code, media_root, clean_title, title, release_date,
             cover_local, "cast", crew, updated_at, local_metadata)
           VALUES (4, '/a/y/1.mkv', '1', '/a', 'One', 'From NFO', '', '/a/y/poster.jpg', '[]', '[]',
             datetime('now'), '{"nfo":{"title":"From NFO"}}')"#,
    );
    let before = history(&service);
    let moves = json!([change(1, "/a/x/1.mkv", "/a/y/1.mkv", false)]);
    let done = lease.run(&service, NAME, args(moves));
    assert_eq!(done, json!({ "moved": 1, "skipped": [] }));
    let after = [
        json!(["/a/x/2.mkv", 2]),
        json!(["/a/y/1.mkv", 1]),
        json!(["/b/1.mkv", 3]),
    ];
    assert_eq!(paths(&service), after);
    assert_eq!(history(&service), before);
}

#[test]
fn diff_111_a_row_with_anything_else_stays_and_so_does_the_mover() {
    let scratch = Scratch::new("stays");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root, clean_title) VALUES
           (4, '/a/y/1.mkv', '1', '/a', 'One')",
    );
    let clean = everything(&service);
    let moves = json!([change(1, "/a/x/1.mkv", "/a/y/1.mkv", false)]);
    for has in [
        "UPDATE movies SET scraper_source='tmdb' WHERE id=4",
        "UPDATE movies SET tmdb_id=5 WHERE id=4",
        "UPDATE movies SET title='Mine' WHERE id=4",
        "UPDATE movies SET actress='Somebody' WHERE id=4",
        "UPDATE movies SET release_date='2020-01-01' WHERE id=4",
        "UPDATE movies SET duration=90 WHERE id=4",
        "UPDATE movies SET cover_local='0123456789abcdef' WHERE id=4",
        "UPDATE movies SET cover_remote='https://img/2.jpg' WHERE id=4",
        "UPDATE movies SET fanart_local='0123456789abcdef' WHERE id=4",
        "INSERT INTO tags (movie_id, tag) VALUES (4, 'favorite')",
        "INSERT INTO user_data (user_id, item_id, playback_position_ticks) VALUES ('web', '4', 1)",
        "INSERT INTO categories (name, movie_ids) VALUES ('other', '[4]')",
    ] {
        seed(&service, has);
        let before = everything(&service);
        let done = lease.run(&service, NAME, args(moves.clone()));
        let expected = json!({ "moved": 0, "skipped": [skipped(1, "in_use")] });
        assert_eq!(done, expected, "{has}");
        assert_eq!(everything(&service), before, "{has}");
        seed(
            &service,
            "UPDATE movies SET scraper_source=NULL, tmdb_id=NULL, title=NULL, actress=NULL,
               release_date=NULL, duration=NULL, cover_local=NULL, cover_remote=NULL,
               fanart_local=NULL WHERE id=4;
             DELETE FROM tags WHERE movie_id=4;
             DELETE FROM user_data WHERE item_id='4';
             DELETE FROM categories WHERE name='other';",
        );
        assert_eq!(everything(&service), clean, "{has}");
    }

    // When both have nothing to lose, the one whose file is there keeps its id.
    seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root) VALUES (5, '/a/x/5.mkv', '5', '/a')",
    );
    let moves = json!([change(5, "/a/x/5.mkv", "/a/y/1.mkv", false)]);
    let done = lease.run(&service, NAME, args(moves));
    assert_eq!(
        done,
        json!({ "moved": 0, "skipped": [skipped(5, "in_use")] })
    );
}

#[test]
fn diff_111_a_taken_target_stops_everything_behind_it() {
    let scratch = Scratch::new("taken");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root) VALUES
           (4, '/a/s/1.mkv', '1', '/a'), (5, '/a/s/2.mkv', '2', '/a'), (6, '/a/s/3.mkv', '3', '/a/'),
           (7, '/a/s/7.mkv', '7', '/a');
         INSERT INTO tags (movie_id, tag) VALUES (5, 'favorite'), (7, 'favorite');",
    );
    let (before, users) = (paths(&service), history(&service));
    let moves = json!([
        change(1, "/a/x/1.mkv", "/a/x/2.mkv", true),
        change(4, "/a/s/1.mkv", "/a/s/2.mkv", true),
        // The same folder, stored as another library.
        change(5, "/a/s/2.mkv", "/a/s/3.mkv", true),
        change(7, "/a/s/7.mkv", "/a/s/1.mkv", true),
    ]);
    let done = lease.run(&service, NAME, args(moves));
    assert_eq!(done["moved"], 1);
    let mut reasons = done["skipped"].as_array().unwrap().clone();
    reasons.sort_by_key(|skipped| skipped["id"].as_i64());
    let expected = [
        skipped(1, "in_use"),
        skipped(4, "in_use"),
        skipped(5, "taken"),
    ];
    assert_eq!(reasons, expected);
    // The row of 4 could not move, but nobody will miss it.
    let mut after = before;
    after.retain(|row| row[1] != 4 && row[1] != 7);
    after.insert(0, json!(["/a/s/1.mkv", 7]));
    assert_eq!(paths(&service), after);
    assert_eq!(history(&service), users);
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
            change(2, "/a/x/2.mkv", "/a/ok.mkv", false),
            change(1, "/a/x/1.mkv", to, false),
        ]);
        assert_eq!(rejected(args(moves)), ErrorCode::ScopeMismatch, "{to}");
    }
    let other = json!({ "media_root": "/b", "moves": [] });
    assert_eq!(rejected(other), ErrorCode::ScopeMismatch);
    let many = vec![change(1, "/a/x/1.mkv", "/a/x/1.mkv", false); MAX_MOVES + 1];
    assert_eq!(rejected(args(many)), ErrorCode::InvalidArguments);

    // Another library's movie is not found under this one.
    let moves = json!([change(3, "/b/1.mkv", "/a/1.mkv", false)]);
    assert_eq!(
        lease.run(&service, NAME, args(moves)),
        json!({ "moved": 0, "skipped": [skipped(3, "changed")] })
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
