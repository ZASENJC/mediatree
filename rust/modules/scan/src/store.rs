//! The rows of a library while its lease is held.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use mt_store::queries::scan::{known_files, KnownFile};
use sdk::{CommandName, Database, Lease, TaskHandle};
use serde_json::json;
use storage_api::args::{
    MoveMovies, MovieMove, RemoveMovies, RemovedFile, UpsertItem, UpsertMovies,
};
use storage_api::MAX_UPSERT_ITEMS;

use crate::cleanup::CleanupReport;
use crate::jobs::ScanError;
use crate::run::LibraryStore;

pub(crate) struct LeasedLibrary {
    lease: Lease,
    database: Database,
    task: TaskHandle,
    written: AtomicUsize,
}

impl LeasedLibrary {
    pub(crate) fn new(lease: Lease, database: Database, task: TaskHandle) -> Self {
        Self {
            lease,
            database,
            task,
            written: AtomicUsize::new(0),
        }
    }
}

impl LibraryStore for LeasedLibrary {
    type Error = ScanError;

    async fn known_files(&self, media_root: &str) -> Result<Vec<KnownFile>, ScanError> {
        let media_root = media_root.to_owned();
        let files = self
            .database
            .read(move |store| known_files(store.connection(), &media_root));
        Ok(files.await?)
    }

    async fn move_movies(&self, media_root: &str, moves: Vec<MovieMove>) -> Result<(), ScanError> {
        let args = MoveMovies {
            media_root: media_root.to_owned(),
            moves,
        };
        let name = CommandName::ScanMoveMovies.as_str();
        self.lease.command(name, args).await?;
        Ok(())
    }

    async fn upsert_movies(&self, items: Vec<UpsertItem>) -> Result<(), ScanError> {
        let count = items.len();
        let name = CommandName::ScanUpsertMovies.as_str();
        self.lease.command(name, UpsertMovies { items }).await?;
        let written = self.written.fetch_add(count, Ordering::Relaxed) + count;
        // How many there will be is only known at the end, and `total: 0` says so.
        self.task.progress(json!({ "done": written, "total": 0 }));
        Ok(())
    }

    async fn remove_movies(
        &self,
        media_root: &str,
        ids: Vec<i64>,
        report: CleanupReport,
    ) -> Result<i64, ScanError> {
        let mut guard_report = serde_json::Map::new();
        guard_report.insert("rows".to_owned(), report.rows.into());
        guard_report.insert("missing".to_owned(), report.missing.into());
        guard_report.insert("scanned".to_owned(), report.scanned.into());
        let ids: HashSet<i64> = ids.into_iter().collect();
        let movies: Vec<_> = self
            .known_files(media_root)
            .await?
            .into_iter()
            .filter(|file| ids.contains(&file.id))
            .map(|KnownFile { id, path }| RemovedFile {
                id,
                path,
                file: None,
            })
            .collect();
        let name = CommandName::ScanRemoveMovies.as_str();
        let mut removed = 0;
        for movies in movies.chunks(MAX_UPSERT_ITEMS) {
            let args = RemoveMovies {
                media_root: media_root.to_owned(),
                movies: movies.to_vec(),
                guard_report: guard_report.clone(),
            };
            let answer = self.lease.command(name, args).await?;
            removed += answer.result["removed"].as_i64().unwrap_or_default();
        }
        Ok(removed)
    }
}
