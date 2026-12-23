//! DIFF-121 after `admin.restore`: the archive is not of the database it is next to.

mod support;

use std::fs;

use mt_store::removed;
use serde_json::{json, Value as Json};
use storaged::{Service, StoragedError, Writer};
use support::removed::{
    categories, everything, files, listed, removal, remove, restoration, restore, started, REMOVE,
    RESTORE,
};
use support::{acquire, rows, run, seed, Scratch};

#[test]
fn a_movie_whose_id_is_taken_comes_back_under_a_new_one() {
    let scratch = Scratch::new("taken-id");
    let (service, lease) = started(&scratch);
    let movie = remove(&scratch, &service, &lease, 1);
    // As after `admin.restore` of a backup in which the id is another movie's.
    seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root) VALUES (1, '/b/new.mkv', 'n', '/b');
         DELETE FROM user_data WHERE item_id='1'; DELETE FROM tags WHERE movie_id=1;
         INSERT INTO user_data (user_id, item_id, playback_position_ticks) VALUES ('web', '1', 5);
         INSERT INTO tags (movie_id, tag) VALUES (1, 'watched');",
    );
    assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
    let id = &rows(&service, "SELECT id FROM movies WHERE path='/a/x/1.mkv'")[0][0];
    assert_ne!(id, &json!(1));
    let progress = "SELECT item_id, playback_position_ticks FROM user_data \
                    WHERE user_id='web' AND item_id!='3' ORDER BY playback_position_ticks";
    assert_eq!(
        rows(&service, progress),
        [json!(["1", 5]), json!([id.to_string(), 700])]
    );
    let tags = "SELECT movie_id, tag FROM tags WHERE movie_id!=3 ORDER BY movie_id, tag";
    assert_eq!(
        rows(&service, tags),
        [
            json!([1, "watched"]),
            json!([id, "favorite"]),
            json!([id, "watched"])
        ]
    );
    // The old id stays in the category, where it means the other movie now.
    let members = format!("[3, 1, {id}]");
    assert_eq!(
        rows(
            &service,
            "SELECT movie_ids FROM categories WHERE name='mine'"
        ),
        [json!([members])]
    );
}

/// Replaces the database as the restore of a core backup does; `removed` stays.
fn replace_database(service: &Service, scratch: &Scratch, sql: &str) {
    let candidate = Writer::open(scratch.join("candidate.db"), scratch.path()).unwrap();
    let filled = candidate.inspect(|conn| conn.execute_batch(sql).map_err(StoragedError::sqlite));
    filled.unwrap();
    drop(candidate);
    run(service, "admin.restore", json!({ "src": "candidate.db" }));
    fs::remove_file(scratch.join("candidate.db")).unwrap();
}

#[test]
fn an_older_database_gets_what_it_lacks_and_keeps_what_it_has() {
    let scratch = Scratch::new("older");
    let (service, lease) = started(&scratch);
    // This one leaves a note of the restore in the database it goes away with.
    let movie = remove(&scratch, &service, &lease, 1);
    assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
    let newest = everything(&service);
    let older = |progress: &str| {
        format!(
            "INSERT INTO movies (id, path, code, media_root, title, clean_title) VALUES
               (1, '/a/x/1.mkv', 'old', '/a', 'Old', 'Old'), (3, '/b/1.mkv', '1', '/b', 'O', 'O');
             {progress}"
        )
    };
    for id in [1, 2] {
        remove(&scratch, &service, &lease, id);
    }
    let [two, one] = <[_; 2]>::try_from(listed(&scratch)).unwrap();

    // The movie is in this database, with progress of its own.
    let progress = "INSERT INTO user_data (user_id, item_id, playback_position_ticks) \
                    VALUES ('web', '1', 1);";
    replace_database(&service, &scratch, &older(progress));
    let lease = acquire(&service, "/a", "scan@2");
    let before = everything(&service);
    for path in ["/a/x/1.mkv", "/a/x/copy.mkv"] {
        assert!(!restore(&service, &lease, &one, path), "{path}");
    }
    assert_eq!(everything(&service), before);
    assert_eq!(listed(&scratch).len(), 2, "nothing is given up");

    // It is there without any. A copy still has to stay a movie of its own.
    replace_database(&service, &scratch, &older(""));
    let lease = acquire(&service, "/a", "scan@3");
    assert!(!restore(&service, &lease, &one, "/a/x/copy.mkv"));
    assert!(restore(&service, &lease, &one, "/a/x/1.mkv"));
    assert!(restore(&service, &lease, &two, "/a/x/2.mkv"));
    let restored = everything(&service);
    assert_eq!(restored[0][..2], newest[0][..2]);
    assert_eq!(restored[1][..2], newest[1][..2]);
    let tags = "SELECT movie_id, tag, created_at FROM tags ORDER BY created_at";
    assert_eq!(
        rows(&service, tags),
        [
            json!([1, "favorite", "2026-01-01"]),
            json!([1, "watched", "2026-01-03"])
        ]
    );
    // This database never had the category.
    assert_eq!(categories(&service), [json!(["mine", "[1]"])]);
    assert!(listed(&scratch).is_empty());
}

