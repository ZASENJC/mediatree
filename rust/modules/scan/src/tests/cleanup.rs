use std::io;

use mt_localmeta::{DiskFs, Entry, EntryKind, MediaFs, Stat};
use serde_json::{json, Value};

use super::{golden_file, text, touch};
use mt_store::queries::scan::KnownFile;

use crate::cleanup::{
    plan_cleanup, CleanupPlan, MAX_REMOVAL_PERCENT, OFFLINE_MIN_ROWS, RATIO_GUARD_MIN_ROWS,
};

fn rows(paths: impl IntoIterator<Item = String>) -> Vec<KnownFile> {
    (1..)
        .zip(paths)
        .map(|(id, path)| KnownFile { id, path })
        .collect()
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
            rows.len(),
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
        let plan = plan_cleanup(&DiskFs, text(&root), count, &rows, count - missing);
        let is_planned = matches!(&plan, CleanupPlan::Remove { ids, .. } if ids.len() == missing);
        assert_eq!(is_planned, is_removed, "{missing} of {count}: {plan:?}");
        assert_eq!(matches!(plan, CleanupPlan::Skip { .. }), !is_removed);
    }
}

/// Rows `<folder>/<index>.mkv`, none of which has a file.
fn gone(root: &std::path::Path, folders: &[(&str, usize)]) -> Vec<KnownFile> {
    let paths = folders.iter().flat_map(|(folder, count)| {
        (0..*count).map(move |index| format!("{}/{folder}/{index}.mkv", text(root)))
    });
    rows(paths)
}

#[test]
fn diff_110_rows_below_an_empty_folder_stay() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for folder in ["nas/usb", "few", "emptied", "left"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    touch(root, "left/poster.jpg");
    let min = OFFLINE_MIN_ROWS;
    // One row too few, a folder that is not empty, and one that is gone as well.
    let removed = [("few/Show", min - 1), ("left", min), ("deleted/Show", min)];
    let removed_rows = 3 * min - 1;
    let known = 1000;

    let missing = gone(root, &removed);
    let plan = plan_cleanup(&DiskFs, text(root), known, &missing, 1);
    let CleanupPlan::Remove { ids, kept, .. } = plan else {
        panic!("{plan:?}");
    };
    assert_eq!((ids.len(), kept), (removed_rows, None));

    // The rows of a mount count together, whatever folders they were in.
    let mut offline = vec![("nas/usb/A/S1", min / 2), ("nas/usb/B", min / 2)];
    let missing = gone(root, &offline);
    let plan = plan_cleanup(&DiskFs, text(root), known, &missing, 1);
    let CleanupPlan::Skip { reason } = plan else {
        panic!("{plan:?}");
    };
    let folder = |name: &str| format!("“{}/{name}”", text(root));
    let expected = format!(
        "{}是空的，里面原有的 20 条影片记录没有删除。如果是磁盘掉线，恢复后重新扫描即可；\
         如果确实清空了，请把空文件夹也删掉，再扫描一次。",
        folder("nas/usb")
    );
    assert_eq!(reason, expected);

    // Everything else is still cleaned up.
    offline.push(("emptied", min));
    offline.extend(removed);
    let missing = gone(root, &offline);
    let plan = plan_cleanup(&DiskFs, text(root), known, &missing, 1);
    let CleanupPlan::Remove { ids, report, kept } = plan else {
        panic!("{plan:?}");
    };
    let expected: Vec<_> = missing[2 * min..].iter().map(|row| row.id).collect();
    assert_eq!((&ids, report.missing), (&expected, removed_rows));
    let named = format!(
        "{}、{}是空的，里面原有的 40 条",
        folder("emptied"),
        folder("nas/usb")
    );
    assert!(kept.unwrap().starts_with(&named));

    // The user deletes the empty folder.
    std::fs::remove_dir(root.join("emptied")).unwrap();
    let missing = gone(root, &[("emptied", min)]);
    let plan = plan_cleanup(&DiskFs, text(root), known, &missing, 1);
    assert!(matches!(plan, CleanupPlan::Remove { ids, kept: None, .. } if ids.len() == min));
}

#[test]
fn diff_110_the_half_that_may_go_is_half_of_what_is_online() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir(root.join("nas")).unwrap();
    // 100 rows, 60 of them offline: 20 of the other 40 may go, 21 may not.
    for (missing, is_removed) in [(20, true), (21, false)] {
        let missing = gone(root, &[("nas", 60), ("deleted", missing)]);
        let plan = plan_cleanup(&DiskFs, text(root), 100, &missing, 1);
        match plan {
            CleanupPlan::Remove { ids, kept, .. } => {
                assert!(is_removed && ids.len() == 20 && kept.is_some());
            }
            CleanupPlan::Skip { reason } => {
                assert!(!is_removed && reason.contains("60 条影片记录"), "{reason}");
                assert!(
                    reason.contains("21 of 40 files disappeared at once"),
                    "{reason}"
                );
            }
            CleanupPlan::Nothing => panic!(),
        }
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
}

#[test]
fn unreadable_is_not_missing() {
    let rows = rows(["/m/locked/a.mkv".to_owned(), "/m/b.mkv".to_owned()]);
    let CleanupPlan::Remove { ids, .. } = plan_cleanup(&Locked, "/m", 2, &rows, 1) else {
        panic!("the missing file must be removed");
    };
    assert_eq!(ids, [2]);
    assert_eq!(
        plan_cleanup(&Locked, "/locked/", 2, &rows, 1),
        CleanupPlan::Skip {
            reason: "media root is unreadable ([Errno 13] Permission denied: '/locked')".to_owned()
        }
    );
    let missing = "media root is missing (mount unavailable?)".to_owned();
    assert_eq!(
        plan_cleanup(&DiskFs, "", 2, &rows, 1),
        CleanupPlan::Skip { reason: missing }
    );
}
