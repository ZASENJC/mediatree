//! DIFF-121: a movie whose file comes back is the movie it was.

mod support;

use std::fs;
use std::path::{Path, PathBuf};

use mt_store::removed::{self, RemovedMovie};
use serde_json::{json, Value as Json};
use storaged::{ErrorCode, Service, ServiceConfig, Writer};
use support::{acquire, rows, run, seed, service, Lease, Scratch};

const REMOVE: &str = "scan.remove_movies";
const RESTORE: &str = "scan.restore_movies";
const DAY_MS: u64 = 24 * 3600 * 1000;

const LIBRARY: &str = "
INSERT INTO movies (id, path, code, media_root, folder_levels, title, clean_title, tmdb_id) VALUES
  (1, '/a/x/1.mkv', '1', '/a', 'x', 'One', 'One', 11),
  (2, '/a/x/2.mkv', '2', '/a', 'x', 'Two', 'Two', 22),
  (3, '/b/1.mkv', '1', '/b', '.', 'Other', 'Other', 33);
INSERT INTO user_data (user_id, item_id, playback_position_ticks, play_count, last_played_date)
  VALUES ('web', '1', 700, 2, '2026-01-02 03:04:05'), ('kid', '1', 800, 0, NULL), ('web', '3', 900, 0, NULL);
INSERT INTO tags (movie_id, tag, created_at) VALUES
  (1, 'favorite', '2026-01-01'), (3, 'watched', '2026-01-02'), (1, 'watched', '2026-01-03');
INSERT INTO categories (name, movie_ids) VALUES ('mine', '[3, 1]'), ('none', '[3]'), ('broken', 'x');";

fn started(scratch: &Scratch) -> (Service, Lease) {
    let service = service(scratch);
    seed(&service, LIBRARY);
    let lease = acquire(&service, "/a", "scan@1");
    (service, lease)
}

/// Every table a movie has rows in.
fn everything(service: &Service) -> Vec<Vec<Json>> {
    [
        "SELECT * FROM movies ORDER BY id",
        "SELECT * FROM user_data ORDER BY item_id, user_id",
        "SELECT * FROM tags ORDER BY id",
        "SELECT * FROM categories ORDER BY id",
    ]
    .map(|sql| rows(service, sql))
    .to_vec()
}

fn removal(movies: &[(i64, &str)]) -> Json {
    let movies = movies.iter().map(|(id, path)| {
        let file = json!({ "size": 1000 + id, "mtime_ns": -5, "inode": u64::MAX });
        json!({ "id": id, "path": path, "file": file })
    });
    let movies: Vec<_> = movies.collect();
    json!({ "media_root": "/a", "movies": movies, "guard_report": {} })
}

fn restoration<'a>(movies: impl IntoIterator<Item = (&'a RemovedMovie, &'a str)>) -> Json {
    let movies = movies.into_iter().map(
        |(movie, path)| json!({ "entry": movie.entry, "path": path, "forget_scraped": false }),
    );
    let movies: Vec<_> = movies.collect();
    json!({ "media_root": "/a", "movies": movies })
}

fn listed(scratch: &Scratch) -> Vec<RemovedMovie> {
    removed::list(scratch.path(), "/a")
}

/// Removes a movie of [`LIBRARY`] and returns its entry.
fn remove(scratch: &Scratch, service: &Service, lease: &Lease, id: i64) -> RemovedMovie {
    let path = format!("/a/x/{id}.mkv");
    let done = lease.run(service, REMOVE, removal(&[(id, &path)]));
    assert_eq!(done, json!({ "removed": 1 }));
    listed(scratch).remove(0)
}

fn restore(service: &Service, lease: &Lease, movie: &RemovedMovie, path: &str) -> bool {
    let done = lease.run(service, RESTORE, restoration([(movie, path)]));
    let entries: Vec<&str> = if done["restored"] == json!([]) {
        vec![]
    } else {
        vec![&movie.entry]
    };
    assert_eq!(done, json!({ "restored": entries }));
    !entries.is_empty()
}

fn files(scratch: &Scratch) -> Vec<PathBuf> {
    let folder = scratch.join(&removed::library_folder("/a"));
    let batches = removed::batches(&folder).unwrap();
    batches.into_iter().map(|batch| batch.path).collect()
}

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
    assert!(listed(&scratch).is_empty() && files(&scratch).is_empty());
}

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

#[test]
fn categories_get_their_movie_back_unless_they_are_gone() {
    let scratch = Scratch::new("categories");
    let (service, lease) = started(&scratch);
    seed(
        &service,
        "INSERT INTO categories (name, movie_ids) VALUES ('gone', '[1]')",
    );
    let movie = remove(&scratch, &service, &lease, 1);
    seed(
        &service,
        "UPDATE categories SET name='renamed', movie_ids='[3, 7]' WHERE name='mine';
         DELETE FROM categories WHERE name='gone';
         INSERT INTO categories (id, name, movie_ids, created_at)
           VALUES (4, 'another', '[]', '2020-01-01');",
    );
    assert!(restore(&service, &lease, &movie, "/a/x/1.mkv"));
    let categories = "SELECT name, movie_ids FROM categories ORDER BY id";
    assert_eq!(
        rows(&service, categories),
        [
            json!(["renamed", "[3, 7, 1]"]),
            json!(["none", "[3]"]),
            json!(["broken", "x"]),
            json!(["another", "[]"]),
        ]
    );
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
}

/// The movies were back, then the process died before it had updated all files.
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
    let archive = crashed("restored-files", scratch.path(), scratch.path());
    let done = lease.run(
        &service,
        RESTORE,
        restoration([(&one, "/a/x/1.mkv"), (&two, "/a/y/2.mkv")]),
    );
    assert_eq!(done, json!({ "restored": [one.entry, two.entry] }));
    let after = everything(&service);

    for finished in 0..2 {
        let crash = crashed("restored-crash", scratch.path(), archive.path());
        assert_eq!(listed(&crash).len(), 2);
        for file in files(&crash).iter().take(finished) {
            fs::remove_file(file).unwrap();
        }
        let service = reopened(crash.path());
        // The user removes the movie before the next scan, so its row is no longer a sign.
        run(&service, "catalog.movie.delete", json!({ "movie_id": 2 }));
        assert!(files(&crash).is_empty());
        let lease = acquire(&service, "/a", "scan@2");
        assert!(!restore(&service, &lease, &one, "/a/z/1.mkv"));
        assert!(!restore(&service, &lease, &two, "/a/y/2.mkv"));
        assert_eq!(
            rows(
                &service,
                "SELECT * FROM user_data ORDER BY item_id, user_id"
            ),
            after[1]
        );
    }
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
    assert!(files(&scratch).is_empty(), "nothing in it can be restored");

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

#[test]
fn the_oldest_movies_make_room_for_new_ones() {
    let scratch = Scratch::new("full");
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
