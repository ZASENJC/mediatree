//! Renamed files (DIFF-111), as storaged stores them.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sdk::testkit::ModuleProcess;
use sdk::{EventType, TaskState};
use serde_json::json;
use support::{eventually, Movie, Rig};

/// The rows as they should be after `from` became `to`.
fn renamed(movies: &[Movie], from: &str, to: &str) -> Vec<Movie> {
    let mut movies = movies.to_vec();
    for movie in &mut movies {
        movie.path = movie.path.replace(from, to);
    }
    movies.sort_by(|a, b| a.path.cmp(&b.path));
    movies
}

const SCRAPED: &str = "
UPDATE movies SET title='旧片名', tmdb_id=7, tmdb_type='tv', overview='旧简介', scraper_source='tmdb',
  scraper_raw='{\"title\":\"旧片名\"}', cover_remote='https://img/7.jpg', cover_local='0123456789abcdef',
  pending_review=1;
UPDATE movies SET title='手填片名' WHERE path LIKE '%/S01E02.mkv';
UPDATE movies SET cover_remote=NULL, cover_local='fedcba9876543210' WHERE path LIKE '%/S01E03.mkv';
UPDATE user_data SET is_favorite=1;
INSERT INTO tags (movie_id, tag) SELECT id, 'mine' FROM movies;
INSERT INTO categories (name, movie_ids) SELECT 'mine', json_group_array(id) FROM movies;";
const USER_STATE: &str = "
SELECT item_id || ' ' || playback_position_ticks || ' ' || is_favorite FROM user_data
UNION ALL SELECT movie_id || ' ' || tag FROM tags
UNION ALL SELECT name || ' ' || movie_ids FROM categories";
const DETAILS: &str = "
SELECT concat_ws('|', title, tmdb_id, overview, cover_remote, cover_local, pending_review,
  folder_levels, tmdb_season, episode_number) FROM movies ORDER BY path";

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_scraped_data_stays_unless_the_name_means_something_else() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for episode in 1..=3 {
        rig.write(&format!("anime/Wrong/S01E0{episode}.mkv"), episode);
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    for movie in rig.movies() {
        rig.watch(&movie, 60.0).await;
    }
    rig.edit(SCRAPED);
    let (movies, users) = (rig.movies(), rig.column(USER_STATE));
    assert_eq!(users.len(), 7);

    // Another folder, but the same show.
    let folder = |name: &str| rig.media.join("anime").join(name);
    fs::create_dir(folder("Done")).unwrap();
    fs::rename(folder("Wrong"), folder("Done/Wrong (2020)")).unwrap();
    let result = rig.scan(&module, &root).await;
    assert_eq!(
        (&result["total"], &result["removed"]),
        (&3.into(), &0.into())
    );
    let moved = renamed(&movies, "/Wrong/", "/Done/Wrong (2020)/");
    assert_eq!(rig.movies(), moved);
    assert_eq!(
        rig.column(DETAILS),
        [
            "旧片名|7|旧简介|https://img/7.jpg|0123456789abcdef|1|Done/Wrong (2020)|1|1",
            "手填片名|7|旧简介|https://img/7.jpg|0123456789abcdef|1|Done/Wrong (2020)|1|2",
            "旧片名|7|旧简介|fedcba9876543210|1|Done/Wrong (2020)|1|3",
        ]
    );
    assert_eq!(rig.column(USER_STATE), users);

    // Another show: nothing of the old match may stay on any of its episodes. A title the user
    // has entered and a cover they have uploaded are not part of the match.
    fs::rename(folder("Done/Wrong (2020)"), folder("Right")).unwrap();
    rig.scan(&module, &root).await;
    assert_eq!(rig.movies(), renamed(&movies, "/Wrong/", "/Right/"));
    let details = rig.column(DETAILS);
    let expected = [
        "0|Right|1|1",
        "手填片名|0|Right|1|2",
        "fedcba9876543210|0|Right|1|3",
    ];
    assert_eq!(details, expected);
    assert_eq!(rig.column(USER_STATE), users);
    let published = rig.world.host().published();
    assert_eq!(published.len(), 3, "scraping starts after every scan");
}

/// What Python has stored for these names: no episode, and a code from the checksum.
const PYTHON_ERA: &str = "
UPDATE movies SET code='F-02', episode_number=NULL, tmdb_type=NULL, tmdb_season=NULL, tmdb_episode=NULL,
  clean_title='Sousou no Frieren - 0' || id || ' F02B9CEE',
  title='Sousou no Frieren - 0' || id || ' F02B9CEE', display_title='Sousou no Frieren - 0' || id || ' F02B9CEE';
UPDATE movies SET title='葬送的芙莉莲', bangumi_id='400602', overview='简介', scraper_source='bangumi',
  scraper_raw='{\"title\":\"葬送的芙莉莲\"}',
  cover_remote='https://img/7.jpg', cover_local='0123456789abcdef' WHERE id < 3;