/// The backup was made while the disk was away.
#[test]
fn a_backup_without_a_movie_that_has_come_back_since_gets_it_again() {
    let scratch = Scratch::new("while-away");
    let (service, lease) = started(&scratch);
    let movie = remove(&scratch, &service, &lease, 1);
    run(
        &service,
        "admin.snapshot",
        json!({ "dest": "backups/away.db" }),
    );
    assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
    let newest = everything(&service);
    for _ in 0..2 {
        run(
            &service,
            "admin.restore",
            json!({ "src": "backups/away.db" }),
        );
        let lease = acquire(&service, "/a", "scan@2");
        assert_eq!(listed(&scratch), std::slice::from_ref(&movie));
        assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
        assert_eq!(everything(&service), newest);
        assert!(listed(&scratch).is_empty());
        assert!(!restore(&service, &lease, &movie, "/a/x/copy.mkv"));
    }
}

#[test]
fn what_another_movie_left_under_the_id_is_not_taken_over() {
    let scratch = Scratch::new("orphans");
    let (service, lease) = started(&scratch);
    let one = remove(&scratch, &service, &lease, 1);
    let two = remove(&scratch, &service, &lease, 2);
    replace_database(
        &service,
        &scratch,
        "INSERT INTO user_data (user_id, item_id, playback_position_ticks, played)
           VALUES ('web', '1', 5, 1), ('guest', '1', 6, 0), ('web', '2', 7, 1);
         PRAGMA foreign_keys=OFF;
         INSERT INTO tags (movie_id, tag) VALUES (1, 'favorite'), (2, 'favorite');
         INSERT INTO categories (name, movie_ids, created_at) VALUES
           ('theirs', '[2, 1]', '2020-01-01'), ('mine', '[\"1\", 8]', '2020-01-01');",
    );
    let lease = acquire(&service, "/a", "scan@2");
    assert!(restore(&service, &lease, &one, "/a/x/1.mkv"));
    assert!(restore(&service, &lease, &two, "/a/x/2.mkv"));
    let progress =
        "SELECT user_id, item_id, playback_position_ticks FROM user_data ORDER BY user_id";
    assert_eq!(
        rows(&service, progress),
        [json!(["kid", "1", 800]), json!(["web", "1", 700])]
    );
    let tags = "SELECT movie_id, tag, created_at FROM tags ORDER BY created_at";
    assert_eq!(
        rows(&service, tags),
        [
            json!([1, "favorite", "2026-01-01"]),
            json!([1, "watched", "2026-01-03"])
        ]
    );
    assert_eq!(
        categories(&service),
        [json!(["theirs", "[]"]), json!(["mine", "[\"1\", 8]"])]
    );
}

