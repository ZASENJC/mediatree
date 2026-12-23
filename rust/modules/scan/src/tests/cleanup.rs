use std::io;
use std::path::Path;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::Ordering::Relaxed;

use mt_localmeta::{DiskFs, Entry, EntryKind, MediaFs, Stat};
use serde_json::{json, Value};

use super::{golden_file, text, touch};
use mt_store::queries::scan::KnownFile;

use crate::cleanup::{self, CleanupPlan, CleanupReport};
use crate::known::{now, Known, Stored};
use crate::losses::{MAX_REMOVAL_PERCENT, RATIO_GUARD_MIN_ROWS};
use crate::pairing::Files;
use crate::walk::Library;

fn rows(paths: impl IntoIterator<Item = String>) -> Vec<KnownFile> {
    (1..)
        .zip(paths)
        .map(|(id, path)| KnownFile { id, path })
        .collect()
}

/// A library that is scanned for the first time since the upgrade.
fn known(fs: &dyn MediaFs, root: &str, rows: &[KnownFile], data_dir: &Path) -> Known {
    let library = Library {
        media_root: root.to_owned(),
        scraper: "auto".to_owned(),
    };
    let stored = Stored {
        rows: rows.to_vec(),
        ..Stored::default()
    };
    let (mut known, changes) = Known::new(fs, &library, &stored, data_dir, now());
    assert!(changes.moves.is_empty() && changes.displaced.is_empty());
    known.note_missing(fs);
    known
}

fn conclude(fs: &dyn MediaFs, known: &mut Known, scanned: usize) -> CleanupPlan {
    let written = vec![(0, String::new()); scanned];
    cleanup::conclude(fs, known, &Files::new(), &written).0
}

fn plan_cleanup(fs: &dyn MediaFs, root: &str, rows: &[KnownFile], scanned: usize) -> CleanupPlan {
    let data_dir = tempfile::tempdir().unwrap();
    conclude(fs, &mut known(fs, root, rows, data_dir.path()), scanned)
}

fn ids(plan: &CleanupPlan) -> Vec<i64> {
    plan.movies.iter().map(|movie| movie.id).collect()
}

#[test]
fn the_guard_matrix() {
    let file = golden_file("cleanup_matrix.json");
    let cases = file
        .as_object()
        .unwrap()
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .filter(|case| case.get("root_state").is_some());
    let mut checked = 0;
    for case in cases {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("library");
        let count = |key: &str| usize::try_from(case[key].as_u64().unwrap()).unwrap();
        match case["root_state"].as_str().unwrap() {
            "missing" => {}
            "file" => std::fs::write(&root, b"").unwrap(),
            _ => std::fs::create_dir(&root).unwrap(),
        }
        // The missing files are always the first ones.
        for index in count("rows") - count("files_on_disk")..count("rows") {
            if case["root_state"] == "ok" {
                touch(&root, &format!("file_{index:03}.mkv"));
            }
        }
        let rows = rows((0..count("rows")).map(|i| format!("{}/file_{i:03}.mkv", text(&root))));
        let scanned = case["scanned_count_argument"].as_u64().unwrap_or(0);
        let plan = plan_cleanup(
            &DiskFs,
            text(&root),
            &rows,
            usize::try_from(scanned).unwrap(),
        );
        checked += 1;
        if count("files_on_disk") == 0 && scanned > 0 {
            // DIFF-110: a library that was empty when the scan started is offline.
            assert!(plan.movies.is_empty());
            continue;
        }
        assert_eq!(plan.movies.len(), count("removed"), "{}", case["name"]);
        assert_eq!(
            ids(&plan),
            (1..=plan.movies.len() as i64).collect::<Vec<_>>()
        );
        assert_eq!(plan.report.missing, plan.movies.len());
        // DIFF-110: this one names the folder and says what to do.
        let is_new = |reason: &str| reason.contains("files disappeared at once");
        if case["skipped_reason"].as_str().is_some_and(is_new) {
            let reason = plan.notice.unwrap();
            assert!(reason.contains("一下子少了一半以上的影片"), "{reason}");
        } else {
            assert_eq!(
                json!(plan.notice),
                case["skipped_reason"],
                "{}",
                case["name"]
            );
        }
    }
    assert_eq!(checked, file["count"]);
}

#[test]
fn a_library_that_loses_more_than_half_of_its_files_keeps_all_rows() {
    let constants = golden_file("cleanup_constants.json");
    assert_eq!(
        constants["CLEANUP_RATIO_GUARD_MIN_ROWS"],
        RATIO_GUARD_MIN_ROWS
    );
    let ratio = MAX_REMOVAL_PERCENT as f64 / 100.0;
    assert_eq!(constants["CLEANUP_MAX_REMOVAL_RATIO"], ratio);

    let temp = tempfile::tempdir().unwrap();
    let min = RATIO_GUARD_MIN_ROWS;
    // Too few rows to judge, exactly half, one more than half; the last with an odd number.
    for (count, missing, is_removed) in [
        (min - 1, min - 2, true),
        (min, min / 2, true),
        (min, min / 2 + 1, false),
        (min + 1, min / 2, true),
        (min + 1, min / 2 + 1, false),
    ] {
        let root = temp.path().join(format!("{count}-{missing}"));
        for index in missing..count {
            touch(&root, &format!("{index}.mkv"));
        }
        let rows = rows((0..count).map(|index| format!("{}/{index}.mkv", text(&root))));
        let plan = plan_cleanup(&DiskFs, text(&root), &rows, count - missing);
        let expected = if is_removed { missing } else { 0 };
        assert_eq!(
            plan.movies.len(),
            expected,
            "{missing} of {count}: {plan:?}"
        );
        assert_eq!(plan.notice.is_none(), is_removed);
    }
}

