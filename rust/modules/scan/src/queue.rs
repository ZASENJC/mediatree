//! Which library scan runs next.

use std::collections::{HashMap, VecDeque};

/// A scan to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanJob {
    pub media_root: String,
    /// What asked for it; a follow-up for changes seen during a scan is `queued`.
    pub trigger: String,
}

/// Runs a few libraries at a time and each at most once at a time, without losing a request.
///
/// Requests for a library that is already running or waiting are merged into one more scan.
#[derive(Debug)]
pub struct ScanQueue {
    limit: usize,
    /// Running libraries, and whether each must be scanned again afterwards.
    running: HashMap<String, bool>,
    waiting: VecDeque<ScanJob>,
}

impl ScanQueue {
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            running: HashMap::new(),
            waiting: VecDeque::new(),
        }
    }

    /// Returns the job when it can start now. Call [`Self::finished`] when it ends.
    pub fn request(&mut self, media_root: &str, trigger: &str) -> Option<ScanJob> {
        if let Some(again) = self.running.get_mut(media_root) {
            *again = true;
            return None;
        }
        if self.waiting.iter().all(|job| job.media_root != media_root) {
            self.waiting.push_back(ScanJob {
                media_root: media_root.to_owned(),
                trigger: trigger.to_owned(),
            });
        }
        self.start_next()
    }

    /// Frees a library's slot, however its scan ended, and returns the next job.
    pub fn finished(&mut self, media_root: &str) -> Option<ScanJob> {
        if self.running.remove(media_root) == Some(true) {
            self.waiting.push_back(ScanJob {
                media_root: media_root.to_owned(),
                trigger: "queued".to_owned(),
            });
        }
        self.start_next()
    }

    /// Drops the scans a library is still waiting for; a running one is not affected.
    pub fn forget(&mut self, media_root: &str) {
        self.waiting.retain(|job| job.media_root != media_root);
        if let Some(again) = self.running.get_mut(media_root) {
            *again = false;
        }
    }

    fn start_next(&mut self) -> Option<ScanJob> {
        if self.running.len() >= self.limit {
            return None;
        }
        let job = self.waiting.pop_front()?;
        self.running.insert(job.media_root.clone(), false);
        Some(job)
    }
}
