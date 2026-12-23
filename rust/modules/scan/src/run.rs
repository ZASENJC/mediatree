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

use crate::cleanup::{conclude, CleanupReport};
use crate::known::{Distrust, Known, Stored};
use crate::offline::is_not_found;
use crate::pairing::{requests, Changes, Files};
use crate::record::fingerprint;
use crate::walk::{walk_library, Library};

/// Rows per `scan.upsert_movies` command.
pub(crate) const BATCH_SIZE: usize = 200;

/// Batches the walk may prepare ahead of the writer.
const BATCHES_AHEAD: usize = 2;

/// Why rows were not removed or brought back, in words for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused(pub String);

/// The rows of a library. Writes must run under its lease.
pub(crate) trait LibraryStore {
    type Error: From<JoinError>;

    /// The movies stored for a library.
    fn stored(&self, media_root: &str) -> impl Future<Output = Result<Stored, Self::Error>> + Send;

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
    ) -> impl Future<Output = Result<Result<usize, Refused>, Self::Error>> + Send;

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
/// of each library are recorded, and `now` is in seconds since 1970.
pub(crate) async fn scan_library<S: LibraryStore>(
    store: &S,
    fs: Arc<dyn MediaFs>,
    library: Library,
    data_dir: PathBuf,
    now: i64,
) -> Result<ScanSummary, S::Error> {
    let media_root = library.media_root.clone();
    let mut summary = ScanSummary::default();
    let stored = store.stored(&media_root).await?;
    let found = spawn_blocking({
        let (fs, library) = (Arc::clone(&fs), library.clone());
        move || {
            let (mut known, changes) = Known::new(fs.as_ref(), &library, &stored, &data_dir, now);
            known.note_plan(&changes);
            (known, changes)
        }
    });
    let (known, changes) = found.await?;
    let known = prepare(store, &fs, &media_root, known, changes, &mut summary).await?;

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
    remove(store, &media_root, &plan.movies, plan.report, &mut summary).await?;
    Ok(summary)
}

impl ScanSummary {
    fn add_notice(&mut self, notice: Option<String>) {
        let Some(notice) = notice else { return };
        let notices = self.cleanup_skipped.get_or_insert_default();
        if notices.contains(&notice) {
            return;
        }
        if !notices.is_empty() {
            notices.push(' ');
        }
        notices.push_str(&notice);
    }
}

