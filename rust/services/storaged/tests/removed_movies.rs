//! DIFF-121: a movie whose file comes back is the movie it was.

mod support;

use std::fs;
use std::path::Path;

use mt_store::removed::{self, RemovedMovie};
use serde_json::{json, Value as Json};
use storaged::{ErrorCode, Service, ServiceConfig, Writer};
use support::removed::{
    categories, everything, files, listed, removal, remove, restoration, restore, started, REMOVE,
    RESTORE,
};
use support::{acquire, rows, run, seed, service, Scratch};

const DAY_MS: u64 = 24 * 3600 * 1000;

/// Every column gets a value of every kind, so that one that is lost or changed shows up.
#[test]
fn a_restored_movie_is_the_same_in_every_column() {
    let scratch = Scratch::new("same");
    let (service, lease) = started(&scratch);
    let values = [
        "NULL",
        "-9223372036854775808",
        "9007199254740993",
        "8.1",
        "1e300",
        "9e999",
        "3.0",
        "''",
        "'标题 \"引号\"\n第二行\\ {\"real\": \"1\"}'",
        "x'00ff'",
        "'007'",
    ];
    let columns = rows(&service, "SELECT name FROM pragma_table_info('movies')");
    let mut sql = String::new();
    for (shift, _) in values.iter().enumerate() {
        let id = 100 + shift;
        sql += &format!("INSERT INTO movies (id, path, code, media_root) VALUES ({id}, '/a/{id}.mkv', '', '/a');");
        let changes = columns.iter().enumerate().filter_map(|(index, row)| {
            let name = row[0].as_str().unwrap();
            let value = values[(index + shift) % values.len()];
            let is_free = !["id", "path", "code", "media_root"].contains(&name);
            is_free.then(|| format!("\"{name}\"={value}"))
        });
        let changes: Vec<_> = changes.collect();
        sql += &format!("UPDATE movies SET {} WHERE id={id};", changes.join(", "));
    }
    seed(&service, &sql);
    let types: Vec<_> = columns
        .iter()
        .map(|row| format!("typeof(\"{}\")", row[0].as_str().unwrap()))
        .collect();
    let types = format!("SELECT {} FROM movies ORDER BY id", types.join(", "));
    let before = (everything(&service), rows(&service, &types));

    let paths: Vec<_> = (0..values.len())
        .map(|n| (100 + n as i64, format!("/a/{}.mkv", 100 + n)))
        .collect();
    let mut movies: Vec<_> = paths
        .iter()
        .map(|(id, path)| (*id, path.as_str()))
        .collect();
    movies.extend([(1, "/a/x/1.mkv"), (2, "/a/x/2.mkv")]);
    lease.run(&service, REMOVE, removal(&movies));
    assert_eq!(rows(&service, "SELECT id FROM movies"), [json!([3])]);
    assert_eq!(rows(&service, "SELECT movie_id FROM tags"), [json!([3])]);

    let found = listed(&scratch);
    assert_eq!(found.len(), movies.len());
    let one = found.iter().find(|movie| movie.id == 1).unwrap();
    assert_eq!(one.path, "/a/x/1.mkv");
    let file = one.file.unwrap();
    assert_eq!((file.size, file.mtime_ns, file.inode), (1001, -5, u64::MAX));
    let all = found.iter().map(|movie| (movie, movie.path.as_str()));
    lease.run(&service, RESTORE, restoration(all));
    assert_eq!((everything(&service), rows(&service, &types)), before);
    assert!(listed(&scratch).is_empty());
}

#[test]
fn categories_get_their_movie_back_unless_the_user_deleted_them() {
    let scratch = Scratch::new("categories");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "INSERT INTO categories (name, movie_ids) VALUES ('gone', '[1]'), ('last', '[]')",
    );
    let movie = remove(&scratch, &service, &lease, 1);
    // An edit saves the movies the user sees.
    seed(
        &service,
        "UPDATE categories SET name='renamed', movie_ids='[3, 7]' WHERE name='mine';
         DELETE FROM categories WHERE name='gone';",
    );
    assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
    let expected = [
        json!(["renamed", "[3, 7, 1]"]),
        json!(["none", "[3]"]),
        json!(["broken", "x"]),
        json!(["last", "[]"]),
    ];
    assert_eq!(categories(&service), expected);
}

