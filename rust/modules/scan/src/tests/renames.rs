//! DIFF-111 against the disk, with rows kept in memory.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::{array, fs};

use mt_localmeta::{DiskFs, Entry, MediaFs, Stat};
use storage_api::args::MovieMove;

use super::home::{copy, Home};
use super::run::{data_dir, library};
use super::text;
use crate::identity::Identity;
use crate::pairing::requests;
use crate::run::scan_library;
use crate::walk::Library;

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

/// A file with the size of a real video, which takes no space.
fn write_large(home: &Home, name: &str) {
    home.write(name, 0, 0);
    let file = fs::File::options()
        .write(true)
        .open(home.media.join(name))
        .unwrap();
    let modified = file.metadata().unwrap().modified().unwrap();
    file.set_len(2 << 20).unwrap();
    file.set_modified(modified).unwrap();
}

#[tokio::test]
async fn diff_111_a_file_moved_to_another_disk_keeps_its_row() {
    // With a scan while both files are there, and without.
    for is_scanned_between in [true, false] {
        let home = Home::with(&["disk1/Show/1.mkv", "disk1/Show/2.mkv", "disk1/3.mkv"]);
        write_large(&home, "disk1/Film.mkv");
        home.scan().await;
        let before = home.rows();
        before.keys().for_each(|name| home.watch(name));
        let moves = [
            ("disk1/Show/1.mkv", "disk2/Show/1.mkv"),
            ("disk1/Show/2.mkv", "disk2/Show/2.mkv"),
            ("disk1/Film.mkv", "disk2/Film (1999).mkv"),
        ];
        moves.iter().for_each(|(from, to)| copy(&home, from, to));
        if is_scanned_between {
            home.scan().await;
            assert_eq!(home.rows().len(), 7);
        }
        moves
            .iter()
            .for_each(|(from, _)| fs::remove_file(home.media.join(from)).unwrap());
        assert_eq!(home.scan().await.removed, 0);
        let after = home.rows();
        assert_eq!(after.len(), 4);
        for (from, to) in moves {
            assert_eq!(after[to], before[from], "{to}");
        }
    }
}

#[tokio::test]
async fn diff_111_a_copy_with_user_data_of_its_own_is_not_replaced() {
    let home = Home::with(&["disk1/1.mkv", "disk1/2.mkv"]);
    home.scan().await;
    copy(&home, "disk1/1.mkv", "disk2/1.mkv");
    home.scan().await;
    home.watch("disk1/1.mkv");
    home.watch("disk2/1.mkv");
    let before = home.rows();
    fs::remove_file(home.media.join("disk1/1.mkv")).unwrap();
    for _ in 0..2 {
        let summary = home.scan().await;
        assert_eq!(summary.removed, 0);
        let notice = summary.cleanup_skipped.unwrap();
        let expected = "/disk1”里 1 部影片的文件移到了别处，那里的影片也有观看记录或收藏";
        assert!(notice.contains(expected), "{notice}");
        assert_eq!(home.rows(), before);
    }
    home.wait(30);
    assert_eq!(home.scan().await.removed, 1);
}

/// The original is still there.
#[tokio::test]
async fn diff_111_a_deleted_copy_does_not_replace_the_original() {
    let home = Home::with(&["disk1/1.mkv", "disk1/2.mkv"]);
    home.scan().await;
    let before = home.rows();
    copy(&home, "disk1/1.mkv", "disk2/1.mkv");
    home.scan().await;
    fs::remove_file(home.media.join("disk2/1.mkv")).unwrap();
    assert_eq!(home.scan().await.removed, 1);
    assert_eq!((home.rows(), home.moves()), (before, 0));
}

