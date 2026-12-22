use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mt_localmeta::{DiskFs, Entry, MediaFs, Stat};
use mt_store::queries::scan::KnownFile;
use storage_api::args::{MovieMove, UpsertItem};
use tokio::task::JoinError;

use super::{text, touch};
use crate::cleanup::CleanupReport;
use crate::run::{scan_library, LibraryStore, ScanSummary, BATCH_SIZE};
use crate::walk::Library;

/// Keeps rows by path, as the `movies` table does.
#[derive(Default)]
pub(super) struct Memory {
    pub rows: Mutex<BTreeMap<String, i64>>,
    pub moves: Mutex<Vec<MovieMove>>,
    batches: Mutex<Vec<usize>>,
    next: AtomicI64,
    pub fail_after: Mutex<Option<usize>>,
}

impl Memory {
    pub fn batches(&self) -> usize {
        self.batches.lock().unwrap().len()
    }
}

#[derive(Debug)]
pub(super) struct Failed;

impl From<JoinError> for Failed {
    fn from(_: JoinError) -> Self {
        Self
    }
}

impl LibraryStore for Memory {
    type Error = Failed;

    async fn known_files(&self, _: &str) -> Result<Vec<KnownFile>, Failed> {
        let rows = self.rows.lock().unwrap();
        let rows = rows.iter().map(|(path, id)| KnownFile {
            id: *id,
            path: path.clone(),
        });
        Ok(rows.collect())
    }

    async fn move_movies(&self, _: &str, moves: Vec<MovieMove>) -> Result<(), Failed> {
        let mut rows = self.rows.lock().unwrap();
        for change in &moves {
            let id = rows.remove(&change.from).unwrap();
            assert_eq!(rows.insert(change.to.clone(), id), None);
        }
        self.moves.lock().unwrap().extend(moves);
        Ok(())
    }

    async fn upsert_movies(&self, items: Vec<UpsertItem>) -> Result<(), Failed> {
        let mut batches = self.batches.lock().unwrap();
        if *self.fail_after.lock().unwrap() == Some(batches.len()) {
            return Err(Failed);
        }
        batches.push(items.len());
        let mut rows = self.rows.lock().unwrap();
        for item in items {
            let next = self.next.fetch_add(1, Ordering::Relaxed) + 1;
            rows.entry(item.path).or_insert(next);
        }
        Ok(())
    }

    async fn remove_movies(
        &self,
        _: &str,
        ids: Vec<i64>,
        report: CleanupReport,
    ) -> Result<i64, Failed> {
        assert_eq!(report.missing, ids.len());
        self.rows.lock().unwrap().retain(|_, id| !ids.contains(id));
        Ok(ids.len() as i64)
    }
}

pub(super) fn library(root: &Path) -> Library {
    Library {
        media_root: text(root).to_owned(),
        uses_javdatabase: false,
    }
}

/// Beside the library, so that nothing but the scan changes the media folder.
pub(super) fn data_dir(root: &Path) -> PathBuf {
    let dir = root.with_file_name("data");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) async fn scan(store: &Memory, root: &Path) -> Result<ScanSummary, Failed> {
    scan_library(store, Arc::new(DiskFs), library(root), data_dir(root)).await
}

#[tokio::test]
async fn rescanning_keeps_ids_and_removes_only_gone_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("media");
    for index in 0..450 {
        touch(&root, &format!("Movies/{:02}/{index}.mkv", index % 50));
    }
    let store = Memory::default();
    let summary = scan(&store, &root).await.unwrap();
    assert_eq!((summary.total, summary.removed), (450, 0));
    assert_eq!(*store.batches.lock().unwrap(), [BATCH_SIZE, BATCH_SIZE, 50]);
    let before = store.rows.lock().unwrap().clone();

    std::fs::remove_file(root.join("Movies/07/7.mkv")).unwrap();
    let summary = scan(&store, &root).await.unwrap();
    assert_eq!((summary.total, summary.removed), (449, 1));
    let after = store.rows.lock().unwrap().clone();
    assert!(after.iter().all(|(path, id)| before[path] == *id));

    std::fs::rename(root.join("Movies"), root.join(".unmounted")).unwrap();
    let summary = scan(&store, &root).await.unwrap();
    assert_eq!((summary.total, summary.removed), (0, 0));
    assert!(summary
        .cleanup_skipped
        .unwrap()
        .contains("no media files were found"));
    assert_eq!(*store.rows.lock().unwrap(), after);
}

#[tokio::test]
async fn a_failed_write_ends_the_scan_and_the_next_one_completes_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("media");
    for index in 0..2000 {
        touch(&root, &format!("{index}.mkv"));
    }
    let store = Memory::default();
    *store.fail_after.lock().unwrap() = Some(1);
    // The walk still has batches to send, and must not wait for a receiver forever.
    let ended = tokio::time::timeout(Duration::from_secs(20), scan(&store, &root)).await;
    assert!(ended.unwrap().is_err());
    let before = store.rows.lock().unwrap().clone();
    assert_eq!(before.len(), BATCH_SIZE);

    *store.fail_after.lock().unwrap() = None;
    assert_eq!(scan(&store, &root).await.unwrap().total, 2000);
    let after = store.rows.lock().unwrap();
    assert_eq!(after.len(), 2000);
    assert!(before.iter().all(|(path, id)| after[path] == *id));
}

/// Panics on the second folder it lists.
struct Panics;

impl MediaFs for Panics {
    fn read_dir(&self, dir: &str) -> io::Result<Vec<Entry>> {
        assert!(!dir.ends_with("/b"), "broken folder");
        DiskFs.read_dir(dir)
    }

    fn stat(&self, path: &str) -> io::Result<Stat> {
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

#[tokio::test]
async fn an_incomplete_walk_removes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("media");
    touch(&root, "a/a.mkv");
    touch(&root, "b/b.mkv");
    let store = Memory::default();
    let gone = format!("{}/gone.mkv", text(&root));
    store.rows.lock().unwrap().insert(gone.clone(), 1);
    let data_dir = data_dir(&root);
    let result = scan_library(&store, Arc::new(Panics), library(&root), data_dir).await;
    assert!(result.is_err());
    assert!(store.rows.lock().unwrap().contains_key(&gone));
}