/// As `scan.move_movies` does for a movie that was not removed in between.
#[test]
fn a_movie_that_comes_back_elsewhere_loses_only_what_the_old_name_said() {
    let scratch = Scratch::new("renamed");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "UPDATE movies SET cover_local='/a/x/poster.jpg', fanart_local='0123456789abcdef', \
         scraper_source='tmdb', overview='Text' WHERE id IN (1, 2)",
    );
    let one = remove(&scratch, &service, &lease, 1);
    let two = remove(&scratch, &service, &lease, 2);
    let mut args = restoration([(&one, "/a/y/1.mkv"), (&two, "/a/x/2.mkv")]);
    args["movies"][1]["forget_scraped"] = json!(true);
    lease.run(&service, RESTORE, args);
    let sql = "SELECT id, path, title, tmdb_id, overview, cover_local, fanart_local \
               FROM movies WHERE media_root='/a' ORDER BY id";
    let (cover, backdrop) = ("/a/x/poster.jpg", "0123456789abcdef");
    assert_eq!(
        rows(&service, sql),
        [
            json!([1, "/a/y/1.mkv", "One", 11, "Text", null, backdrop]),
            json!([2, "/a/x/2.mkv", null, null, null, cover, backdrop]),
        ]
    );
    let progress = "SELECT COUNT(*) FROM user_data WHERE item_id='1'";
    assert_eq!(rows(&service, progress), [json!([2])]);
}

#[test]
fn a_row_at_the_path_gives_way_unless_it_has_user_data() {
    let scratch = Scratch::new("taken-path");
    let (service, lease) = started(&scratch);
    let before = everything(&service);
    let movie = remove(&scratch, &service, &lease, 1);
    seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root) VALUES (9, '/a/x/1.mkv', 'n', '/a');
         INSERT INTO tags (movie_id, tag) VALUES (9, 'favorite');",
    );
    let taken = everything(&service);
    assert!(!restore(&service, &lease, &movie, "/a/x/1.mkv"));
    assert_eq!(everything(&service), taken);
    assert_eq!(
        listed(&scratch),
        std::slice::from_ref(&movie),
        "it stays in the archive"
    );

    seed(&service, "DELETE FROM tags WHERE movie_id=9");
    assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
    assert_eq!(everything(&service), before);
}

/// The database is from before the removal, and the movie has another file since.
#[test]
fn a_movie_that_is_still_there_does_not_come_back_twice() {
    let scratch = Scratch::new("twice");
    let (service, lease) = started(&scratch);
    let movie = remove(&scratch, &service, &lease, 1);
    seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root) VALUES (1, '/a/new/1.mkv', '', '/a')",
    );
    assert!(!restore(&service, &lease, &movie, "/a/x/1.mkv"));
    // Now it is another movie with the same id.
    seed(
        &service,
        "UPDATE user_data SET playback_position_ticks=5 WHERE item_id='1'",
    );
    assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
}

#[test]
fn a_restore_stays_inside_its_library() {
    let scratch = Scratch::new("inside");
    let (service, lease) = started(&scratch);
    let movie = remove(&scratch, &service, &lease, 1);
    let after = everything(&service);
    let rejected = |args: Json| {
        service
            .dispatch(RESTORE, &lease.request(args))
            .unwrap_err()
            .code
    };
    for path in ["/b/2.mkv", "/ab/1.mkv", "/a/", "/a/../b/2.mkv", ""] {
        let args = restoration([(&movie, path)]);
        assert_eq!(rejected(args), ErrorCode::ScopeMismatch, "{path}");
    }
    let many = vec![(&movie, "/a/x/1.mkv"); storage_api::MAX_UPSERT_ITEMS + 1];
    assert_eq!(rejected(restoration(many)), ErrorCode::InvalidArguments);

    // `/b` cannot take what was removed from `/a`, and names lead nowhere else.
    let other = acquire(&service, "/b", "scan@1");
    let mut args = restoration([(&movie, "/b/2.mkv")]);
    args["media_root"] = json!("/b");
    assert_eq!(
        other.run(&service, RESTORE, args),
        json!({ "restored": [] })
    );
    let folder = removed::library_folder("/a");
    let folder = folder.strip_prefix("removed/").unwrap();
    for entry in [
        "",
        "/",
        "1",
        "/1",
        "../1",
        "0-0/1",
        &format!("../{folder}/{}", movie.entry),
        &format!("+{}", movie.entry),
    ] {
        let wrong = RemovedMovie {
            entry: entry.to_owned(),
            ..movie.clone()
        };
        assert!(!restore(&service, &lease, &wrong, "/a/x/1.mkv"), "{entry}");
    }
    assert_eq!(everything(&service), after);

    // One movie comes back once, and a path takes one movie.
    let second = remove(&scratch, &service, &lease, 2);
    let args = restoration([
        (&movie, "/a/x/1.mkv"),
        (&movie, "/a/x/3.mkv"),
        (&second, "/a/x/1.mkv"),
    ]);
    let done = lease.run(&service, RESTORE, args);
    assert_eq!(done, json!({ "restored": [movie.entry] }));
    assert_eq!(listed(&scratch), [second]);
}

