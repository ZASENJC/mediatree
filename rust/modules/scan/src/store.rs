//! The rows of a library while its lease is held.

use std::sync::atomic::{AtomicUsize, Ordering};

use mt_store::queries::scan::{known_files, movies_in_use};
use mt_store::removed::taken_back;
use sdk::{CommandName, Database, Lease, StorageError, TaskHandle};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use storage_api::args::{
    MoveMovies, MovieMove, RemoveMovies, RemovedFile, RestoreMovies, RestoredFile, UpsertItem,
    UpsertMovies,
};
use storage_api::{ErrorCode, StoragedError};

use crate::cleanup::CleanupReport;
use crate::jobs::ScanError;
use crate::known::Stored;
use crate::run::{LibraryStore, Refused};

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

    /// Runs a command that needs the archive of removed movies.
    async fn archive<T: DeserializeOwned>(
        &self,
        name: CommandName,
        args: impl Serialize,
    ) -> Result<Result<T, Refused>, ScanError> {
        match self.lease.command(name.as_str(), args).await {
            Ok(answer) => Ok(Ok(read(answer.result)?)),
            // The SDK passes on the whole answer as the message.
            Err(StorageError::Rejected { code, message, .. })
                if code == ErrorCode::ArchiveFailed.as_str() =>
            {
                let error = serde_json::from_str::<StoragedError>(&message);
                Ok(Err(Refused(error.map_or(message, |error| error.message))))
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl LibraryStore for LeasedLibrary {
    type Error = ScanError;

    async fn stored(&self, media_root: &str) -> Result<Stored, ScanError> {
        let media_root = media_root.to_owned();
        let stored = self.database.read(move |store| {
            Ok(Stored {
                rows: known_files(store.connection(), &media_root)?,
                in_use: movies_in_use(store.connection())?,
                taken_back: taken_back(store.connection())?,
            })
        });
        Ok(stored.await?)
    }

    async fn move_movies(
        &self,
        media_root: &str,
        moves: Vec<MovieMove>,
    ) -> Result<Vec<i64>, ScanError> {
        let args = MoveMovies {
            media_root: media_root.to_owned(),
            moves,
        };
        let name = CommandName::ScanMoveMovies.as_str();
        let answer = self.lease.command(name, args).await?;
        let Moved { skipped } = read(answer.result)?;
        for skipped in &skipped {
            tracing::info!(
                "Scan: movie {} was not moved: {}",
                skipped.id,
                skipped.reason
            );
        }
        Ok(skipped.into_iter().map(|skipped| skipped.id).collect())
    }

    async fn restore_movies(
        &self,
        media_root: &str,
        movies: Vec<RestoredFile>,
    ) -> Result<Result<usize, Refused>, ScanError> {
        let args = RestoreMovies {
            media_root: media_root.to_owned(),
            movies,
        };
        let answer = self.archive(CommandName::ScanRestoreMovies, args).await?;
        Ok(answer.map(|Restored { restored }| restored.len()))
    }

    async fn upsert_movies(&self, items: Vec<UpsertItem>) -> Result<Vec<i64>, ScanError> {
        let count = items.len();
        let name = CommandName::ScanUpsertMovies.as_str();
        let answer = self.lease.command(name, UpsertMovies { items }).await?;
        let written = self.written.fetch_add(count, Ordering::Relaxed) + count;
        // How many there will be is only known at the end, and `total: 0` says so.
        self.task.progress(json!({ "done": written, "total": 0 }));
        let Upserted { movie_ids } = read(answer.result)?;
        Ok(movie_ids)
    }

    async fn remove_movies(
        &self,
        media_root: &str,
        movies: Vec<RemovedFile>,
        report: CleanupReport,
    ) -> Result<Result<i64, Refused>, ScanError> {
        let mut guard_report = serde_json::Map::new();
        guard_report.insert("rows".to_owned(), report.rows.into());
        guard_report.insert("missing".to_owned(), report.missing.into());
        guard_report.insert("scanned".to_owned(), report.scanned.into());
        let args = RemoveMovies {
            media_root: media_root.to_owned(),
            movies,
            guard_report,
        };
        let answer = self.archive(CommandName::ScanRemoveMovies, args).await?;
        Ok(answer.map(|Removed { removed }| removed))
    }
}

fn read<T: DeserializeOwned>(result: Value) -> Result<T, ScanError> {
    let answer = serde_json::from_value(result);
    answer.map_err(|error| {
        ScanError::Storage(StorageError::Rejected {
            status: 200,
            code: "unexpected_answer".to_owned(),
            message: error.to_string(),
        })
    })
}

#[derive(Deserialize)]
struct Moved {
    skipped: Vec<Skipped>,
}

#[derive(Deserialize)]
struct Skipped {
    id: i64,
    reason: String,
}

#[derive(Deserialize)]
struct Restored {
    restored: Vec<String>,
}

#[derive(Deserialize)]
struct Upserted {
    movie_ids: Vec<i64>,
}

#[derive(Deserialize)]
struct Removed {
    removed: i64,
}