#[tokio::test]
async fn diff_111_files_that_cannot_be_told_apart_are_not_paired() {
    let home = Home::with(&["stays.mkv"]);
    // Two rows and one file, one row and two files, a small file with another name, and
    // empty files, all with other inodes.
    for (name, size) in [
        ("a/1.mkv", 10),
        ("a/2.mkv", 10),
        ("b/1.mkv", 20),
        ("c/1.mkv", 30),
    ] {
        home.write(name, size, 0);
    }
    home.write("d/1.mkv", 0, 0);
    home.scan().await;
    let before = home.rows();
    for (from, to) in [
        ("a/1.mkv", "a2/1.mkv"),
        ("b/1.mkv", "b2/1.mkv"),
        ("b/1.mkv", "b3/1.mkv"),
        ("c/1.mkv", "c/2.mkv"),
        ("d/1.mkv", "d2/1.mkv"),
    ] {
        copy(&home, from, to);
    }
    for folder in ["a", "b", "d"] {
        home.park(folder);
    }
    home.park("c/1.mkv");
    let summary = home.scan().await;
    assert_eq!((summary.total, summary.removed, home.moves()), (6, 5, 0));
    let after = home.rows();
    assert!(after
        .iter()
        .all(|(name, id)| *id > 6 || name == "stays.mkv"));

    // Not even the same inode helps an empty file.
    home.rename("d2/1.mkv", "d3/1.mkv");
    assert_eq!((home.scan().await.removed, home.moves()), (1, 0));
    assert_eq!(before.len(), 6);
}

/// Placeholders, or files whose times were all set to the same.
#[tokio::test]
async fn diff_111_another_file_with_the_same_size_and_time_is_not_the_same_movie() {
    for size in [0, 700] {
        let home = Home::with(&["Local/1.mkv", "Local/2.mkv", "Local/3.mkv"]);
        home.write("Films/Alien.mkv", size, 0);
        home.scan().await;
        let alien = home.rows()["Films/Alien.mkv"];
        // Outside of the library it still has its inode, so the next file gets another one.
        home.park("Films/Alien.mkv");
        home.write("Films/Bambi.mkv", size, 0);
        home.scan().await;
        assert_ne!(home.rows()["Films/Bambi.mkv"], alien, "size {size}");
    }
}

#[tokio::test]
async fn diff_111_any_of_several_hard_links_will_do() {
    let home = Home::with(&["Film/a.mkv", "Local/1.mkv", "Local/2.mkv"]);
    home.scan().await;
    let before = home.rows();
    let film = |name: &str| home.media.join("Film").join(name);
    for name in ["c.mkv", "b.mkv"] {
        fs::hard_link(film("a.mkv"), film(name)).unwrap();
    }
    fs::remove_file(film("a.mkv")).unwrap();
    assert_eq!(home.scan().await.removed, 0);
    let after = home.rows();
    assert_eq!(after["Film/b.mkv"], before["Film/a.mkv"]);
    assert_eq!(after.len(), 4);

    // A new name counts before a file that has had a row all along.
    let c = after["Film/c.mkv"];
    fs::rename(film("b.mkv"), film("d.mkv")).unwrap();
    home.scan().await;
    let after = home.rows();
    assert_eq!(
        [after["Film/c.mkv"], after["Film/d.mkv"]],
        [c, before["Film/a.mkv"]]
    );
}

/// Renames `1.mkv` to `2.mkv` for `(1, 2)`, all at once, so that names can be swapped.
fn renumber(home: &Home, numbers: &[(u32, u32)]) {
    for (from, _) in numbers {
        home.rename(&format!("{from}.mkv"), &format!("{from}.moving"));
    }
    for (from, to) in numbers {
        home.rename(&format!("{from}.moving"), &format!("{to}.mkv"));
    }
}