#[test]
fn nothing_is_removed_when_it_cannot_be_saved() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new("unsaved");
    let (service, lease) = started(&scratch);
    let before = everything(&service);
    let refused = || {
        let args = removal(&[(1, "/a/x/1.mkv"), (2, "/a/x/2.mkv")]);
        let error = service.dispatch(REMOVE, &lease.request(args)).unwrap_err();
        assert_eq!(error.code, ErrorCode::ArchiveFailed);
        assert_eq!(everything(&service), before);
        error.message
    };
    let folder = scratch.join("removed");
    fs::write(&folder, "").unwrap();
    assert!(refused().contains("removed 文件夹"));
    fs::remove_file(&folder).unwrap();

    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    assert!(refused().ends_with("没有写入权限"));
    // The rest of the library still works.
    run(
        &service,
        "catalog.tags.add",
        json!({ "movie_id": 2, "tag": "x" }),
    );
    seed(&service, "DELETE FROM tags WHERE tag='x'");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    remove(&scratch, &service, &lease, 1);
}

#[test]
fn what_users_delete_is_not_kept() {
    let scratch = Scratch::new("deleted");
    let (service, lease) = started(&scratch);
    run(&service, "catalog.movie.delete", json!({ "movie_id": 1 }));
    let folder = json!({ "media_root": "/a", "folder_levels": "x" });
    lease.run(&service, "catalog.folder.delete", folder);
    assert!(!scratch.join("removed").exists());
}

fn reopened(directory: &Path) -> Service {
    let writer = Writer::open(directory.join("browser.db"), directory).unwrap();
    Service::new(writer, ServiceConfig::default()).unwrap()
}

/// `browser.db` as of `database` and `removed` as of `archive`, as a crash leaves them.
fn crashed(label: &str, database: &Path, archive: &Path) -> Scratch {
    let scratch = Scratch::new(label);
    for name in ["browser.db", "browser.db-wal"] {
        fs::copy(database.join(name), scratch.join(name)).unwrap();
    }
    let folder = removed::library_folder("/a");
    fs::create_dir_all(scratch.join(&folder)).unwrap();
    for file in fs::read_dir(archive.join(&folder)).into_iter().flatten() {
        let file = file.unwrap();
        let to = scratch.join(&folder).join(file.file_name());
        fs::copy(file.path(), to).unwrap();
    }
    scratch
}

/// The movies were saved, then the process died before the commit.
#[test]
fn a_removal_that_was_not_committed_leaves_nothing_to_restore() {
    let scratch = Scratch::new("uncommitted");
    let (service, lease) = started(&scratch);
    let before = everything(&service);
    let database = crashed("uncommitted-db", scratch.path(), scratch.path());
    let movie = remove(&scratch, &service, &lease, 1);

    let crash = crashed("uncommitted-crash", database.path(), scratch.path());
    let folder = files(&crash)[0].parent().unwrap().to_owned();
    fs::write(folder.join(".mt-1-2.tmp"), "half a li").unwrap();
    let service = reopened(crash.path());
    let lease = acquire(&service, "/a", "scan@2");
    // A copy of the file has the same fingerprint, and nothing else tells the scan.
    assert!(!restore(&service, &lease, &movie, "/a/x/copy.mkv"));
    assert_eq!(everything(&service), before);
    assert_eq!(fs::read_dir(folder).unwrap().count(), 0);

    // Another removal of the same movie is a new entry.
    let again = remove(&crash, &service, &lease, 1);
    assert_eq!(listed(&crash), std::slice::from_ref(&again));
    assert!(restore(&service, &lease, &again, "/a/x/1.mkv"));
    assert_eq!(everything(&service), before);

    // What went to an heir was not saved, but the movie is as unchanged as before.
    let database = crashed("inherited-db", crash.path(), crash.path());
    let mut args = removal(&[(1, "/a/x/1.mkv")]);
    args["movies"][0]["heir"] = json!("/a/x/2.mkv");
    lease.run(&service, REMOVE, args);
    let movie = listed(&crash).remove(0);
    let crash = crashed("inherited-crash", database.path(), crash.path());
    let service = reopened(crash.path());
    let lease = acquire(&service, "/a", "scan@3");
    assert!(!restore(&service, &lease, &movie, "/a/x/copy.mkv"));
    assert_eq!((everything(&service), listed(&crash)), (before, vec![]));
}

