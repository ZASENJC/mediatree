//! Walks media libraries and keeps the database rows in step with the files.

#![forbid(unsafe_code)]

mod cleanup;
mod item;
mod queue;
mod run;
#[cfg(test)]
mod tests;
mod time;
mod walk;

pub use cleanup::{plan_cleanup, CleanupPlan, CleanupReport, MoviePath};
pub use item::{ContentRole, ScannedItem};
pub use queue::{ScanJob, ScanQueue};
pub use run::{scan_library, LibraryStore, ScanSummary, BATCH_SIZE};
pub use walk::{walk_library, Library};