#[test]
fn another_database_is_matched_by_category_name() {
    let scratch = Scratch::new("names");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "UPDATE categories SET movie_ids='[1]' WHERE name='none';
         INSERT INTO movies (id, path, code, media_root) VALUES (6, '/a/x/6.mkv', '', '/a');
         UPDATE categories SET movie_ids='[1, 6]' WHERE name='mine';",
    );
    let args = removal(&[(1, "/a/x/1.mkv"), (6, "/a/x/6.mkv")]);
    lease.run(&service, REMOVE, args);
    let movies = listed(&scratch);
    replace_database(
        &service,
        &scratch,
        "INSERT INTO movies (id, path, code, media_root) VALUES
           (1, '/b/1.mkv', '', '/b'), (6, '/b/6.mkv', '', '/b');
         INSERT INTO tags (id, movie_id, tag) VALUES (1, 6, 'watched');
         INSERT INTO categories (id, name, movie_ids, created_at) VALUES
           (1, 'theirs', '[1, 6]', '2020-01-01'), (9, 'none', '[6]', '2020-01-01');",
    );
    let lease = acquire(&service, "/a", "scan@2");
    let all = movies.iter().map(|movie| (movie, movie.path.as_str()));
    lease.run(&service, RESTORE, restoration(all));
    let ids = rows(
        &service,
        "SELECT code, id FROM movies WHERE media_root='/a' ORDER BY code",
    );
    let [six, one] = [&ids[0][1], &ids[1][1]];
    // The missing category is made once for both.
    assert_eq!(
        categories(&service),
        [
            json!(["theirs", "[1, 6]"]),
            json!(["none", format!("[6, {one}]")]),
            json!(["mine", format!("[{one}, {six}]")]),
        ]
    );
    let tags = "SELECT movie_id, tag FROM tags ORDER BY movie_id, tag";
    assert_eq!(
        rows(&service, tags),
        [
            json!([6, "watched"]),
            json!([one, "favorite"]),
            json!([one, "watched"])
        ]
    );
}

/// The archive outlives updates and rollbacks, so its rows may have other columns.
#[test]
fn columns_of_another_release_are_filled_in_or_left_out() {
    let scratch = Scratch::new("columns");
    let (service, lease) = started(&scratch);
    remove(&scratch, &service, &lease, 1);
    let file = files(&scratch).remove(0);
    let content = fs::read_to_string(&file).unwrap();
    let mut movie: Json = serde_json::from_str(content.split_once(' ').unwrap().1).unwrap();
    for (table, missing) in [
        ("movie", "crew"),
        ("user_data", "play_count"),
        ("tags", "id"),
    ] {
        let rows = match &mut movie[table] {
            Json::Array(rows) => rows.iter_mut().collect(),
            row => vec![row],
        };
        for row in rows {
            let row = row.as_object_mut().unwrap();
            assert!(row.shift_remove(missing).is_some());
            row.insert("of a \"later\" release".to_owned(), json!([1]));
        }
    }
    movie["movie"]["tagline"] = json!("kept");
    fs::write(&file, removed::sealed(&movie.to_string())).unwrap();
    let movie = listed(&scratch).remove(0);
    assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
    let row = "SELECT id, title, tagline, crew FROM movies WHERE media_root='/a' AND id=1";
    assert_eq!(rows(&service, row), [json!([1, "One", "kept", "[]"])]);
    let progress = "SELECT playback_position_ticks, play_count FROM user_data \
                    WHERE item_id='1' ORDER BY user_id";
    assert_eq!(rows(&service, progress), [json!([800, 0]), json!([700, 0])]);
    assert_eq!(
        rows(&service, "SELECT tag FROM tags WHERE movie_id=1").len(),
        2
    );
}

/// A full backup brings its own files, and a core backup a database the files may not fit.
#[test]
fn the_archive_is_checked_again_after_a_restore() {
    let scratch = Scratch::new("checked");
    let (service, lease) = started(&scratch);
    let before = everything(&service);
    run(
        &service,
        "admin.snapshot",
        json!({ "dest": "backups/full.db" }),
    );
    remove(&scratch, &service, &lease, 1);
    run(
        &service,
        "admin.restore",
        json!({ "src": "backups/full.db" }),
    );
    assert_eq!(listed(&scratch).len(), 1);
    run(&service, "catalog.categories.delete", json!({ "id": 99 }));
    assert!(listed(&scratch).is_empty(), "the movie is in the database");
    assert_eq!(everything(&service), before);
}
