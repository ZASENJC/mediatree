//! DIFF-111 against the disk, with rows kept in memory.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mt_localmeta::{DiskFs, Entry, MediaFs, Stat};

use super::run::{data_dir, library, scan, Memory};
use super::text;
use crate::identity::Identity;
use crate::run::{scan_library, ScanSummary};
use crate::walk::Library;

struct Home {
    store: Memory,
    media: PathBuf,
    _temporary: tempfile::TempDir,
}

impl Home {
    /// Every file has its own size.
    fn with(names: &[&str]) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let home = Self {
            store: Memory::default(),
            media: temporary.path().join("media"),
            _temporary: temporary,
        };
        for (index, name) in names.iter().enumerate() {
            home.write(name, index + 1, 0);
        }
        home
    }

    /// `age` in seconds decides the modification time.
    fn write(&self, name: &str, size: usize, age: u64) {
        let path = self.media.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![b'x'; size]).unwrap();
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 - age);
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }

    fn rename(&self, from: &str, to: &str) {
        let to = self.media.join(to);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::rename(self.media.join(from), to).unwrap();
    }

    async fn scan(&self) -> ScanSummary {
        scan(&self.store, &self.media).await.unwrap()
    }

    fn rows(&self) -> BTreeMap<String, i64> {
        let rows = self.store.rows.lock().unwrap();
        let media = format!("{}/", text(&self.media));
        let rows = rows.iter();
        rows.map(|(path, id)| (path.strip_prefix(&media).unwrap().to_owned(), *id))
            .collect()
    }

    fn moves(&self) -> usize {
        self.store.moves.lock().unwrap().len()
    }

    fn record(&self) -> PathBuf {
        let files = fs::read_dir(data_dir(&self.media).join("scan")).unwrap();
        let files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
        assert_eq!(files.len(), 1);
        files[0].clone()
    }
}

fn rows(expected: &[(&str, i64)]) -> BTreeMap<String, i64> {
    let rows = expected.iter();
    rows.map(|(name, id)| ((*name).to_owned(), *id)).collect()
}

#[tokio::test]
async fn diff_111_renamed_and_moved_files_keep_their_ids() {
    let home = Home::with(&["Show/01.mkv", "Show/02.mkv", "Show/03.mkv", "Show/04.mkv"]);
    home.scan().await;
    home.rename("Show/01.mkv", "Show/one.mkv");
    home.rename("Show/02.mkv", "Other/Deep/02.mkv");
    home.rename("Show/03.mkv", "Show/sp/03.mkv");
    fs::remove_file(home.media.join("Show/04.mkv")).unwrap();
    let summary = home.scan().await;
    assert_eq!((summary.total, summary.removed), (3, 1));
    let expected = [
        ("Show/one.mkv", 1),
        ("Other/Deep/02.mkv", 2),
        ("Show/sp/03.mkv", 3),
    ];
    assert_eq!(home.rows(), rows(&expected));

    // The record follows, so the next rename is recognised as well.
    home.rename("Show/one.mkv", "Show/uno.mkv");
    assert_eq!(home.scan().await.removed, 0);
    assert_eq!(home.rows()["Show/uno.mkv"], 1);
}

#[tokio::test]
async fn diff_111_renaming_a_folder_does_not_look_like_a_lost_disk() {
    let names: Vec<_> = (1..=30)
        .map(|index| format!("Show/S1/{index}.mkv"))
        .collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let home = Home::with(&names);
    home.scan().await;
    let before = home.rows();
    home.rename("Show", "Right Show");
    let summary = home.scan().await;
    assert_eq!((summary.removed, summary.cleanup_skipped), (0, None));
    let after = home.rows();
    assert_eq!(after.len(), 30);
    for (name, id) in after {
        assert_eq!(before[name.strip_prefix("Right ").unwrap()], id);
    }
    // The folder is what scraping searches for, so no episode keeps the old show's data.
    let moves = home.store.moves.lock().unwrap();
    assert!(moves.len() == 30 && moves.iter().all(|change| change.forget_scraped));
}

#[tokio::test]
async fn diff_111_files_that_cannot_be_told_apart_are_not_paired() {
    let home = Home::with(&[]);
    // Two rows and one file, one row and two files, two of each.
    home.write("a/1.mkv", 10, 0);
    home.write("a/2.mkv", 10, 0);
    home.write("b/1.mkv", 20, 0);
    home.write("c/1.mkv", 30, 0);
    home.write("c/2.mkv", 30, 0);
    home.write("stays.mkv", 1, 0);
    home.scan().await;
    home.rename("a/1.mkv", "a/3.mkv");
    fs::remove_file(home.media.join("a/2.mkv")).unwrap();
    home.rename("b/1.mkv", "b/2.mkv");
    home.write("b/3.mkv", 20, 0);
    home.rename("c", "d");
    let summary = home.scan().await;
    assert_eq!(home.moves(), 0);
    assert_eq!((summary.total, summary.removed), (6, 5));
    assert!(home
        .rows()
        .iter()
        .all(|(name, id)| *id > 6 || name == "stays.mkv"));
}