/// The files still have the movies, which is only good for another database.
#[test]
fn a_restore_that_was_committed_is_not_repeated() {
    let scratch = Scratch::new("restored");
    let (service, lease) = started(&scratch);
    let one = remove(&scratch, &service, &lease, 1);
    let two = remove(&scratch, &service, &lease, 2);
    // The id of the first is another movie's, so its row does not look like the saved one.
    seed(
        &service,
        "INSERT INTO movies (id, path, code, media_root) VALUES (1, '/b/2.mkv', '', '/b')",
    );
    let done = lease.run(
        &service,
        RESTORE,
        restoration([(&one, "/a/x/1.mkv"), (&two, "/a/y/2.mkv")]),
    );
    assert_eq!(done, json!({ "restored": [one.entry, two.entry] }));
    let after = everything(&service);

    assert!(listed(&scratch).is_empty());

    // After a start the files are compared with the database.
    drop(service);
    let service = reopened(scratch.path());
    // The user removes the movie before the next scan, so its row is no longer a sign.
    run(&service, "catalog.movie.delete", json!({ "movie_id": 2 }));
    assert_eq!((listed(&scratch).len(), files(&scratch).len()), (0, 2));
    let lease = acquire(&service, "/a", "scan@2");
    assert!(!restore(&service, &lease, &one, "/a/z/1.mkv"));
    assert!(!restore(&service, &lease, &two, "/a/y/2.mkv"));
    let progress = "SELECT * FROM user_data ORDER BY item_id, user_id";
    assert_eq!(rows(&service, progress), after[1]);

    // Only the last state of a movie is kept once it is removed again, whatever its id.
    let id = "SELECT id FROM movies WHERE path='/a/x/1.mkv'";
    let id = rows(&service, id)[0][0].as_i64().unwrap();
    assert_ne!(id, 1);
    lease.run(&service, REMOVE, removal(&[(id, "/a/x/1.mkv")]));
    assert_eq!((listed(&scratch).len(), files(&scratch).len()), (1, 2));
    assert_eq!(listed(&scratch)[0].id, id);
    let batch = |movie: &RemovedMovie| movie.entry.split('/').next().unwrap().to_owned();
    let names = files(&scratch);
    let names: Vec<_> = names.iter().map(|file| file.file_stem().unwrap()).collect();
    assert!(!names.contains(&batch(&one).as_ref()) && names.contains(&batch(&two).as_ref()));
}

/// The other way round: until the commit the files still have the movies.
#[test]
fn a_restore_that_was_not_committed_can_be_repeated() {
    let scratch = Scratch::new("repeat");
    let (service, lease) = started(&scratch);
    let before = everything(&service);
    let movie = remove(&scratch, &service, &lease, 1);
    let removed_state = crashed("repeat-state", scratch.path(), scratch.path());
    let service = reopened(removed_state.path());
    let lease = acquire(&service, "/a", "scan@2");
    let failing = json!({ "media_root": "/a", "movies": [
        { "entry": movie.entry, "path": "/a/x/1.mkv", "forget_scraped": false },
        { "entry": movie.entry, "path": "/b/x/1.mkv", "forget_scraped": false },
    ]});
    let error = service
        .dispatch(RESTORE, &lease.request(failing))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ScopeMismatch);
    assert_eq!(listed(&removed_state), std::slice::from_ref(&movie));
    assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
    assert_eq!(everything(&service), before);
}

