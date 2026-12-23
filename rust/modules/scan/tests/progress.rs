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