UPDATE user_data SET is_favorite=1;";

#[tokio::test(flavor = "multi_thread")]
async fn diff_116_the_first_scan_after_the_upgrade_keeps_scraped_data() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    let file = |name: &str| format!("anime/Frieren/{name}.mkv");
    let old = |episode| {
        file(&format!(
            "[SubsPlease] Sousou no Frieren - 0{episode} (1080p) [F02B9CEE]"
        ))
    };
    for episode in 1..=3 {
        rig.write(&old(episode), episode);
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    for movie in rig.movies() {
        rig.watch(&movie, 60.0).await;
    }
    rig.edit(PYTHON_ERA);
    rig.remove_record();
    let users = rig.column(USER_STATE);
    let movies = rig.movies();

    let details =
        "SELECT concat_ws('|', id, title, bangumi_id, overview, cover_remote, cover_local, \
                   code, display_title, episode_number) FROM movies ORDER BY id";
    let scraped = "葬送的芙莉莲|400602|简介|https://img/7.jpg|0123456789abcdef";
    let named = |episode| format!("Sousou no Frieren|Sousou no Frieren - EP0{episode}|{episode}");
    rig.scan(&module, &root).await;
    let expected = [
        format!("1|{scraped}|{}", named(1)),
        format!("2|{scraped}|{}", named(2)),
        format!("3|Sousou no Frieren|{}", named(3)),
    ];
    assert_eq!(rig.column(details), expected);
    assert_eq!(rig.movies(), movies);

    // From now on renames count, by what the new rules read in both names.
    let rename = |from: String, to: String| {
        fs::rename(rig.media.join(from), rig.media.join(to)).unwrap();
    };
    rename(
        old(1),
        file("[Erai-raws] Sousou no Frieren - 01 [1080p][Multiple Subtitle]"),
    );
    rename(
        old(2),
        file("[SubsPlease] Sousou no Frieren - 05 (1080p) [0A1B2C3D]"),
    );
    rig.scan(&module, &root).await;
    let expected = [
        format!("1|{scraped}|{}", named(1)),
        format!("2|Sousou no Frieren|{}", named(5)),
        format!("3|Sousou no Frieren|{}", named(3)),
    ];
    assert_eq!(rig.column(details), expected);
    assert_eq!(rig.column(USER_STATE), users);
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_local_pictures_are_looked_up_at_the_new_place() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    rig.write("anime/Show/S01E01.mkv", 1);
    rig.write("anime/Show/S01E02.mkv", 2);
    rig.touch("anime/Show/poster.jpg");
    rig.touch("anime/Show/S01E01.jpg");
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    let pictures = "SELECT concat_ws('|', cover_local, episode_still_local) \
                    FROM movies ORDER BY path";
    let path = |name: &str| rig.path(&format!("anime/{name}"));
    let (poster, still) = (path("Show/poster.jpg"), path("Show/S01E01.jpg"));
    assert_eq!(rig.column(pictures), [format!("{poster}|{still}"), poster]);

    let folder = |name: &str| rig.media.join("anime").join(name);
    fs::rename(folder("Show"), folder("Show (2020)")).unwrap();
    // The still does not follow its episode, the poster is left behind.
    fs::rename(
        folder("Show (2020)/S01E01.mkv"),
        folder("Show (2020)/S01E03.mkv"),
    )
    .unwrap();
    fs::create_dir(folder("Other")).unwrap();
    fs::rename(folder("Show (2020)/S01E02.mkv"), folder("Other/S01E02.mkv")).unwrap();
    rig.scan(&module, &root).await;
    let poster = path("Show (2020)/poster.jpg");
    assert_eq!(rig.column(pictures), [String::new(), poster]);
}

const EPISODES: usize = 2500;

