use std::io;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::Ordering::Relaxed;

use mt_localmeta::{DiskFs, Entry, EntryKind, MediaFs, Stat};
use serde_json::{json, Value};

use super::{golden_file, text, touch};
use mt_store::queries::scan::KnownFile;

use crate::cleanup::{self, CleanupPlan, MAX_REMOVAL_PERCENT, RATIO_GUARD_MIN_ROWS};
use crate::renames::Known;
use crate::walk::Library;

fn rows(paths: impl IntoIterator<Item = String>) -> Vec<KnownFile> {
    (1..)
        .zip(paths)
        .map(|(id, path)| KnownFile { id, path })
        .collect()
}

/// A library that is scanned for the first time since the upgrade.
fn known(fs: &dyn MediaFs, root: &str, rows: &[KnownFile]) -> Known {
    let library = Library {
        media_root: root.to_owned(),
        uses_javdatabase: false,
    };
    let data_dir = tempfile::tempdir().unwrap();
    Known::new(fs, &library, rows.to_vec(), data_dir.path())
}

fn plan_cleanup(fs: &dyn MediaFs, root: &str, rows: &[KnownFile], scanned: usize) -> CleanupPlan {
    cleanup::plan_cleanup(fs, &known(fs, root, rows), scanned)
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
        let (removed, reason) = match plan {
            CleanupPlan::Nothing => (0, None),
            CleanupPlan::Skip { reason } => (0, Some(reason)),
            CleanupPlan::Remove { ids, report, .. } => {
                assert_eq!(ids, (1..=report.missing as i64).collect::<Vec<_>>());
                (ids.len(), None)
            }
        };
        assert_eq!(removed, count("removed"), "{}", case["name"]);
        assert_eq!(json!(reason), case["skipped_reason"], "{}", case["name"]);
        checked += 1;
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
        let is_planned = matches!(&plan, CleanupPlan::Remove { ids, .. } if ids.len() == missing);
        assert_eq!(is_planned, is_removed, "{missing} of {count}: {plan:?}");
        assert_eq!(matches!(plan, CleanupPlan::Skip { .. }), !is_removed);
    }
}

/// Fails every `stat` below `/m/locked`, and of `/locked` itself.
struct Locked;

impl MediaFs for Locked {
    fn read_dir(&self, _: &str) -> io::Result<Vec<Entry>> {
        Ok(Vec::new())
    }

    fn stat(&self, path: &str) -> io::Result<Stat> {
        if path.contains("locked") {
            return Err(io::Error::from_raw_os_error(13));
        }
        if path != "/m" {
            return Err(io::Error::from_raw_os_error(2));
        }
        Ok(Stat {
            kind: EntryKind::Dir,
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
}

#[test]
fn unreadable_is_not_missing() {
    let rows = rows(["/m/locked/a.mkv".to_owned(), "/m/b.mkv".to_owned()]);
    let CleanupPlan::Remove { ids, .. } = plan_cleanup(&Locked, "/m", &rows, 1) else {
        panic!("the missing file must be removed");
    };
    assert_eq!(ids, [2]);
    assert_eq!(
        plan_cleanup(&Locked, "/locked/", &rows, 1),
        CleanupPlan::Skip {
            reason: "media root is unreadable ([Errno 13] Permission denied: '/locked')".to_owned()
        }
    );
    let missing = "media root is missing (mount unavailable?)".to_owned();
    assert_eq!(
        plan_cleanup(&DiskFs, "", &rows, 1),
        CleanupPlan::Skip { reason: missing }
    );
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
}

#[test]
fn diff_110_a_disk_lost_while_rows_are_checked_removes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let rows = rows((1..=100).map(|index| {
        touch(temp.path(), &format!("{index:03}.mkv"));
        format!("{}/{index:03}.mkv", text(temp.path()))
    }));
    let fs = Drops(AtomicI64::new(0));
    // However far the first check gets, and then the second one.
    for first in 0..110 {
        fs.0.store(first, Relaxed);
        let known = known(&fs, text(temp.path()), &rows);
        for second in 0..110 {
            fs.0.store(second, Relaxed);
            let plan = cleanup::plan_cleanup(&fs, &known, 100);
            let is_removed = matches!(plan, CleanupPlan::Remove { .. });
            assert!(!is_removed, "{first} and {second}: {plan:?}");
        }
    }
}
