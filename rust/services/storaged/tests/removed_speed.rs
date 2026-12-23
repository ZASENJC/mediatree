//! How long a cleanup of 10,000 movies takes, and their return (DIFF-121).
//! Set `TMPDIR` to a real disk, because on tmpfs a sync costs nothing.
//! `cargo test --release -p storaged --test removed_speed -- --ignored --nocapture`

mod support;

use std::time::{Duration, Instant};

use mt_store::removed;
use serde_json::{json, Value as Json};
use storaged::Service;
use support::removed::{files, REMOVE, RESTORE};
use support::{acquire, rows, seed, service, Lease, Scratch};

const MOVIES: usize = 10_000;
/// As many as one command may have.
const BATCH: usize = 1000;

fn timed(service: &Service, lease: &Lease, name: &str, movies: &[Json]) {
    let mut times = Vec::new();
    for movies in movies.chunks(BATCH) {
        let mut args = json!({ "media_root": "/a", "movies": movies });
        if name == REMOVE {
            args["guard_report"] = json!({});
        }
        let started = Instant::now();
        lease.run(service, name, args);
        times.push(started.elapsed());
    }
    let total: Duration = times.iter().sum();
    let longest = times.iter().max().unwrap();
    eprintln!(
        "{name}: {} ms in {} commands, the longest {} ms",
        total.as_millis(),
        times.len(),
        longest.as_millis()
    );
}

#[test]
#[ignore = "a measurement"]
fn ten_thousand_movies() {
    let scratch = Scratch::new("speed");
    let service = service(&scratch);
    // Everything the archive does not touch is there twice as often, and a category has all.
    seed(
        &service,
        &format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3 * {MOVIES})
             INSERT INTO movies (id, path, code, media_root, title, overview)
             SELECT i, iif(i <= {MOVIES}, '/a/', '/b/') || i || '.mkv', i,
                    iif(i <= {MOVIES}, '/a', '/b'), 'T' || i, hex(randomblob(2500)) FROM n;
             INSERT INTO user_data (user_id, item_id, playback_position_ticks)
             SELECT 'web', id, id FROM movies;
             INSERT INTO tags (movie_id, tag, created_at) SELECT id, 'favorite', '2026' FROM movies;
             INSERT INTO categories (name, movie_ids)
             SELECT 'all', '[' || group_concat(id, ', ') || ']' FROM movies;"
        ),
    );
    let content =
        "SELECT m.id, m.path, m.overview, u.playback_position_ticks, t.tag FROM movies m \
                   JOIN user_data u ON u.item_id=CAST(m.id AS TEXT) JOIN tags t ON t.movie_id=m.id \
                   ORDER BY m.id";
    let before = rows(&service, content);
    let lease = acquire(&service, "/a", "scan@1");

    let file = json!({ "size": 1, "mtime_ns": 1, "inode": 1 });
    let movies =
        (1..=MOVIES).map(|id| json!({ "id": id, "path": format!("/a/{id}.mkv"), "file": file }));
    timed(&service, &lease, REMOVE, &movies.collect::<Vec<_>>());
    let sizes = files(&scratch)
        .into_iter()
        .map(|file| file.metadata().unwrap().len());
    let size: u64 = sizes.sum();

    let started = Instant::now();
    let saved = removed::list(scratch.path(), "/a");
    eprintln!(
        "list: {:.0?} for {} movies, {size} bytes",
        started.elapsed(),
        saved.len()
    );
    assert_eq!(saved.len(), MOVIES);

    // What a start does with a full archive.
    drop(service);
    let service = support::service(&scratch);
    let started = Instant::now();
    support::run(&service, "catalog.categories.delete", json!({ "id": 99 }));
    eprintln!("the first write after a start: {:.0?}", started.elapsed());
    let lease = acquire(&service, "/a", "scan@2");
    let movies = saved
        .iter()
        .map(|movie| json!({ "entry": movie.entry, "path": movie.path, "forget_scraped": false }));
    timed(&service, &lease, RESTORE, &movies.collect::<Vec<_>>());
    assert!(rows(&service, content) == before);
    assert!(files(&scratch).is_empty());
}