#[tokio::test]
async fn diff_111_shifted_and_swapped_names_do_not_hand_progress_to_other_episodes() {
    let up = [(1, 2), (2, 3), (3, 4), (4, 5)].as_slice();
    for (numbers, deleted, is_one_added) in [
        (up, None, false),
        (&[(1, 2), (2, 1)], None, false),
        (&[(1, 2), (2, 3), (3, 4), (4, 1)], None, false),
        (&[(3, 2), (4, 3)], Some("2.mkv"), false),
        (up, None, true),
    ] {
        let home = Home::with(&["1.mkv", "2.mkv", "3.mkv", "4.mkv"]);
        home.scan().await;
        let before = home.rows();
        before.keys().for_each(|name| home.watch(name));
        if let Some(name) = deleted {
            home.park(name);
        }
        renumber(&home, numbers);
        if is_one_added {
            home.write("1.mkv", 100, 0);
        }
        let mut expected = before.clone();
        expected.retain(|name, _| deleted != Some(name));
        for (from, _) in numbers {
            expected.remove(&format!("{from}.mkv"));
        }
        for (from, to) in numbers {
            expected.insert(format!("{to}.mkv"), before[&format!("{from}.mkv")]);
        }
        let summary = home.scan().await;
        assert_eq!(summary.removed, i64::from(deleted.is_some()), "{numbers:?}");
        let mut after = home.rows();
        if is_one_added {
            assert!(after.remove("1.mkv").unwrap() > 4);
        }
        assert_eq!(after, expected, "{numbers:?}");
        // Nothing is moved a second time.
        let moves = home.moves();
        home.scan().await;
        assert_eq!(home.moves(), moves);
    }
}

/// Whatever stops the rows from getting their files back must not mix them up.
#[tokio::test]
async fn diff_111_a_shift_that_cannot_be_finished_loses_nothing() {
    for obstacle in ["archive", "record", "copy"] {
        let home = Home::with(&["1.mkv", "2.mkv", "3.mkv", "4.mkv"]);
        home.scan().await;
        let mut before = home.rows();
        if obstacle == "copy" {
            copy(&home, "2.mkv", "copy/2.mkv");
            home.scan().await;
            before = home.rows();
        }
        before.keys().for_each(|name| home.watch(name));
        home.park("2.mkv");
        renumber(&home, &[(3, 2), (4, 3)]);
        let is_refused = &home.store.refuses_removals;
        match obstacle {
            "archive" => is_refused.store(true, Ordering::Relaxed),
            "record" => fs::write(&home.records()[0], "").unwrap(),
            _ => {}
        }
        let summary = home.scan().await;
        assert_eq!(summary.removed, 0, "{obstacle}");
        assert!(summary.cleanup_skipped.is_some(), "{obstacle}");
        assert_eq!(home.rows(), before, "{obstacle}");
        if obstacle == "copy" {
            home.scan().await;
            assert_eq!(home.rows(), before);
            continue;
        }
        is_refused.store(false, Ordering::Relaxed);
        assert_eq!(home.scan().await.removed, 1, "{obstacle}");
        assert_eq!(
            home.rows(),
            rows(&[("1.mkv", 1), ("2.mkv", 3), ("3.mkv", 4)])
        );
    }
}

/// The rows are as they were before the shift, and so the files have other names again.
#[tokio::test]
async fn diff_111_an_older_database_gets_the_new_names_as_well() {
    let home = Home::with(&["1.mkv", "2.mkv", "3.mkv"]);
    home.scan().await;
    let old = home.store.rows.lock().unwrap().clone();
    home.rows().keys().for_each(|name| home.watch(name));
    renumber(&home, &[(1, 2), (2, 1)]);
    home.scan().await;
    let expected = rows(&[("1.mkv", 2), ("2.mkv", 1), ("3.mkv", 3)]);
    assert_eq!(home.rows(), expected);
    *home.store.rows.lock().unwrap() = old;
    home.scan().await;
    assert_eq!(home.rows(), expected);
}

/// A better version of a movie takes over what the user did, even if the old one is kept.
#[tokio::test]
async fn diff_111_a_better_version_under_the_same_name_keeps_the_row() {
    let home = Home::with(&["1.mkv", "2.mkv", "3.mkv"]);
    home.scan().await;
    let before = home.rows();
    home.write("1.mkv", 100, 0);
    home.rename("2.mkv", "2 old.mkv");
    home.write("2.mkv", 200, 0);
    let summary = home.scan().await;
    assert_eq!((summary.total, summary.removed, home.moves()), (4, 0, 0));
    let mut after = home.rows();
    assert!(after.remove("2 old.mkv").unwrap() > 3);
    assert_eq!(after, before);
}