#[tokio::test]
async fn diff_111_other_content_or_a_copy_is_another_movie() {
    let home = Home::with(&["size.mkv", "time.mkv", "copied.mkv", "replaced.mkv"]);
    home.scan().await;
    let before = home.rows();
    home.rename("size.mkv", "size 2.mkv");
    home.write("size 2.mkv", 100, 0);
    home.rename("time.mkv", "time 2.mkv");
    home.write("time 2.mkv", 2, 60);
    // The original is still there, or something else has taken its name.
    home.write("copied 2.mkv", 3, 0);
    home.rename("replaced.mkv", "replaced 2.mkv");
    home.write("replaced.mkv", 200, 0);
    let summary = home.scan().await;
    assert_eq!(home.moves(), 0);
    assert_eq!((summary.total, summary.removed), (6, 2));
    let after = home.rows();
    for name in ["copied.mkv", "replaced.mkv"] {
        assert_eq!(after[name], before[name]);
    }
    assert!(["size", "time", "copied", "replaced"]
        .iter()
        .all(|name| after[&format!("{name} 2.mkv")] > 4));
}

#[tokio::test]
async fn diff_111_without_a_record_a_scan_only_writes_one() {
    let home = Home::with(&["1.mkv", "2.mkv", "3.mkv"]);
    home.scan().await;
    let mut names = ["1.mkv".to_owned(), "a.mkv".to_owned()];
    // Missing as after an upgrade, damaged, and written for another library.
    let foreign = fs::read_to_string(home.record()).unwrap();
    let foreign = foreign.replacen("/media", "/other", 1);
    for damaged in [None, Some("{\"version\":1"), Some(&foreign)] {
        match damaged {
            None => fs::remove_file(home.record()).unwrap(),
            Some(content) => fs::write(home.record(), content).unwrap(),
        }
        home.rename(&names[0], &names[1]);
        let summary = home.scan().await;
        assert_eq!((summary.removed, home.moves()), (1, 0));
        names = [names[1].clone(), format!("b{}", names[1])];
    }
    // From now on it works.
    home.rename(&names[0], &names[1]);
    assert_eq!((home.scan().await.removed, home.moves()), (0, 1));

    let written = fs::metadata(home.record()).unwrap().modified().unwrap();
    home.scan().await;
    let after = fs::metadata(home.record()).unwrap().modified().unwrap();
    assert_eq!(written, after, "nothing has changed");
}

#[tokio::test]
async fn diff_111_a_library_that_is_offline_is_left_alone() {
    let home = Home::with(&["Show/1.mkv", "Show/2.mkv", "Film/3.mkv"]);
    home.scan().await;
    let before = home.rows();
    let parked = home.media.with_file_name("parked");
    fs::rename(&home.media, &parked).unwrap();
    assert!(home.scan().await.cleanup_skipped.is_some());
    fs::create_dir(&home.media).unwrap();
    assert!(home.scan().await.cleanup_skipped.is_some());
    assert_eq!((home.rows(), home.moves()), (before, 0));

    // What was renamed meanwhile is recognised once the disk is back.
    fs::remove_dir(&home.media).unwrap();
    fs::rename(&parked, &home.media).unwrap();
    home.rename("Show", "Series");
    home.scan().await;
    let expected = [("Film/3.mkv", 1), ("Series/1.mkv", 2), ("Series/2.mkv", 3)];
    assert_eq!(home.rows(), rows(&expected));
}

/// Changes the library as soon as the walk reads the folder `m`.
struct Meddles<F>(PathBuf, F);

impl<F: Fn() + Send + Sync> MediaFs for Meddles<F> {
    fn read_dir(&self, dir: &str) -> io::Result<Vec<Entry>> {
        if Path::new(dir) == self.0.join("m") {
            (self.1)();
        }
        DiskFs.read_dir(dir)
    }

    fn stat(&self, path: &str) -> io::Result<Stat> {
        DiskFs.stat(path)
    }

    fn read_file(&self, path: &str, limit: u64) -> io::Result<Vec<u8>> {
        DiskFs.read_file(path, limit)
    }
}

