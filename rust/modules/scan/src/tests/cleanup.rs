use std::io;

use mt_localmeta::{DiskFs, Entry, EntryKind, MediaFs, Stat};
use serde_json::{json, Value};

use super::{golden_file, text, touch};
use mt_store::queries::scan::KnownFile;

use crate::cleanup::{plan_cleanup, CleanupPlan};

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
            &rows,
            usize::try_from(scanned).unwrap(),
        );
        let (removed, reason) = match plan {
            CleanupPlan::Nothing => (0, None),
            CleanupPlan::Skip { reason } => (0, Some(reason)),
            CleanupPlan::Remove { ids, report } => {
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
