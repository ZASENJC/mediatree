//! One scan of one library.

use std::collections::HashSet;
use std::future::Future;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;

use mt_localmeta::MediaFs;
use mt_store::queries::scan::KnownFile;
use storage_api::args::{MovieMove, RemovedFile, RestoredFile, UpsertItem};
use storage_api::MAX_UPSERT_ITEMS;
use tokio::sync::mpsc;
use tokio::task::{spawn_blocking, JoinError};

use crate::cleanup::{conclude, CleanupPlan, CleanupReport};
use crate::known::Known;
use crate::pairing::{requests, Changes, Files};
use crate::record::fingerprint;
use crate::walk::{walk_library, Library};

/// Rows per `scan.upsert_movies` command.
pub(crate) const BATCH_SIZE: usize = 200;

/// Batches the walk may prepare ahead of the writer.
const BATCHES_AHEAD: usize = 2;

/// Why rows were not removed, in words for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused(pub String);

/// The rows of a library. Writes must run under its lease.
pub(crate) trait LibraryStore {
    type Error: From<JoinError>;

    /// The movies stored for a library.
    fn known_files(
        &self,
        media_root: &str,
    ) -> impl Future<Output = Result<Vec<KnownFile>, Self::Error>> + Send;

    /// Gives rows the new path of their renamed file. Returns the ids of those that stay
    /// where they are.
    fn move_movies(
        &self,
        media_root: &str,
        moves: Vec<MovieMove>,
    ) -> impl Future<Output = Result<Vec<i64>, Self::Error>> + Send;

    /// Brings back removed rows whose file is there again, and returns how many.
    fn restore_movies(
        &self,
        media_root: &str,
        movies: Vec<RestoredFile>,
    ) -> impl Future<Output = Result<usize, Self::Error>> + Send;

    /// Writes one batch; it may be written again by a later scan. Returns the ids.
    fn upsert_movies(
        &self,
        items: Vec<UpsertItem>,
    ) -> impl Future<Output = Result<Vec<i64>, Self::Error>> + Send;

    /// Puts rows away and returns how many there were.
    fn remove_movies(
        &self,
        media_root: &str,
        movies: Vec<RemovedFile>,
        report: CleanupReport,
    ) -> impl Future<Output = Result<Result<i64, Refused>, Self::Error>> + Send;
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
    files: Files,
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
    let mut summary = ScanSummary::default();
    let known = prepare(store, &fs, &library, data_dir, &mut summary).await?;

    let (sender, mut batches) = mpsc::channel(BATCHES_AHEAD);
    let walk = spawn_blocking({
        let (fs, known) = (Arc::clone(&fs), Arc::clone(&known));
        move || send_batches(fs.as_ref(), &library, &known, &sender)
    });
    let mut written = Vec::new();
    while let Some(batch) = batches.recv().await {
        let batch: Vec<UpsertItem> = batch;
        let paths: Vec<_> = batch.iter().map(|item| item.path.clone()).collect();
        let ids = store.upsert_movies(batch).await?;
        written.extend(ids.into_iter().zip(paths));
    }
    // A walk that panicked has seen only part of the library.
    let walked = walk.await?;
    summary.total = written.len();
    summary.is_outdated = walked.has_renamed_files;

    let (plan, is_outdated) = spawn_blocking(move || {
        // The walk is over, so nobody else has it.
        let mut known = Arc::unwrap_or_clone(known);
        conclude(fs.as_ref(), &mut known, &walked.files, &written)
    })
    .await?;
    summary.is_outdated |= is_outdated;
    summary.add_notice(plan.notice.clone());
    remove(store, &media_root, plan, &mut summary).await?;
    Ok(summary)
}

impl ScanSummary {
    fn add_notice(&mut self, notice: Option<String>) {
        let notices: Vec<_> = self
            .cleanup_skipped
            .take()
            .into_iter()
            .chain(notice)
            .collect();
        self.cleanup_skipped = (!notices.is_empty()).then(|| notices.join(" "));
    }
}

/// Removes rows until the archive refuses some. Returns whether all of them are gone.
async fn remove<S: LibraryStore>(
    store: &S,
    media_root: &str,
    plan: CleanupPlan,
    summary: &mut ScanSummary,
) -> Result<bool, S::Error> {
    for movies in plan.movies.chunks(MAX_UPSERT_ITEMS) {
        let removed = store.remove_movies(media_root, movies.to_vec(), plan.report);
        match removed.await? {
            Ok(removed) => {
                summary.removed += removed;
                tracing::info!("Scan cleanup: removed {removed} deleted files from {media_root}");
            }
            Err(Refused(reason)) => {
                tracing::warn!("Scan cleanup stopped for {media_root}: {reason}");
                summary.add_notice(Some(reason));
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Reads the rows, gives those of renamed files their new path and brings back removed ones.
async fn prepare<S: LibraryStore>(
    store: &S,
    fs: &Arc<dyn MediaFs>,
    library: &Library,
    data_dir: PathBuf,
    summary: &mut ScanSummary,
) -> Result<Arc<Known>, S::Error> {
    let media_root = &library.media_root;
    let rows = store.known_files(media_root).await?;
    let found = spawn_blocking({
        let (fs, library) = (Arc::clone(fs), library.clone());
        move || Known::new(fs.as_ref(), &library, rows, &data_dir)
    });
    let (mut known, changes) = found.await?;
    let Changes {
        displaced,
        moves,
        restores,
    } = changes;
    let mut has_room = displaced.is_empty();
    if known.distrust.is_none() && !has_room {
        let plan = CleanupPlan {
            movies: known.to_remove(&displaced),
            report: CleanupReport {
                rows: known.rows.len(),
                missing: displaced.len(),
                scanned: 0,
            },
            notice: None,
        };
        has_room = remove(store, media_root, plan, summary).await?;
    }
    let mut stuck: HashSet<i64> = moves.iter().map(|change| change.id).collect();
    for request in requests(&moves) {
        let ids: Vec<_> = request.iter().map(|change| change.id).collect();
        let refused = store.move_movies(media_root, request).await?;
        for id in ids.iter().filter(|id| !refused.contains(id)) {
            stuck.remove(id);
        }
    }
    if !moves.is_empty() {
        let (count, left) = (moves.len() - stuck.len(), stuck.len());
        tracing::info!(
            "Scan: {count} renamed files keep their records in {media_root}, {left} could not"
        );
    }
    if !has_room {
        stuck.extend(displaced.iter().map(|row| row.id));
    }
    for movies in restores.chunks(MAX_UPSERT_ITEMS) {
        let restored = store.restore_movies(media_root, movies.to_vec()).await?;
        tracing::info!("Scan: brought back {restored} removed records in {media_root}");
    }
    let fs = Arc::clone(fs);
    let noted = spawn_blocking(move || {
        known.note_moves(fs.as_ref(), &moves, stuck);
        known.note_missing(fs.as_ref());
        known
    });
    Ok(Arc::new(noted.await?))
}

fn send_batches(
    fs: &dyn MediaFs,
    library: &Library,
    known: &Known,
    sender: &mpsc::Sender<Vec<UpsertItem>>,
) -> Walked {
    let mut walked = Walked::default();
    let mut batch = Vec::new();
    walk_library(fs, library, &mut |item| {
        if let Ok(stat) = fs.stat(&item.path) {
            let file = fingerprint(&stat);
            if known.is_for_next_scan(fs, &item.path, &file) {
                walked.has_renamed_files = true;
                return ControlFlow::Continue(());
            }
            walked.files.insert(item.path.clone(), file);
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
    walked
}
