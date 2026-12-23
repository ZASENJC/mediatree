//! DIFF-111 and DIFF-121 with the real programs: progress stays with its file.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use sdk::testkit::ModuleProcess;
use sdk::EventType;
use serde_json::{json, Value};
use support::{write_large, Rig};

/// The library `anime`.
struct Library {
    rig: Rig,
    root: String,
    module: ModuleProcess,
}

impl Library {
    /// Every file has the content that goes with its number.
    async fn new(files: &[(&str, u64)]) -> Self {
        let rig = Rig::new().await;
        let root = rig.library("anime").await;
        for (name, number) in files {
            write_large(&rig.media.join("anime").join(name), *number);
        }
        let module = rig.spawn(1).await;
        let library = Self { rig, root, module };
        library.scan().await;
        library
    }

    /// Twelve episodes. Each has progress, which is ten times its number.
    async fn season() -> Self {
        let names: Vec<_> = (1..=12).map(episode).collect();
        let files: Vec<_> = names.iter().map(String::as_str).zip(1..).collect();
        let library = Self::new(&files).await;
        for (name, number) in files {
            library.watch(name, 10 * number).await;
        }
        library
    }

    async fn scan(&self) -> Value {
        self.rig.scan(&self.module, &self.root).await
    }

    fn write(&self, name: &str, number: u64) {
        write_large(&self.rig.media.join("anime").join(name), number);
    }

    fn rename(&self, from: &str, to: &str) {
        let folder = self.rig.media.join("anime");
        fs::rename(folder.join(from), folder.join(to)).unwrap();
    }

    fn remove(&self, name: &str) {
        fs::remove_file(self.rig.media.join("anime").join(name)).unwrap();
    }

    async fn watch(&self, name: &str, seconds: u64) {
        let path = self.rig.path(&format!("anime/{name}"));
        let movies = self.rig.movies();
        let movie = movies.iter().find(|movie| movie.path == path).unwrap();
        self.rig.watch(movie, seconds as f64).await;
    }

    /// The progress by name, in seconds.
    fn progress(&self) -> BTreeMap<String, Option<i64>> {
        let prefix = self.rig.path("anime/");
        let movies = self.rig.movies().into_iter().map(|movie| {
            let name = movie.path.strip_prefix(&prefix).unwrap().to_owned();
            (name, movie.position.map(|position| position / 10_000_000))
        });
        movies.collect()
    }

    fn tag(&self, name: &str, tag: &str) {
        let path = self.rig.path(&format!("anime/{name}"));
        self.rig.edit(&format!(
            "INSERT INTO tags (movie_id, tag) SELECT id, '{tag}' FROM movies WHERE path='{path}'"
        ));
    }

    /// What the user sees of every movie: name, title, progress in seconds, and tags.
    fn shown(&self) -> Vec<String> {
        let prefix = self.rig.path("anime/");
        let rows = self.rig.column(
            "SELECT concat_ws('|', path, title, (SELECT playback_position_ticks / 10000000
                 FROM user_data WHERE item_id=CAST(movies.id AS TEXT)),
               (SELECT group_concat(tag, '+' ORDER BY tag) FROM tags WHERE movie_id=movies.id))
             FROM movies ORDER BY path",
        );
        rows.iter().map(|row| row.replace(&prefix, "")).collect()
    }

    /// Puts a file into the trash, which is on the same disk.
    fn throw_away(&self, name: &str) {
        let trash = self.rig.world.dir().join("trash");
        fs::create_dir_all(&trash).unwrap();
        let file = self.rig.media.join("anime").join(name);
        fs::rename(&file, trash.join(file.file_name().unwrap())).unwrap();
    }

    fn take_back(&self, name: &str, to: &str) {
        let trash = self.rig.world.dir().join("trash");
        fs::rename(trash.join(name), self.rig.media.join("anime").join(to)).unwrap();
    }

    async fn backup(&self, name: &str) -> std::path::PathBuf {
        let backup = self.rig.world.dir().join("data/backups").join(name);
        let args = json!({ "dest": backup });
        self.rig.command("backup", "admin.snapshot", args).await;
        backup
    }

    async fn restore(&self, backup: &Path) {
        let args = json!({ "src": backup });
        self.rig.command("backup", "admin.restore", args).await;
        let host = self.rig.world.host();
        host.emit(EventType::DatabaseRestored, "", json!({}));
    }
}

fn episode(number: u64) -> String {
    format!("Show/E{number:02}.mkv")
}