/// A show with a history whose folder was renamed after the first scan.
async fn renamed_show(rig: &Rig) -> (String, ModuleProcess, Vec<Movie>) {
    let root = rig.library("anime").await;
    for index in 0..EPISODES {
        rig.write(&format!("anime/Old/{index:04}.mkv"), index + 1);
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    rig.edit(
        "INSERT INTO user_data (user_id, item_id, playback_position_ticks) \
         SELECT 'web', CAST(id AS TEXT), id * 10 FROM movies;
         UPDATE movies SET tmdb_id=7, scraper_source='tmdb', title='旧片名',
           scraper_raw='{\"title\":\"旧片名\"}';",
    );
    let movies = rig.movies();
    let anime = rig.media.join("anime");
    fs::rename(anime.join("Old"), anime.join("New")).unwrap();
    (root, module, renamed(&movies, "/Old/", "/New/"))
}

fn moved(rig: &Rig) -> usize {
    let count = "SELECT CAST(count(*) AS TEXT) FROM movies WHERE path LIKE '%/New/%'";
    rig.column(count)[0].parse().unwrap()
}

const WITH_OLD_DATA: &str = "SELECT path FROM movies WHERE tmdb_id=7 OR title='旧片名'";

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_scan_killed_between_renames_is_finished_by_the_next_process() {
    let rig = Rig::new().await;
    let (root, mut module, expected) = renamed_show(&rig).await;
    module
        .get(&format!("/api/scan?wait=0&media_root={root}"))
        .await;
    eventually("the first renames arrive", || moved(&rig) > 0).await;
    module.kill();
    rig.world.host().interrupt_tasks();
    // Whatever has its new name has also lost the old match.
    let stale = rig.column(WITH_OLD_DATA);
    assert_eq!(stale.len(), EPISODES - moved(&rig));
    assert!(stale.iter().all(|path| path.contains("/Old/")));

    let next = rig.spawn(2).await;
    rig.world.host().set_current_generation(2);
    let task = rig.settled().await;
    assert_eq!(task.state, TaskState::Done, "{}", next.logs());
    assert_eq!(task.result["removed"], 0);
    assert_eq!(rig.movies(), expected);
    assert!(rig.column(WITH_OLD_DATA).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_renames_outlive_a_storaged_restart() {
    let rig = Rig::new().await;
    let (root, module, expected) = renamed_show(&rig).await;
    module
        .get(&format!("/api/scan?wait=0&media_root={root}"))
        .await;
    eventually("the first renames arrive", || moved(&rig) > 0).await;
    rig.kill_storaged();
    tokio::time::sleep(Duration::from_millis(300)).await;
    rig.start_storaged();
    let task = rig.settled_within(Duration::from_secs(60)).await;
    assert_eq!(task.state, TaskState::Done, "{}", module.logs());
    assert_eq!(task.result["removed"], 0);
    assert_eq!(rig.movies(), expected);
    assert!(rig.column(WITH_OLD_DATA).is_empty());
}

async fn watch_all(rig: &Rig) {
    for (index, movie) in rig.movies().iter().enumerate() {
        rig.watch(movie, 100.0 + index as f64).await;
    }
}

fn watched(rig: &Rig) -> usize {
    let movies = rig.movies().into_iter();
    movies.filter(|movie| movie.position.is_some()).count()
}

/// The ids and progress by the size of the file, which tells the episodes apart.
fn by_size(rig: &Rig) -> BTreeMap<u64, (i64, Option<i64>)> {
    let movies = rig.movies().into_iter();
    movies
        .map(|movie| {
            (
                fs::metadata(&movie.path).unwrap().len(),
                (movie.id, movie.position),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_shifted_episodes_keep_their_own_progress() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    let name = |episode: usize| format!("anime/Show/S01E{episode:02}.mkv");
    for episode in 1..=12 {
        rig.write(&name(episode), episode);
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    watch_all(&rig).await;
    let before = by_size(&rig);
    let rename =
        |from: &str, to: &str| fs::rename(rig.media.join(from), rig.media.join(to)).unwrap();
    for episode in (1..=12).rev() {
        rename(&name(episode), &name(episode + 1));
    }
    assert_eq!(rig.scan(&module, &root).await["removed"], 0);
    assert_eq!(by_size(&rig), before);
    // Then two of them are swapped.
    rename(&name(5), "anime/Show/aside");
    rename(&name(9), &name(5));
    rename("anime/Show/aside", &name(9));
    assert_eq!(rig.scan(&module, &root).await["removed"], 0);
    assert_eq!(by_size(&rig), before);
    let episodes = rig.column("SELECT CAST(episode_number AS TEXT) FROM movies ORDER BY path");
    let expected: Vec<_> = (2..=13).map(|episode| episode.to_string()).collect();
    assert_eq!(episodes, expected);
}

/// A copy and then a deletion, which is how files get to another disk. The watcher often asks
/// for a scan in between.
#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_move_between_disks_keeps_progress_with_a_scan_in_between() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for size in 1..=12 {
        rig.write(&format!("anime/disk1/Show/{size:02}.mkv"), size);
    }
    for size in 101..=130 {
        rig.write(&format!("anime/disk1/Other/{size}.mkv"), size);
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    watch_all(&rig).await;
    let before = rig.movies();
    let (from, to) = (
        rig.media.join("anime/disk1/Show"),
        rig.media.join("anime/disk2"),
    );
    fs::create_dir(&to).unwrap();
    let copied = Command::new("cp").arg("-rp").args([&from, &to]).status();
    assert!(copied.unwrap().success());
    rig.scan(&module, &root).await;
    assert_eq!(rig.movies().len(), 54);
    fs::remove_dir_all(&from).unwrap();
    assert_eq!(rig.scan(&module, &root).await["removed"], 0);
    assert_eq!(
        rig.movies(),
        renamed(&before, "/disk1/Show/", "/disk2/Show/")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_library_without_a_scraper_keeps_manual_data_after_a_rename() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    let settings = json!({ "media_root": root, "scraper": "none", "enabled": 1 });
    rig.command("catalog", "catalog.library_settings.save", settings)
        .await;
    rig.write("anime/Tset/01.mkv", 1);
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    let fields = json!({
        "title": "手动填写的片名", "release_date": "2020-01-01", "actress": "手动填写的演员",
    });
    let edit = json!({ "movie_id": rig.movies()[0].id, "fields": fields });
    rig.command("catalog", "catalog.movie.edit", edit).await;
    fs::rename(rig.media.join("anime/Tset"), rig.media.join("anime/Test")).unwrap();
    rig.scan(&module, &root).await;
    let details = "SELECT concat_ws('|', title, release_date, actress, folder_levels) FROM movies";
    let expected = "手动填写的片名|2020-01-01|手动填写的演员|Test";
    assert_eq!(rig.column(details), [expected]);
}

/// Older versions may have stored the library with another spelling.
#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_target_with_a_row_of_another_library_keeps_both_histories() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for size in 1..=5 {
        rig.write(&format!("anime/Show/{size}.mkv"), size);
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    watch_all(&rig).await;
    rig.edit(&format!(
        "INSERT INTO movies (path, code, media_root) VALUES ('{root}/Show/9.mkv', '9', '{root}/')"
    ));
    let show = rig.media.join("anime/Show");
    fs::rename(show.join("1.mkv"), show.join("9.mkv")).unwrap();
    for _ in 0..3 {
        let result = rig.scan(&module, &root).await;
        assert_eq!(result["removed"], 0, "{result}");
        assert_eq!(watched(&rig), 5);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_121_a_restored_backup_keeps_progress_of_files_renamed_or_deleted_since() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for size in 1..=12 {
        rig.write(&format!("anime/Shwo/{size:02}.mkv"), size);
    }
    for size in 101..=130 {
        rig.write(&format!("anime/Local/{size}.mkv"), size);
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    watch_all(&rig).await;
    let before = rig.movies();
    let backup = rig.world.dir().join("data/backups/before.db");
    let snapshot = json!({ "dest": backup });
    rig.command("backup", "admin.snapshot", snapshot).await;

    let (local, parked) = (
        rig.media.join("anime/Local/101.mkv"),
        rig.world.dir().join("parked"),
    );
    fs::rename(rig.media.join("anime/Shwo"), rig.media.join("anime/Show")).unwrap();
    fs::rename(&local, &parked).unwrap();
    assert_eq!(rig.scan(&module, &root).await["removed"], 1);
    fs::rename(&parked, &local).unwrap();

    let restore = json!({ "src": backup });
    rig.command("backup", "admin.restore", restore).await;
    rig.world
        .host()
        .emit(EventType::DatabaseRestored, "", json!({}));
    assert_eq!(rig.movies(), before);
    for _ in 0..2 {
        assert_eq!(rig.scan(&module, &root).await["removed"], 0);
        assert_eq!(rig.movies(), renamed(&before, "/Shwo/", "/Show/"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_library_that_never_comes_to_rest_is_not_scanned_all_the_time() {
    let rig = Rig::new().await;
    let root = rig.library("anime").await;
    for size in 1..=300 {
        rig.write(&format!("anime/Show/{size:03}.mkv"), size);
    }
    let module = rig.spawn(1).await;
    rig.scan(&module, &root).await;
    let movies = rig.movies();
    rig.watch(&movies[0], 60.0).await;

    let show = rig.media.join("anime/Show");
    let is_done = Arc::new(AtomicBool::new(false));
    let swaps = std::thread::spawn({
        let is_done = Arc::clone(&is_done);
        move || {
            let [one, other, aside] = ["001.mkv", "002.mkv", "aside"].map(|name| show.join(name));
            let mut swaps = 0;
            while !is_done.load(Ordering::Relaxed) {
                fs::rename(&one, &aside).unwrap();
                fs::rename(&other, &one).unwrap();
                fs::rename(&aside, &other).unwrap();
                swaps += 1;
            }
            swaps
        }
    });
    let before = rig.world.host().tasks().len();
    let uri = format!("/api/scan?wait=0&media_root={root}");
    module.get(&uri).await;
    // The second scan follows at once, the third one after 5 seconds.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let scans = rig.world.host().tasks().len() - before;
    is_done.store(true, Ordering::Relaxed);
    assert!((1..=2).contains(&scans), "{scans}");

    let place = swaps.join().unwrap() % 2;
    rig.scan(&module, &root).await;
    let now = rig.movies();
    assert_eq!((now.len(), now[place].id), (300, movies[0].id));
    assert_eq!(watched(&rig), 1);
}