/// Holds one video, and fails every `stat` below `/m/locked` and of `/locked`.
struct Locked;

impl MediaFs for Locked {
    fn read_dir(&self, dir: &str) -> io::Result<Vec<Entry>> {
        let entry = Entry {
            name: "c.mkv".to_owned(),
            kind: EntryKind::File,
            is_symlink: false,
        };
        Ok(Vec::from_iter((dir == "/m").then_some(entry)))
    }

    fn stat(&self, path: &str) -> io::Result<Stat> {
        let kind = match path {
            "/m" => EntryKind::Dir,
            "/m/c.mkv" => EntryKind::File,
            _ if path.contains("locked") => return Err(io::Error::from_raw_os_error(13)),
            _ => return Err(io::Error::from_raw_os_error(2)),
        };
        Ok(Stat {
            kind,
            id: (0, 0),
            size: 0,
            modified: std::time::SystemTime::UNIX_EPOCH,
        })
    }

    fn read_file(&self, _: &str, _: u64) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::NotFound.into())
    }

    fn is_link(&self, _: &str) -> bool {
        false
    }

    fn file_system(&self, _: &str) -> Option<u64> {
        None
    }

    fn mounts(&self, _: &str) -> Option<Vec<String>> {
        None
    }
}

#[test]
fn unreadable_is_not_missing() {
    let rows = rows(["/m/locked/a.mkv".to_owned(), "/m/b.mkv".to_owned()]);
    assert_eq!(ids(&plan_cleanup(&Locked, "/m", &rows, 1)), [2]);
    for (fs, root, reason) in [
        (
            &Locked as &dyn MediaFs,
            "/locked/",
            "media root is unreadable ([Errno 13] Permission denied: '/locked')",
        ),
        (&DiskFs, "", "media root is missing (mount unavailable?)"),
    ] {
        let plan = plan_cleanup(fs, root, &rows, 1);
        assert_eq!(
            (plan.movies.len(), plan.notice.as_deref()),
            (0, Some(reason))
        );
    }
}

/// Every file is gone after so many looks at one.
struct Drops(AtomicI64);

impl MediaFs for Drops {
    fn read_dir(&self, dir: &str) -> io::Result<Vec<Entry>> {
        DiskFs.read_dir(dir)
    }

    fn stat(&self, path: &str) -> io::Result<Stat> {
        if self.0.fetch_sub(1, Relaxed) <= 0 {
            return Err(io::Error::from_raw_os_error(2));
        }
        DiskFs.stat(path)
    }

    fn read_file(&self, path: &str, limit: u64) -> io::Result<Vec<u8>> {
        DiskFs.read_file(path, limit)
    }

    fn is_link(&self, path: &str) -> bool {
        DiskFs.is_link(path)
    }

    fn file_system(&self, path: &str) -> Option<u64> {
        DiskFs.file_system(path)
    }

    fn mounts(&self, root: &str) -> Option<Vec<String>> {
        DiskFs.mounts(root)
    }
}

#[test]
fn diff_110_a_disk_lost_while_rows_are_checked_removes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let rows = rows((1..=100).map(|index| {
        touch(temp.path(), &format!("{index:03}.mkv"));
        format!("{}/{index:03}.mkv", text(temp.path()))
    }));
    let fs = Drops(AtomicI64::new(0));
    let data_dir = tempfile::tempdir().unwrap();
    // However far the scan gets before the walk, and then after it.
    let (mut lost_early, mut kept) = (0, 0);
    for first in (0..=600).step_by(20) {
        fs.0.store(first, Relaxed);
        let known = known(&fs, text(temp.path()), &rows, data_dir.path());
        for second in (0..=600).step_by(7) {
            fs.0.store(second, Relaxed);
            let plan = conclude(&fs, &mut known.clone(), 100);
            assert!(plan.movies.is_empty(), "{first} and {second}: {plan:?}");
            lost_early += usize::from(!known.missing.is_empty());
            kept += usize::from(plan.notice.is_some());
        }
    }
    // It did stop everywhere, and 600 looks are enough for a whole scan.
    assert!(lost_early > 100 && kept > 100, "{lost_early} {kept}");
    fs.0.store(i64::MAX, Relaxed);
    let mut known = known(&fs, text(temp.path()), &rows, data_dir.path());
    fs.0.store(600, Relaxed);
    assert_eq!(
        conclude(&fs, &mut known, 100),
        CleanupPlan {
            report: CleanupReport {
                rows: 100,
                missing: 0,
                scanned: 100
            },
            ..CleanupPlan::default()
        }
    );
}
