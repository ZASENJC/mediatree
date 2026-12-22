//! One scan of one library.

use std::future::Future;
use std::ops::ControlFlow;
use std::sync::Arc;

use mt_localmeta::MediaFs;
use mt_store::queries::scan::KnownFile;
use storage_api::args::UpsertItem;
use tokio::sync::mpsc;
use tokio::task::{spawn_blocking, JoinError};

use crate::cleanup::{plan_cleanup, CleanupPlan, CleanupReport};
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
    /// Why nothing was removed although files may be gone.
    pub cleanup_skipped: Option<String>,
}

/// Walks a library, writes its rows in batches, then removes rows without a file.
///
/// Dropping the future cancels the scan: written batches stay, nothing is removed, and a new
/// scan picks up from there because rows are matched by path.
pub(crate) async fn scan_library<S: LibraryStore>(
    store: &S,
    fs: Arc<dyn MediaFs>,
    library: Library,
) -> Result<ScanSummary, S::Error> {
    let media_root = library.media_root.clone();
    let (sender, mut batches) = mpsc::channel(BATCHES_AHEAD);
    let walk = spawn_blocking({
        let fs = Arc::clone(&fs);
        move || send_batches(fs.as_ref(), &library, &sender)
    });
    let mut total = 0;
    while let Some(batch) = batches.recv().await {
        let batch: Vec<UpsertItem> = batch;
        total += batch.len();
        store.upsert_movies(batch).await?;
    }
    // A walk that panicked has seen only part of the library.
    walk.await?;

    let rows = store.known_files(&media_root).await?;
    let plan = spawn_blocking({
        let media_root = media_root.clone();
        move || plan_cleanup(fs.as_ref(), &media_root, &rows, total)
    })
    .await?;
    let mut summary = ScanSummary {
        total,
        ..ScanSummary::default()
    };
    match plan {
        CleanupPlan::Nothing => {}
        CleanupPlan::Skip { reason } => summary.cleanup_skipped = Some(reason),
        CleanupPlan::Remove { ids, report } => {
            summary.removed = store.remove_movies(&media_root, ids, report).await?;
            tracing::info!(
                "Scan cleanup: removed {} deleted files from {media_root}",
                summary.removed
            );
        }
    }
    Ok(summary)
}

fn send_batches(fs: &dyn MediaFs, library: &Library, sender: &mpsc::Sender<Vec<UpsertItem>>) {
    let mut batch = Vec::new();
    walk_library(fs, library, &mut |item| {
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
}
