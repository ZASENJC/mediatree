//! One scan of one library.

use std::future::Future;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;

use mt_localmeta::MediaFs;
use mt_store::queries::scan::KnownFile;
use storage_api::args::{MovieMove, UpsertItem};
use storage_api::MAX_UPSERT_ITEMS;
use tokio::sync::mpsc;
use tokio::task::{spawn_blocking, JoinError};

use crate::cleanup::{plan_cleanup, CleanupPlan, CleanupReport};
use crate::record::{Fingerprint, Snapshot};
use crate::renames::Known;
use crate::walk::{walk_library, Library};

/// Rows per `scan.upsert_movies` command.
pub(crate) const BATCH_SIZE: usize = 200;

/// Batches the walk may prepare ahead of the writer.
const BATCHES_AHEAD: usize = 2;

/// The rows of a library. Writes must run under its lease.
pub(crate) trait LibraryStore {
    type Error: From<JoinError>;

    /// The movies stored for a library.
    fn known_files(
        &self,
        media_root: &str,
    ) -> impl Future<Output = Result<Vec<KnownFile>, Self::Error>> + Send;

    /// Gives rows the new path of their renamed file.
    fn move_movies(
        &self,
        media_root: &str,
        moves: Vec<MovieMove>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Writes one batch; it may be written again by a later scan.
    fn upsert_movies(
        &self,
        items: Vec<UpsertItem>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Removes rows and returns how many there were.
    fn remove_movies(
        &self,
        media_root: &str,
        ids: Vec<i64>,
        report: CleanupReport,
    ) -> impl Future<Output = Result<i64, Self::Error>> + Send;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ScanSummary {
    /// Videos found.
    pub total: usize,
    /// Rows removed because their file is gone.
    pub removed: i64,
    /// Why rows were kept although their files may be gone.
    pub cleanup_skipped: Option<String>,
    /// Files were renamed or deleted meanwhile, which only another scan can sort out.
    pub is_outdated: bool,
}

/// What the walk found besides the rows it sent.
#[derive(Default)]
struct Walked {
    snapshot: Snapshot,
    has_renamed_files: bool,
}

/// Finds renamed files, walks the library and writes its rows in batches, then removes rows
/// without a file.
///
/// Dropping the future cancels the scan: written batches stay, nothing is removed, and a new
/// scan picks up from there because rows are matched by path. `data_dir` is where the files
/// of each library are recorded.
pub(crate) async fn scan_library<S: LibraryStore>(
    store: &S,
    fs: Arc<dyn MediaFs>,
    library: Library,
    data_dir: PathBuf,
) -> Result<ScanSummary, S::Error> {
    let media_root = library.media_root.clone();
    let known = apply_renames(store, &fs, &library, data_dir).await?;

    let (sender, mut batches) = mpsc::channel(BATCHES_AHEAD);
    let walk = spawn_blocking({
        let (fs, known) = (Arc::clone(&fs), Arc::clone(&known));
        move || send_batches(fs.as_ref(), &library, &known, &sender)
    });
    let mut total = 0;
    while let Some(batch) = batches.recv().await {
        let batch: Vec<UpsertItem> = batch;
        total += batch.len();
        store.upsert_movies(batch).await?;
    }
    // A walk that panicked has seen only part of the library.
    let walked = walk.await?;

    let judged = spawn_blocking({
        let known = Arc::clone(&known);
        move || {
            let fs = fs.as_ref();
            let has_lost_files = known.has_lost_files(fs, &walked.snapshot);
            let is_outdated = walked.has_renamed_files || has_lost_files;
            (
                plan_cleanup(fs, &known, total),
                is_outdated,
                walked.snapshot,
            )
        }
    });
    let (plan, is_outdated, walked) = judged.await?;
    let mut summary = ScanSummary {
        total,
        is_outdated,
        ..ScanSummary::default()
    };
    let mut removed = Vec::new();
    match plan {
        CleanupPlan::Nothing => {}
        CleanupPlan::Skip { reason } => summary.cleanup_skipped = Some(reason),
        CleanupPlan::Remove { ids, report, kept } => {
            removed.clone_from(&ids);
            summary.cleanup_skipped = kept;
            summary.removed = store.remove_movies(&media_root, ids, report).await?;
            tracing::info!(
                "Scan cleanup: removed {} deleted files from {media_root}",
                summary.removed
            );
        }
    }
    spawn_blocking(move || known.save(walked, &removed)).await?;
    Ok(summary)
}

/// Reads the rows and gives those of renamed files their new path.
async fn apply_renames<S: LibraryStore>(
    store: &S,
    fs: &Arc<dyn MediaFs>,
    library: &Library,
    data_dir: PathBuf,
) -> Result<Arc<Known>, S::Error> {
    let media_root = &library.media_root;
    let rows = store.known_files(media_root).await?;
    let known = spawn_blocking({
        let (fs, library) = (Arc::clone(fs), library.clone());
        move || Known::new(fs.as_ref(), &library, rows, &data_dir)
    });
    let known = Arc::new(known.await?);
    for moves in known.renames.chunks(MAX_UPSERT_ITEMS) {
        store.move_movies(media_root, moves.to_vec()).await?;
    }
    if !known.renames.is_empty() {
        let count = known.renames.len();
        tracing::info!("Scan: {count} renamed files keep their records in {media_root}");
    }
    Ok(known)
}

fn send_batches(
    fs: &dyn MediaFs,
    library: &Library,
    known: &Known,
    sender: &mpsc::Sender<Vec<UpsertItem>>,
) -> Walked {
    let mut walked = Walked::default();
    let mut batch = Vec::new();
    let mounts = walk_library(fs, library, &mut |item| {
        if let Ok(stat) = fs.stat(&item.path) {
            let file = Fingerprint::of(&stat);
            if known.was_just_renamed(fs, &item.path, file) {
                walked.has_renamed_files = true;
                return ControlFlow::Continue(());
            }
            walked.snapshot.files.insert(item.path.clone(), file);
        }
        batch.push(item);
        if batch.len() < BATCH_SIZE {
            return ControlFlow::Continue(());
        }
        // Fails once the scan was cancelled and nobody receives any more.
        match sender.blocking_send(std::mem::take(&mut batch)) {
            Ok(()) => ControlFlow::Continue(()),
            Err(_) => ControlFlow::Break(()),
        }
    });
    if !batch.is_empty() {
        let _ = sender.blocking_send(batch);
    }
    walked.snapshot.note_mounts(fs, &known.root, mounts);
    walked
}