#[tokio::test]
async fn diff_111_a_rename_during_a_scan_is_left_to_the_next_one() {
    // Into a folder the walk has yet to reach, and into one it has passed.
    for (from, to) in [
        ("a/1.mkv", "z/1.mkv"),
        ("y/3.mkv", "b/3.mkv"),
        ("y/3.mkv", "z/3.mkv"),
    ] {
        let home = Home::with(&["a/1.mkv", "b/2.mkv", "y/3.mkv", "z/4.mkv", "m/5.mkv"]);
        home.scan().await;
        let mut expected = home.rows();
        let (old, new) = (home.media.join(from), home.media.join(to));
        let meddles = Meddles(home.media.clone(), move || {
            let _ = fs::rename(&old, &new);
        });
        let (library, data_dir) = (library(&home.media), data_dir(&home.media));
        let summary = scan_library(&home.store, Arc::new(meddles), library, data_dir).await;
        let summary = summary.unwrap();
        assert_eq!((summary.removed, summary.is_outdated), (0, true));
        assert_eq!(home.rows(), expected);

        let summary = home.scan().await;
        assert_eq!((summary.removed, summary.is_outdated), (0, false));
        let id = expected.remove(from).unwrap();
        expected.insert(to.to_owned(), id);
        assert_eq!(home.rows(), expected);
    }
}

#[tokio::test]
async fn diff_111_a_disk_lost_during_a_scan_asks_for_only_one_more() {
    let home = Home::with(&["a/1.mkv", "m/2.mkv", "z/3.mkv"]);
    home.scan().await;
    let before = home.rows();
    let (media, parked) = (home.media.clone(), home.media.with_file_name("parked"));
    let meddles = Meddles(home.media.clone(), move || {
        let _ = fs::rename(&media, &parked);
    });
    let (library, data_dir) = (library(&home.media), data_dir(&home.media));
    let summary = scan_library(&home.store, Arc::new(meddles), library, data_dir).await;
    let summary = summary.unwrap();
    assert!(summary.is_outdated && summary.cleanup_skipped.is_some());
    let summary = home.scan().await;
    assert!(!summary.is_outdated && summary.cleanup_skipped.is_some());
    assert_eq!(home.rows(), before);
}

#[test]
fn diff_111_what_a_new_name_changes() {
    let differs = |scraper: &str, from: &str, to: &str| {
        let library = Library {
            media_root: "/m/".to_owned(),
            uses_javdatabase: scraper == "javdatabase",
        };
        let identity = |name| Identity::of(&library, &format!("/m/{name}"));
        identity(from) != identity(to)
    };
    for (from, to) in [
        // Only what scraping ignores.
        ("Show/[A] Show - 05x.mkv", "Show/[B] Show - 05x [1080p].mkv"),
        ("Show/S01E05.mkv", "Show/Show S01E05.mkv"),
        (
            "Show/Show S01E05.mkv",
            "Show/Season 1/Show S01E05 [BDRip].mkv",
        ),
        ("Anime/Show/S01E05.mkv", "Done/Show (2020)/S01E05.mkv"),
        ("Dune (1984)/Dune.mkv", "Dune/Dune.2021.1080p.mkv"),
        ("ABP-123/ABP-123.mkv", "ABP-123/ABP-123.1080p.mkv"),
        ("Show/sp/Making.mkv", "Other/extras/Interview.mkv"),
    ] {
        assert!(!differs("auto", from, to), "{from} and {to}");
        assert!(!differs("javdatabase", from, to), "{from} and {to}");
    }
    for (from, to) in [
        ("Wrong/S01E05.mkv", "Right/S01E05.mkv"),
        ("Wrong/Season 1/S01E05.mkv", "Right/Season 1/S01E05.mkv"),
        ("Films/Wrong.mkv", "Films/Right.mkv"),
        ("Show/S01E05.mkv", "Show/S01E06.mkv"),
        ("Show/S01E05.mkv", "Show/Season 2/S01E05.mkv"),
        ("Show/Extra 1.mkv", "Show/sp/Extra 1.mkv"),
        ("Show/S01E05.mkv", "Show [tmdbid=12]/S01E05.mkv"),
        ("Show [tmdbid=13]/S01E05.mkv", "Show [tmdbid=12]/S01E05.mkv"),
        ("Show [tmdbid=tv:12]/1.mkv", "Show [tmdbid=movie:12]/1.mkv"),
        ("Film/film.mkv", "Film/film tt0133093.mkv"),
        ("ABP-123/ABP-123.mkv", "ABP-124/ABP-124.mkv"),
    ] {
        assert!(differs("auto", from, to), "{from} and {to}");
    }
}