#[test]
fn a_damaged_movie_does_not_affect_the_others() {
    let scratch = Scratch::new("damaged");
    let (service, lease) = started(&scratch);
    let args = removal(&[(1, "/a/x/1.mkv"), (2, "/a/x/2.mkv")]);
    lease.run(&service, REMOVE, args);
    let [two, one] = <[RemovedMovie; 2]>::try_from({
        let mut found = listed(&scratch);
        found.sort_by_key(|movie| std::cmp::Reverse(movie.id));
        found
    })
    .unwrap();
    let file = files(&scratch).remove(0);
    let content = fs::read_to_string(&file).unwrap();
    // Still valid JSON.
    fs::write(&file, content.replacen("\"One\"", "\"Own\"", 1)).unwrap();
    assert_eq!(listed(&scratch), std::slice::from_ref(&two));
    drop(service);
    let service = reopened(scratch.path());
    let lease = acquire(&service, "/a", "scan@2");
    assert!(!restore(&service, &lease, &one, "/a/x/1.mkv"));
    assert!(restore(&service, &lease, &two, "/a/x/2.mkv"));
    assert!(listed(&scratch).is_empty());
    fs::remove_file(&file).unwrap();

    for content in [
        "",
        "\n",
        "x",
        "0123456789abcdef",
        "0123456789abcdef {}\n",
        "é123456789abcdef {}\n",
    ] {
        fs::write(&file, content).unwrap();
        assert!(listed(&scratch).is_empty());
        remove(&scratch, &service, &lease, 2);
        let movie = listed(&scratch).remove(0);
        assert!(restore(&service, &lease, &movie, "/a/x/2.mkv"));
    }
}

#[test]
fn movies_are_kept_for_180_days() {
    let scratch = Scratch::new("expired");
    let (service, lease) = started(&scratch);
    let mut movies = Vec::new();
    for (id, days) in [(1, 181), (2, 179)] {
        let movie = remove(&scratch, &service, &lease, id);
        let file = files(&scratch).pop().unwrap();
        let time = removed::now_ms() - days * DAY_MS;
        fs::rename(&file, file.with_file_name(format!("{time}-0.jsonl"))).unwrap();
        movies.push(RemovedMovie {
            entry: format!("{time}-0/{id}"),
            removed_at_ms: time,
            ..movie
        });
    }
    assert_eq!(listed(&scratch), [movies[1].clone()]);
    drop(service);
    let service = reopened(scratch.path());
    run(
        &service,
        "catalog.tags.add",
        json!({ "movie_id": 3, "tag": "x" }),
    );
    assert_eq!(files(&scratch).len(), 1);
    let lease = acquire(&service, "/a", "scan@2");
    assert!(restore(&service, &lease, &movies[1], "/a/x/2.mkv"));
}

/// A machine without a battery starts in 1970, and its clock is set later.
#[test]
fn movies_removed_before_the_clock_was_set_do_not_expire() {
    let scratch = Scratch::new("clock");
    let (service, lease) = started(&scratch);
    let movie = remove(&scratch, &service, &lease, 1);
    let file = files(&scratch).pop().unwrap();
    fs::rename(&file, file.with_file_name("60000-0.jsonl")).unwrap();
    // Removes what has expired.
    remove(&scratch, &service, &lease, 2);
    let old = listed(&scratch).remove(1);
    assert_eq!((old.id, old.removed_at_ms), (movie.id, 60_000));
    assert!(restore(&service, &lease, &old, "/a/x/1.mkv"));
}

/// Tags in alphabetical order, progress by user, and categories.
fn use_of(service: &Service, id: i64) -> Json {
    let tags = format!("SELECT tag FROM tags WHERE movie_id={id} ORDER BY tag");
    let progress = format!(
        "SELECT user_id, playback_position_ticks, play_count, last_played_date \
         FROM user_data WHERE item_id='{id}' ORDER BY user_id"
    );
    let categories = format!(
        "SELECT name FROM categories, json_each(movie_ids) AS member \
         WHERE json_valid(movie_ids) AND member.value={id} ORDER BY name"
    );
    json!([
        rows(service, &tags),
        rows(service, &progress),
        rows(service, &categories)
    ])
}

const PROGRESS_OF_1: [(&str, i64, i64, Option<&str>); 2] = [
    ("kid", 800, 0, None),
    ("web", 700, 2, Some("2026-01-02 03:04:05")),
];