/// Removes rows until the archive refuses some. Returns whether all of them are gone.
async fn remove<S: LibraryStore>(
    store: &S,
    media_root: &str,
    movies: &[RemovedFile],
    report: CleanupReport,
    summary: &mut ScanSummary,
) -> Result<bool, S::Error> {
    for movies in movies.chunks(MAX_UPSERT_ITEMS) {
        let removed = store.remove_movies(media_root, movies.to_vec(), report);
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

/// Gives the rows of renamed files their new path and brings back removed ones.
async fn prepare<S: LibraryStore>(
    store: &S,
    fs: &Arc<dyn MediaFs>,
    media_root: &str,
    known: Known,
    changes: Changes,
    summary: &mut ScanSummary,
) -> Result<Arc<Known>, S::Error> {
    let mut rows = Rows {
        store,
        media_root,
        known,
        summary,
        moved: Vec::new(),
        removed: HashSet::new(),
        stuck: Vec::new(),
    };
    rows.change(changes).await?;
    let Rows {
        mut known,
        moved,
        removed,
        stuck,
        ..
    } = rows;
    let fs = Arc::clone(fs);
    let noted = spawn_blocking(move || {
        known.note_changes(fs.as_ref(), &moved, &removed, stuck);
        known.note_missing(fs.as_ref());
        known
    });
    Ok(Arc::new(noted.await?))
}

/// The rows of a library while they are changed.
struct Rows<'a, S> {
    store: &'a S,
    media_root: &'a str,
    known: Known,
    summary: &'a mut ScanSummary,
    moved: Vec<MovieMove>,
    removed: HashSet<i64>,
    /// Rows that should have moved or gone, and could not.
    stuck: Vec<KnownFile>,
}

impl<S: LibraryStore> Rows<'_, S> {
    async fn change(&mut self, changes: Changes) -> Result<(), S::Error> {
        let refused = self.relocate(changes.merges).await?;
        let spare = refused.into_iter().map(|(row, to)| (row, Some(to)));
        self.remove(changes.displaced.into_iter().chain(spare).collect())
            .await?;

        let refused = self.relocate(changes.moves).await?;
        self.stuck.extend(refused.into_iter().map(|(row, _)| row));
        self.restore(&changes.restores).await
    }

    /// Returns the rows that could not move, and where they should have gone.
    async fn relocate(
        &mut self,
        moves: Vec<MovieMove>,
    ) -> Result<Vec<(KnownFile, String)>, S::Error> {
        let mut skipped: HashSet<i64> = moves.iter().map(|change| change.id).collect();
        for request in requests(&moves) {
            let ids: Vec<_> = request.iter().map(|change| change.id).collect();
            let refused = self.store.move_movies(self.media_root, request).await?;
            for id in ids.iter().filter(|id| !refused.contains(id)) {
                skipped.remove(id);
            }
        }
        if !moves.is_empty() {
            tracing::info!(
                "Scan: {} renamed files keep their records in {}, {} could not",
                moves.len() - skipped.len(),
                self.media_root,
                skipped.len()
            );
        }
        let (refused, moved): (Vec<_>, Vec<_>) = moves
            .into_iter()
            .partition(|change| skipped.contains(&change.id));
        self.moved.extend(moved);
        let refused = refused.into_iter().map(|change| {
            let (id, path) = (change.id, change.from);
            (KnownFile { id, path }, change.to)
        });
        Ok(refused.collect())
    }

    /// Removes rows, each with the path of the row that gets its progress.
    async fn remove(&mut self, rows: Vec<(KnownFile, Option<String>)>) -> Result<(), S::Error> {
        let movies = rows.iter();
        let movies: Vec<_> = movies
            .map(|(row, heir)| self.known.to_remove(row, heir.as_deref()))
            .collect();
        let report = CleanupReport {
            rows: self.known.rows.len(),
            missing: rows.len(),
            scanned: 0,
        };
        // These rows make way for others. How long their file has been gone does not matter.
        let is_allowed = matches!(self.known.distrust, None | Some(Distrust::Clock));
        let is_done = is_allowed
            && remove(self.store, self.media_root, &movies, report, self.summary).await?;
        if is_done {
            self.removed.extend(rows.iter().map(|(row, _)| row.id));
        } else {
            self.stuck.extend(rows.into_iter().map(|(row, _)| row));
        }
        Ok(())
    }

    async fn restore(&mut self, movies: &[RestoredFile]) -> Result<(), S::Error> {
        let mut requests = movies.chunks(MAX_UPSERT_ITEMS);
        while let Some(movies) = requests.next() {
            let restored = self.store.restore_movies(self.media_root, movies.to_vec());
            match restored.await? {
                Ok(restored) => tracing::info!(
                    "Scan: brought back {restored} removed records in {}",
                    self.media_root
                ),
                Err(Refused(reason)) => {
                    let media_root = self.media_root;
                    tracing::warn!("Scan: no records brought back in {media_root}: {reason}");
                    self.summary.add_notice(Some(reason));
                    let rest = movies.iter().chain(requests.flatten());
                    let there = rest.filter_map(|file| file.replaces.as_ref());
                    self.stuck.extend(there.map(|row| KnownFile {
                        id: row.id,
                        path: row.path.clone(),
                    }));
                    break;
                }
            }
        }
        Ok(())
    }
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
        match fs.stat(&item.path) {
            Ok(stat) => {
                let file = fingerprint(&stat);
                if known.is_for_next_scan(fs, &item.path, &file, stat.links > 1) {
                    walked.has_renamed_files = true;
                    return ControlFlow::Continue(());
                }
                walked.has_renamed_files |= known.is_replaced(fs, &item.path, &file);
                walked.files.insert(item.path.clone(), file);
            }
            Err(error) if is_not_found(&error) => {
                walked.has_renamed_files = true;
                return ControlFlow::Continue(());
            }
            Err(_) => {}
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