#[tokio::test]
async fn diff_111_without_a_record_a_scan_only_writes_one() {
    let home = Home::with(&["1.mkv", "2.mkv", "3.mkv"]);
    home.scan().await;
    // As after an upgrade.
    for record in home.records() {
        fs::remove_file(record).unwrap();
    }
    home.rename("1.mkv", "a.mkv");
    assert_eq!((home.scan().await.removed, home.moves()), (1, 0));
    home.rename("a.mkv", "b.mkv");
    assert_eq!((home.scan().await.removed, home.moves()), (0, 1));

    let modified = || {
        home.records()
            .map(|record| fs::metadata(record).unwrap().modified().unwrap())
    };
    home.scan().await;
    let written = modified();
    home.scan().await;
    assert_eq!(written, modified(), "nothing has changed");
}

#[tokio::test]
async fn diff_111_an_interrupted_scan_does_not_lose_track_of_a_second_rename() {
    let names: [String; 42] = array::from_fn(|i| {
        if i < 12 {
            format!("Shw/{i}.mkv")
        } else {
            format!("Local/{i}.mkv")
        }
    });
    let home = Home::with(&names.each_ref().map(String::as_str));
    home.scan().await;
    let before = home.rows();
    home.rename("Shw", "Shwo");
    *home.store.fail_after.lock().unwrap() = Some(home.store.batches());
    assert!(home.try_scan().await.is_err());
    *home.store.fail_after.lock().unwrap() = None;
    assert_eq!(home.moves(), 12);
    home.rename("Shwo", "Show");
    assert_eq!(home.scan().await.removed, 0);
    let expected = before
        .iter()
        .map(|(name, id)| (name.replace("Shw/", "Show/"), *id));
    assert_eq!(home.rows(), expected.collect());
}

/// The rows moved, but the process died before that was written down.
#[tokio::test]
async fn diff_111_a_shift_is_not_repeated_after_a_crash() {
    let home = Home::with(&["1.mkv", "2.mkv", "3.mkv"]);
    home.scan().await;
    let records = home.records();
    let old = records.each_ref().map(|record| fs::read(record).unwrap());
    renumber(&home, &[(1, 2), (2, 3), (3, 4)]);
    home.scan().await;
    let after = home.rows();
    assert_eq!(after, rows(&[("2.mkv", 1), ("3.mkv", 2), ("4.mkv", 3)]));
    for (record, content) in records.iter().zip(old) {
        fs::write(record, content).unwrap();
    }
    home.scan().await;
    assert_eq!((home.rows(), home.moves()), (after, 3));
}

/// exFAT, SMB, and Docker on macOS and Windows.
struct IgnoresCase(PathBuf);

impl IgnoresCase {
    fn real(&self, path: &str) -> String {
        let Some(rest) = path.strip_prefix(text(&self.0)) else {
            return path.to_owned();
        };
        let mut found = text(&self.0).to_owned();
        for part in rest.split('/').filter(|part| !part.is_empty()) {
            let entries = DiskFs.read_dir(&found).unwrap_or_default().into_iter();
            let mut names = entries.map(|entry| entry.name);
            let name = names.find(|name| name.eq_ignore_ascii_case(part));
            found = format!("{found}/{}", name.unwrap_or(part.to_owned()));
        }
        found
    }
}

impl MediaFs for IgnoresCase {
    fn read_dir(&self, dir: &str) -> io::Result<Vec<Entry>> {
        DiskFs.read_dir(&self.real(dir))
    }

    fn stat(&self, path: &str) -> io::Result<Stat> {
        DiskFs.stat(&self.real(path))
    }

    fn read_file(&self, path: &str, limit: u64) -> io::Result<Vec<u8>> {
        DiskFs.read_file(&self.real(path), limit)
    }

    fn is_link(&self, path: &str) -> bool {
        DiskFs.is_link(&self.real(path))
    }

    fn file_system(&self, path: &str) -> Option<u64> {
        DiskFs.file_system(&self.real(path))
    }