/// The tags and categories of a removed movie are its heir's as well, and so is the progress
/// if that has none. It must not come back for another file then, but edits do.
#[test]
fn a_copy_that_stays_inherits_what_it_does_not_have() {
    let scratch = Scratch::new("heir");
    let (service, lease) = started(&scratch);
    let before = everything(&service);
    let mut args = removal(&[(1, "/a/x/1.mkv")]);
    args["movies"][0]["heir"] = json!("/a/x/2.mkv");
    let own = use_of(&service, 1);
    for has in [
        "SELECT 1",
        "INSERT INTO tags (movie_id, tag) VALUES (2, 'favorite')",
        "INSERT INTO user_data (user_id, item_id, playback_position_ticks) VALUES ('web', '2', 0)",
        "UPDATE categories SET movie_ids='[3, 2, 1]' WHERE name='mine'",
    ] {
        seed(&service, has);
        lease.run(&service, REMOVE, args.clone());
        let two = json!([[["favorite"], ["watched"]], PROGRESS_OF_1, [["mine"]]]);
        assert_eq!(use_of(&service, 2), two, "{has}");
        let one = listed(&scratch).remove(0);
        assert!(one.is_progress_given && one.is_in_use);
        assert!(restore(&service, &lease, &one, "/a/x/1.mkv"));
        assert_eq!(everything(&service)[0], before[0], "{has}");
        let one = json!([[["favorite"]], [], [["mine"]]]);
        assert_eq!(use_of(&service, 1), one, "{has}");
        assert_eq!(use_of(&service, 2), two, "{has}");
        reset(&service);
    }

    for has in [
        "INSERT INTO tags (movie_id, tag) VALUES (2, 'watched')",
        "INSERT INTO user_data (user_id, item_id, playback_position_ticks) VALUES ('web', '2', 5)",
    ] {
        seed(&service, has);
        let progress = use_of(&service, 2)[1].clone();
        lease.run(&service, REMOVE, args.clone());
        let two = use_of(&service, 2);
        assert_eq!((&two[1], &two[2]), (&progress, &json!([["mine"]])), "{has}");
        assert_eq!(two[0][0], json!(["favorite"]), "{has}");
        let one = listed(&scratch).remove(0);
        assert!(!one.is_progress_given && one.is_in_use);
        assert!(restore(&service, &lease, &one, "/a/x/1.mkv"));
        assert_eq!(use_of(&service, 1), own, "{has}");
        reset(&service);
    }
    assert_eq!(files(&scratch).len(), 1, "the last state is enough");
}

/// Movie 2 is new again, and movie 1 as it was.
fn reset(service: &Service) {
    let library =
        support::removed::LIBRARY.replace("INSERT INTO movies", "INSERT OR IGNORE INTO movies");
    let clear = "DELETE FROM user_data; DELETE FROM tags; DELETE FROM categories;";
    seed(service, &format!("{clear}{library}"));
}

/// The file of a removed movie has taken the place of another one, which goes for it.
#[test]
fn a_movie_that_comes_back_replaces_another_one() {
    let scratch = Scratch::new("replaces");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "INSERT INTO tags (movie_id, tag) VALUES (2, 'x');
         INSERT INTO user_data (user_id, item_id, playback_position_ticks) VALUES ('web', '2', 5);",
    );
    let (own, other) = (use_of(&service, 1), use_of(&service, 2));
    for is_same_movie in [false, true] {
        let one = remove(&scratch, &service, &lease, 1);
        let mut args = restoration([(&one, "/a/x/2.mkv")]);
        args["movies"][0]["replaces"] = removal(&[(2, "/a/x/2.mkv")])["movies"][0].clone();
        if is_same_movie {
            args["movies"][0]["replaces"]["heir"] = json!("/a/x/2.mkv");
        }
        let done = lease.run(&service, RESTORE, args.clone());
        assert_eq!(done, json!({ "restored": [one.entry] }));
        let paths = "SELECT id, path FROM movies WHERE media_root='/a' ORDER BY id";
        assert_eq!(rows(&service, paths), [json!([1, "/a/x/2.mkv"])]);
        let mut expected = own.clone();
        if is_same_movie {
            expected[0] = json!([["favorite"], ["watched"], ["x"]]);
        }
        assert_eq!(use_of(&service, 1), expected);

        // Nothing is lost when both are where they were.
        let two = listed(&scratch).remove(0);
        assert_eq!((two.id, two.path.as_str()), (2, "/a/x/2.mkv"));
        assert_eq!(two.file.unwrap().size, 1002);
        let moves =
            json!([{ "id": 1, "from": "/a/x/2.mkv", "to": "/a/x/1.mkv", "forget_scraped": false }]);
        lease.run(
            &service,
            "scan.move_movies",
            json!({ "media_root": "/a", "moves": moves }),
        );
        assert!(restore(&service, &lease, &two, "/a/x/2.mkv"));
        assert_eq!(use_of(&service, 2), other);
        let back = [json!([1, "/a/x/1.mkv"]), json!([2, "/a/x/2.mkv"])];
        assert_eq!(rows(&service, paths), back);
    }
}

