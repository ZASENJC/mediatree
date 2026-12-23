//! A library whose movies are removed and come back (DIFF-121).

use std::path::PathBuf;

use mt_store::removed::{self, RemovedMovie};
use serde_json::{json, Value as Json};
use storaged::Service;

use super::{acquire, rows, seed, service, Lease, Scratch};

/// The command of a cleanup.
pub const REMOVE: &str = "scan.remove_movies";
/// The command for files that are there again.
pub const RESTORE: &str = "scan.restore_movies";

/// Two movies of `/a`, one of `/b`, and what users did with them.
pub const LIBRARY: &str = "
INSERT INTO movies (id, path, code, media_root, folder_levels, title, clean_title, tmdb_id) VALUES
  (1, '/a/x/1.mkv', '1', '/a', 'x', 'One', 'One', 11),
  (2, '/a/x/2.mkv', '2', '/a', 'x', 'Two', 'Two', 22),
  (3, '/b/1.mkv', '1', '/b', '.', 'Other', 'Other', 33);
INSERT INTO user_data (user_id, item_id, playback_position_ticks, play_count, last_played_date)
  VALUES ('web', '1', 700, 2, '2026-01-02 03:04:05'), ('kid', '1', 800, 0, NULL), ('web', '3', 900, 0, NULL);
INSERT INTO tags (movie_id, tag, created_at) VALUES
  (1, 'favorite', '2026-01-01'), (3, 'watched', '2026-01-02'), (1, 'watched', '2026-01-03');
INSERT INTO categories (name, movie_ids) VALUES ('mine', '[3, 1]'), ('none', '[3]'), ('broken', 'x');";

/// A service with [`LIBRARY`] and the lease of `/a`.
pub fn started(scratch: &Scratch) -> (Service, Lease) {
    let service = service(scratch);
    seed(&service, LIBRARY);
    let lease = acquire(&service, "/a", "scan@1");
    (service, lease)
}

/// Every table a movie has rows in.
pub fn everything(service: &Service) -> Vec<Vec<Json>> {
    [
        "SELECT * FROM movies ORDER BY id",
        "SELECT * FROM user_data ORDER BY item_id, user_id",
        "SELECT * FROM tags ORDER BY id",
        "SELECT * FROM categories ORDER BY id",
    ]
    .map(|sql| rows(service, sql))
    .to_vec()
}

/// The arguments of [`REMOVE`].
pub fn removal(movies: &[(i64, &str)]) -> Json {
    let movies = movies.iter().map(|(id, path)| {
        let file = json!({ "size": 1000 + id, "mtime_ns": -5, "inode": u64::MAX });
        json!({ "id": id, "path": path, "file": file })
    });
    let movies: Vec<_> = movies.collect();
    json!({ "media_root": "/a", "movies": movies, "guard_report": {} })
}

/// The arguments of [`RESTORE`].
pub fn restoration<'a>(movies: impl IntoIterator<Item = (&'a RemovedMovie, &'a str)>) -> Json {
    let movies = movies.into_iter().map(
        |(movie, path)| json!({ "entry": movie.entry, "path": path, "forget_scraped": false }),
    );
    let movies: Vec<_> = movies.collect();
    json!({ "media_root": "/a", "movies": movies })
}

/// What a scan of `/a` gets to see, the latest first.
pub fn listed(scratch: &Scratch) -> Vec<RemovedMovie> {
    let database = rusqlite::Connection::open(scratch.join("browser.db")).unwrap();
    let taken_back = removed::taken_back(&database).unwrap();
    removed::list(scratch.path(), "/a", &taken_back)
}

/// Removes a movie of [`LIBRARY`] and returns its entry.
pub fn remove(scratch: &Scratch, service: &Service, lease: &Lease, id: i64) -> RemovedMovie {
    let path = format!("/a/x/{id}.mkv");
    let done = lease.run(service, REMOVE, removal(&[(id, &path)]));
    assert_eq!(done, json!({ "removed": 1 }));
    listed(scratch).remove(0)
}

/// Whether the movie came back at `path`.
pub fn restore(service: &Service, lease: &Lease, movie: &RemovedMovie, path: &str) -> bool {
    let done = lease.run(service, RESTORE, restoration([(movie, path)]));
    let entries: Vec<&str> = if done["restored"] == json!([]) {
        vec![]
    } else {
        vec![&movie.entry]
    };
    assert_eq!(done, json!({ "restored": entries }));
    !entries.is_empty()
}

/// The archive of `/a`.
pub fn files(scratch: &Scratch) -> Vec<PathBuf> {
    let folder = scratch.join(&removed::library_folder("/a"));
    let batches = removed::batches(&folder).unwrap();
    batches.into_iter().map(|batch| batch.path).collect()
}

/// Each category with its movies.
pub fn categories(service: &Service) -> Vec<Json> {
    rows(
        service,
        "SELECT name, movie_ids FROM categories ORDER BY id",
    )
}