    fn mounts(&self, root: &str) -> Option<Vec<String>> {
        DiskFs.mounts(root)
    }
}

#[tokio::test]
async fn diff_111_a_new_spelling_keeps_the_row_on_a_disk_that_ignores_case() {
    let names: [String; 12] = array::from_fn(|index| format!("Show/{index}.mkv"));
    let home = Home::with(&names.each_ref().map(String::as_str));
    let fs: Arc<dyn MediaFs> = Arc::new(IgnoresCase(home.media.clone()));
    let scan = async || {
        let (library, data_dir) = (library(&home.media), data_dir(&home.media));
        scan_library(&home.store, Arc::clone(&fs), library, data_dir)
            .await
            .unwrap()
    };
    scan().await;
    let before = home.rows();
    // Python has added such rows.
    let extra = text(&home.media.join("show/3.mkv")).to_owned();
    home.store.rows.lock().unwrap().insert(extra, 99);
    fs::rename(home.media.join("Show"), home.media.join("show")).unwrap();
    for _ in 0..2 {
        assert_eq!(scan().await.removed, 0);
        let expected = before.iter().map(|(name, id)| (name.to_lowercase(), *id));
        assert_eq!(home.rows(), expected.collect());
    }
}

/// A row Python has added for a folder that is left out now (DIFF-047).
#[tokio::test]
async fn diff_111_nearly_the_same_name_is_another_file_on_other_disks() {
    let home = Home::with(&["__MACOSX/1.mkv", "__macosx/1.mkv", "2.mkv"]);
    let skipped = text(&home.media.join("__MACOSX/1.mkv")).to_owned();
    home.store.rows.lock().unwrap().insert(skipped, 99);
    home.scan().await;
    assert_eq!((home.rows()["__MACOSX/1.mkv"], home.moves()), (99, 0));
}

#[tokio::test]
async fn diff_121_a_movie_whose_file_comes_back_gets_its_row_back() {
    let home = Home::with(&["a/1.mkv", "a/2.mkv", "a/3.mkv", "stays.mkv"]);
    write_large(&home, "a/large.mkv");
    home.scan().await;
    let before = home.rows();
    home.park("a");
    assert_eq!(home.scan().await.removed, 4);
    assert_eq!(home.rows().len(), 1);
    // Unchanged, renamed, as another version, and as a copy with another name.
    home.unpark("a");
    home.rename("a/2.mkv", "b/two.mkv");
    home.write("a/3.mkv", 300, 0);
    copy(&home, "a/large.mkv", "b/Large.mkv");
    home.park("a/large.mkv");
    let summary = home.scan().await;
    assert_eq!((summary.total, summary.removed), (5, 0));
    let expected = rows(&[
        ("a/1.mkv", before["a/1.mkv"]),
        ("a/3.mkv", before["a/3.mkv"]),
        ("b/Large.mkv", before["a/large.mkv"]),
        ("b/two.mkv", before["a/2.mkv"]),
        ("stays.mkv", before["stays.mkv"]),
    ]);
    assert_eq!(home.rows(), expected);
}

/// Which happens when an older database was restored in between.
#[tokio::test]
async fn diff_121_the_latest_of_several_removals_counts() {
    for is_moved in [false, true] {
        let home = Home::with(&["a/1.mkv", "2.mkv"]);
        home.scan().await;
        home.park("a/1.mkv");
        home.scan().await;
        let path = text(&home.media.join("a/1.mkv")).to_owned();
        home.store.rows.lock().unwrap().insert(path, 71);
        home.unpark("a/1.mkv");
        home.watch("a/1.mkv");
        home.scan().await;
        home.park("a/1.mkv");
        assert_eq!(home.scan().await.removed, 1);
        home.store.used.lock().unwrap().clear();
        home.unpark("a/1.mkv");
        let place = if is_moved { "b/1.mkv" } else { "a/1.mkv" };
        if is_moved {
            copy(&home, "a/1.mkv", place);
            home.park("a/1.mkv");
        }
        home.scan().await;
        assert_eq!(home.rows()[place], 71);
    }
}