/// A row that has the path by then, in another library or not at all.
#[test]
fn an_heir_has_to_be_in_the_same_library() {
    let scratch = Scratch::new("no-heir");
    let (service, lease) = started(&scratch);
    for heir in ["/b/1.mkv", "/a/x/9.mkv"] {
        let mut args = removal(&[(1, "/a/x/1.mkv")]);
        args["movies"][0]["heir"] = json!(heir);
        let done = lease.run(&service, REMOVE, args);
        assert_eq!(done, json!({ "removed": 1 }));
        let progress = "SELECT DISTINCT item_id FROM user_data ORDER BY item_id";
        assert_eq!(rows(&service, progress), [json!(["1"]), json!(["3"])]);
        let one = listed(&scratch).remove(0);
        assert!(restore(&service, &lease, &one, "/a/x/1.mkv"));
    }
}

/// Five movies, the last one a large one, and room for three.
fn with_little_room(scratch: &Scratch) -> Service {
    let writer = Writer::open(scratch.join("browser.db"), scratch.path()).unwrap();
    let config = ServiceConfig {
        max_removed_bytes: 5200,
        ..ServiceConfig::default()
    };
    let service = Service::new(writer, config).unwrap();
    seed(
        &service,
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5)
         INSERT INTO movies (id, path, code, media_root, overview)
         SELECT i, '/a/x/' || i || '.mkv', '', '/a',
                hex(zeroblob(CASE i WHEN 5 THEN 5000 ELSE 300 END)) FROM n",
    );
    service
}

#[test]
fn the_oldest_movies_make_room_for_new_ones() {
    let scratch = Scratch::new("full");
    let service = with_little_room(&scratch);
    let lease = acquire(&service, "/a", "scan@1");
    let mut left = Vec::new();
    for id in 1..=5 {
        remove(&scratch, &service, &lease, id);
        left.push(
            listed(&scratch)
                .iter()
                .map(|movie| movie.id)
                .collect::<Vec<_>>(),
        );
    }
    // The last one alone is too large, but it has only just been removed.
    assert_eq!(
        left,
        [vec![1], vec![2, 1], vec![3, 2, 1], vec![4, 3, 2], vec![5]]
    );
}

#[test]
fn movies_that_are_back_make_room_first() {
    let scratch = Scratch::new("full-back");
    let service = with_little_room(&scratch);
    let lease = acquire(&service, "/a", "scan@1");
    remove(&scratch, &service, &lease, 1);
    let two = remove(&scratch, &service, &lease, 2);
    assert!(restore(&service, &lease, &two, "/a/x/2.mkv"));
    for id in [3, 4] {
        remove(&scratch, &service, &lease, id);
    }
    let left: Vec<_> = listed(&scratch).iter().map(|movie| movie.id).collect();
    assert_eq!((left, files(&scratch).len()), (vec![4, 3, 1], 3));
}

/// Otherwise the cleanup of cached pictures deletes the cover a user uploaded.
#[test]
fn the_pictures_of_removed_movies_are_still_in_use() {
    let scratch = Scratch::new("pictures");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "UPDATE movies SET cover_local='0123456789abcdef', fanart_local='' WHERE id=2",
    );
    remove(&scratch, &service, &lease, 2);
    let mut found = Vec::new();
    removed::artwork_references(scratch.path(), |movie| {
        let covers = (
            movie.cover_local.map(str::to_owned),
            movie.fanart_local.is_some(),
        );
        found.push((movie.path.to_owned(), covers));
    })
    .unwrap();
    let cover = Some("0123456789abcdef".to_owned());
    assert_eq!(found, [("/a/x/2.mkv".to_owned(), (cover, false))]);
}

/// The commit of a restore has to be on disk before the saved movie is deleted.
#[test]
fn commits_are_synchronous() {
    let scratch = Scratch::new("synchronous");
    let service = service(&scratch);
    assert_eq!(rows(&service, "PRAGMA synchronous"), [json!([2])]);
}