/// Files and their progress.
fn expected<const N: usize>(rows: [(&str, Option<i64>); N]) -> BTreeMap<String, Option<i64>> {
    rows.map(|(name, progress)| (name.to_owned(), progress))
        .into()
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_better_version_that_was_scanned_before_gets_the_progress() {
    let library = Library::new(&[("Show/E01.mkv", 1), ("Show/E02.mkv", 2)]).await;
    library.watch("Show/E01.mkv", 100).await;
    library.write("Show/E01.1080p.mkv", 11);
    library.scan().await;
    library.rename("Show/E01.1080p.mkv", "Show/E01.mkv");
    for _ in 0..2 {
        library.scan().await;
        let rows = expected([("Show/E01.mkv", Some(100)), ("Show/E02.mkv", None)]);
        assert_eq!(library.progress(), rows);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_episodes_that_were_away_get_their_own_progress_under_a_new_number() {
    // The whole season has got other numbers on another disk.
    let library = Library::season().await;
    let (show, away) = (
        library.rig.media.join("anime/Show"),
        library.rig.world.dir(),
    );
    library.write("Other.mkv", 100);
    library.scan().await;
    fs::rename(show, away.join("away")).unwrap();
    library.scan().await;
    for number in 1..=12 {
        library.write(&episode(number + 1), number);
    }
    library.scan().await;
    let mut rows: BTreeMap<_, _> = (1..=12)
        .map(|number| (episode(number + 1), Some(10 * number as i64)))
        .collect();
    rows.insert("Other.mkv".to_owned(), None);
    assert_eq!(library.progress(), rows);

    // One takes the place of the next, by way of a name that is not a video.
    library.rename(&episode(6), "Show/E06.mkv.tmp");
    library.scan().await;
    library.remove(&episode(7));
    library.rename("Show/E06.mkv.tmp", &episode(7));
    library.scan().await;
    let sixth = rows.remove(&episode(6)).unwrap();
    rows.insert(episode(7), sixth);
    assert_eq!(library.progress(), rows);
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_deleting_one_of_two_copies_leaves_the_details_of_the_other_alone() {
    let library = Library::new(&[("Downloads/x.mkv", 1), ("Other.mkv", 5)]).await;
    let media = library.rig.media.join("anime");
    fs::create_dir(media.join("Film (2020)")).unwrap();
    fs::hard_link(
        media.join("Downloads/x.mkv"),
        media.join("Film (2020)/Film.mkv"),
    )
    .unwrap();
    library.scan().await;
    library.watch("Downloads/x.mkv", 50).await;
    library.rig.edit(
        "UPDATE movies SET title='改过的片名', overview='简介', tmdb_id=7, scraper_source='tmdb',
           cover_remote='https://img/7.jpg' WHERE path LIKE '%/Film.mkv'",
    );
    let details = "SELECT concat_ws('|', id, title, overview, tmdb_id, cover_remote) \
                   FROM movies WHERE path LIKE '%/Film.mkv'";
    let before = library.rig.column(details);
    library.remove("Downloads/x.mkv");
    let result = library.scan().await;
    assert_eq!(
        (&result["removed"], &result["cleanup_skipped"]),
        (&1.into(), &Value::Null)
    );
    assert_eq!(library.rig.column(details), before);
    let rows = expected([("Film (2020)/Film.mkv", Some(50)), ("Other.mkv", None)]);
    assert_eq!(library.progress(), rows);
}

/// The record of the files is then about ids that belong to other movies in this database.
#[tokio::test(flavor = "multi_thread")]
async fn diff_111_restoring_the_wrong_backup_first_mixes_nothing_up() {
    let library = Library::new(&[("1.mkv", 1), ("2.mkv", 2)]).await;
    let old = library.backup("old.db").await;
    for (name, number) in [("Zeta.mkv", 26), ("Alpha.mkv", 21)] {
        library.write(name, number);
        library.scan().await;
        library.watch(name, 10 * number).await;
    }
    let new = library.backup("new.db").await;
    let before = library.progress();
    library.restore(&old).await;
    library.scan().await;
    assert_ne!(library.progress(), before);
    library.restore(&new).await;
    for _ in 0..2 {
        library.scan().await;
        assert_eq!(library.progress(), before);
    }
}

/// The media root became a folder of the library and later the library again.
#[tokio::test(flavor = "multi_thread")]
async fn diff_111_files_that_belong_to_two_libraries_in_turn_keep_their_progress() {
    let library = Library::season().await;
    let before = library.progress();
    let (rig, inner) = (&library.rig, library.rig.path("anime/Show"));
    let args = json!({ "media_root": inner, "scraper": "auto", "enabled": 1 });
    rig.command("catalog", "catalog.library_settings.save", args)
        .await;
    for (media_root, root) in [
        (&library.root, &inner),
        (&rig.path(""), &library.root),
        (&library.root, &inner),
        (&rig.path(""), &library.root),
    ] {
        let media_root = media_root.trim_end_matches('/');
        rig.world.host().set_config("media_root", json!(media_root));
        rig.scan(&library.module, root).await;
        assert_eq!(library.progress(), before);
    }
}

/// Two films that were both watched, and one that keeps the library from being empty.
async fn alien_and_bambi() -> Library {
    let library = Library::new(&[("Alien.mkv", 1), ("Bambi.mkv", 2), ("Other.mkv", 3)]).await;
    library.watch("Alien.mkv", 100).await;
    library.tag("Alien.mkv", "scifi");
    library.watch("Bambi.mkv", 200).await;
    library.tag("Bambi.mkv", "cartoon");
    library
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_film_with_the_name_of_a_deleted_one_keeps_its_own_progress() {
    let library = alien_and_bambi().await;
    let before = library.shown();
    library.throw_away("Bambi.mkv");
    library.rename("Alien.mkv", "Bambi.mkv");
    for _ in 0..2 {
        library.scan().await;
        let rows = ["Bambi.mkv|Bambi|100|scifi", "Other.mkv|Other"];
        assert_eq!(library.shown(), rows);
    }

    // Everything is undone.
    library.rename("Bambi.mkv", "Alien.mkv");
    library.take_back("Bambi.mkv", "Bambi.mkv");
    for _ in 0..2 {
        library.scan().await;
        assert_eq!(library.shown(), before);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_film_that_was_replaced_comes_back_under_any_name() {
    let library = alien_and_bambi().await;
    library.throw_away("Bambi.mkv");
    library.rename("Alien.mkv", "Bambi.mkv");
    library.scan().await;
    library.take_back("Bambi.mkv", "Bambi (1942).mkv");
    library.scan().await;
    let rows = [
        "Bambi (1942).mkv|Bambi|200|cartoon",
        "Bambi.mkv|Bambi|100|scifi",
        "Other.mkv|Other",
    ];
    assert_eq!(library.shown(), rows);
}

/// Both files are there, or one of them is only in the archive.
#[tokio::test(flavor = "multi_thread")]
async fn diff_111_another_release_code_is_another_film() {
    let files = [("ABP-123.mkv", 1), ("ABP-124.mkv", 2), ("Other.mkv", 3)];
    let library = Library::new(&files).await;
    library.watch("ABP-123.mkv", 100).await;
    library.watch("ABP-124.mkv", 200).await;
    library.throw_away("ABP-124.mkv");
    library.rename("ABP-123.mkv", "ABP-124.mkv");
    library.scan().await;
    let rows = expected([("ABP-124.mkv", Some(100)), ("Other.mkv", None)]);
    assert_eq!(library.progress(), rows);

    library.throw_away("ABP-124.mkv");
    library.write("ABP-125.mkv", 5);
    library.scan().await;
    library.watch("ABP-125.mkv", 500).await;
    library.remove("ABP-125.mkv");
    library.take_back("ABP-124.mkv", "ABP-125.mkv");
    library.scan().await;
    let rows = expected([("ABP-125.mkv", Some(100)), ("Other.mkv", None)]);
    assert_eq!(library.progress(), rows);
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_show_with_the_name_of_a_deleted_one_keeps_its_own_progress() {
    let name = |show: &str, number: u64| format!("Show {show}/S01E{number:02}.mkv");
    let mut names: Vec<_> = (1..=6).map(|number| (name("A", number), number)).collect();
    names.extend((1..=6).map(|number| (name("B", number), 10 + number)));
    let mut files: Vec<_> = names.iter().map(|(name, n)| (name.as_str(), *n)).collect();
    files.push(("Other.mkv", 100));
    let library = Library::new(&files).await;
    for (name, number) in &names {
        library.watch(name, 10 * number).await;
    }
    let media = library.rig.media.join("anime");
    fs::remove_dir_all(media.join("Show B")).unwrap();
    library.rename("Show A", "Show B");
    let mut rows: BTreeMap<_, _> = (1..=6)
        .map(|number| (name("B", number), Some(10 * number as i64)))
        .collect();
    rows.insert("Other.mkv".to_owned(), None);
    for _ in 0..2 {
        library.scan().await;
        assert_eq!(library.progress(), rows);
    }
}

/// The name of the file does not say which show it is.
#[tokio::test(flavor = "multi_thread")]
async fn diff_111_the_next_show_in_the_same_folder_starts_unwatched() {
    let files = [
        ("正在看/01.mkv", 1),
        ("正在看/02.mkv", 2),
        ("正在看/03.mkv", 3),
        ("孤独摇滚/01.mkv", 11),
        ("孤独摇滚/02.mkv", 12),
        ("孤独摇滚/03.mkv", 13),
    ];
    let library = Library::new(&files).await;
    for name in ["正在看/01.mkv", "正在看/02.mkv", "正在看/03.mkv"] {
        library.watch(name, 100).await;
    }
    library.watch("孤独摇滚/02.mkv", 120).await;
    for name in ["01.mkv", "02.mkv", "03.mkv"] {
        library.remove(&format!("正在看/{name}"));
    }
    library.rename("孤独摇滚/01.mkv", "正在看/01.mkv");
    library.rename("孤独摇滚/02.mkv", "正在看/02.mkv");
    // The original stays.
    library.write("正在看/03.mkv", 13);
    let rows = expected([
        ("孤独摇滚/03.mkv", None),
        ("正在看/01.mkv", None),
        ("正在看/02.mkv", Some(120)),
        ("正在看/03.mkv", None),
    ]);
    for _ in 0..2 {
        library.scan().await;
        assert_eq!(library.progress(), rows);
    }
}

/// The better version was watched or tagged before it got the name of the old one.
#[tokio::test(flavor = "multi_thread")]
async fn diff_111_a_version_with_progress_of_its_own_gets_only_the_tags() {
    let files = [
        ("Lost/E01.mkv", 1),
        ("Lost/E01.1080p.mkv", 11),
        ("Lost/E02.mkv", 2),
        ("Lost/E02.1080p.mkv", 12),
    ];
    let library = Library::new(&files).await;
    for (name, seconds) in [("E01", 100), ("E01.1080p", 110), ("E02", 200)] {
        library.watch(&format!("Lost/{name}.mkv"), seconds).await;
    }
    library.tag("Lost/E01.mkv", "favorite");
    library.tag("Lost/E02.1080p.mkv", "favorite");
    library.throw_away("Lost/E01.mkv");
    library.rename("Lost/E01.1080p.mkv", "Lost/E01.mkv");
    library.rename("Lost/E02.1080p.mkv", "Lost/E02.mkv");
    for _ in 0..2 {
        library.scan().await;
        let rows = ["Lost/E01.mkv|110|favorite", "Lost/E02.mkv|200|favorite"];
        assert_eq!(library.shown(), rows);
    }
    // The old one has kept its progress.
    library.take_back("E01.mkv", "Lost/E01.old.mkv");
    library.scan().await;
    let old = expected([
        ("Lost/E01.mkv", Some(110)),
        ("Lost/E01.old.mkv", Some(100)),
        ("Lost/E02.mkv", Some(200)),
    ]);
    assert_eq!(library.progress(), old);
}

/// The copy that stays gets the progress, but it has a title of its own.
#[tokio::test(flavor = "multi_thread")]
async fn diff_121_what_was_edited_comes_back_without_the_progress_that_was_given_away() {
    let library = Library::new(&[("Downloads/film.release.mkv", 1), ("Other.mkv", 3)]).await;
    let media = library.rig.media.join("anime");
    let [download, film] = ["Downloads/film.release.mkv", "Film.mkv"].map(|name| media.join(name));
    fs::hard_link(&download, &film).unwrap();
    library.scan().await;
    library.watch("Downloads/film.release.mkv", 100).await;
    library.rig.edit(
        "UPDATE movies SET title='手填片名' WHERE path LIKE '%/film.release.mkv';
         UPDATE movies SET title='刮削片名', tmdb_id=7, scraper_source='tmdb' WHERE path LIKE '%/Film.mkv';",
    );
    library.remove("Downloads/film.release.mkv");
    library.scan().await;
    assert_eq!(
        library.shown(),
        ["Film.mkv|刮削片名|100", "Other.mkv|Other"]
    );
    fs::hard_link(film, download).unwrap();
    library.scan().await;
    let rows = [
        "Downloads/film.release.mkv|手填片名",
        "Film.mkv|刮削片名|100",
        "Other.mkv|Other",
    ];
    assert_eq!(library.shown(), rows);
}

/// A film that comes back takes the name of one that was edited, but has no progress.
#[tokio::test(flavor = "multi_thread")]
async fn diff_121_a_film_that_comes_back_does_not_drop_an_edited_one() {
    let library = Library::new(&[("Alien.mkv", 1), ("Bambi.mkv", 2), ("Other.mkv", 3)]).await;
    library.watch("Alien.mkv", 100).await;
    library.rig.edit(
        "UPDATE movies SET title='手填片名', tmdb_id=7, scraper_source='tmdb',
           scraper_raw='[\"刮削片名\"]' WHERE path LIKE '%/Bambi.mkv'",
    );
    library.throw_away("Alien.mkv");
    library.scan().await;
    library.throw_away("Bambi.mkv");
    library.take_back("Alien.mkv", "Bambi.mkv");
    library.scan().await;
    let rows = expected([("Bambi.mkv", Some(100)), ("Other.mkv", None)]);
    assert_eq!(library.progress(), rows);
    library.take_back("Bambi.mkv", "Bambi 2.mkv");
    library.scan().await;
    let rows = [
        "Bambi 2.mkv|手填片名",
        "Bambi.mkv|Bambi|100",
        "Other.mkv|Other",
    ];
    assert_eq!(library.shown(), rows);
}