/// A row may be there already after an older database was restored.
#[tokio::test]
async fn diff_121_the_archive_replaces_a_row_without_user_data() {
    let home = Home::with(&["1.mkv", "2.mkv", "3.mkv"]);
    home.scan().await;
    let before = home.rows();
    home.park("1.mkv");
    home.park("2.mkv");
    home.scan().await;
    for (name, id) in [("1.mkv", 71), ("2.mkv", 72)] {
        let path = text(&home.media.join(name)).to_owned();
        home.store.rows.lock().unwrap().insert(path, id);
        home.unpark(name);
    }
    home.watch("2.mkv");
    // A copy does not get the archived row while the original is there.
    copy(&home, "2.mkv", "copy/2.mkv");
    home.scan().await;
    let after = home.rows();
    assert_eq!([after["1.mkv"], after["2.mkv"]], [before["1.mkv"], 72]);
    assert!(after["copy/2.mkv"] > 3 && after["copy/2.mkv"] != 72);

    // The name alone is not enough to replace a row.
    home.store.used.lock().unwrap().clear();
    home.write("2.mkv", 200, 0);
    fs::remove_file(home.media.join("copy/2.mkv")).unwrap();
    home.scan().await;
    assert_eq!(home.rows()["2.mkv"], 72);
}

#[tokio::test]
async fn diff_121_a_file_that_comes_back_during_a_scan_is_left_to_the_next_one() {
    let home = Home::with(&["a/1.mkv", "m/2.mkv", "z/3.mkv"]);
    home.scan().await;
    let before = home.rows();
    home.park("z/3.mkv");
    home.scan().await;
    let (parked, back) = (
        home.media.with_file_name("parked/z/3.mkv"),
        home.media.join("z/4.mkv"),
    );
    home.when_read("m", move || fs::rename(parked, back).unwrap());
    let summary = home.scan().await;
    assert!(summary.is_outdated);
    assert_eq!(home.rows().len(), 2);
    home.scan().await;
    assert_eq!(home.rows()["z/4.mkv"], before["z/3.mkv"]);
}

#[test]
fn diff_111_a_row_moves_after_the_one_whose_path_it_takes() {
    let change = |id: i64, from: String, to: String| MovieMove {
        id,
        from,
        to,
        forget_scraped: false,
    };
    // A long chain, and a circle that has to stay together.
    let chain = (0..2500).map(|i| change(i, format!("/{i}"), format!("/{}", i + 1)));
    let circle =
        (0..1500).map(|i| change(9000 + i, format!("/c{i}"), format!("/c{}", (i + 1) % 1500)));
    let moves: Vec<_> = chain.chain(circle).collect();
    let mut taken: HashSet<_> = moves.iter().map(|change| &change.from).collect();
    let mut count = 0;
    for request in requests(&moves) {
        assert!(request.len() <= 1500);
        for change in &request {
            assert!(taken.remove(&change.from));
        }
        for change in &request {
            assert!(!taken.contains(&change.to), "{} is still there", change.to);
        }
        count += request.len();
    }
    assert_eq!(count, moves.len());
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
        home.when_read("m", move || fs::rename(old, new).unwrap());
        let summary = home.scan().await;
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
    home.when_read("m", move || fs::rename(media, parked).unwrap());
    let summary = home.scan().await;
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
        (
            "Show/[A] Show - 05 (1080p) [F02B9CEE].mkv",
            "Show/[B] Show - 05v2 [WebRip 720p].mkv",
        ),
        ("Show/[A] Show - 05.mkv", "Show/Show 第5话.mkv"),
        (
            "Show/[A] Show S2 - 05.mkv",
            "Show/Season 2/[A] Show - 05.mkv",
        ),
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
        ("Show/[A] Show - 12.mkv", "Show/[A] Show - 12.5.mkv"),
        ("Show/[A] Show - 05.mkv", "Show/[A] Show S2 - 05.mkv"),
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
