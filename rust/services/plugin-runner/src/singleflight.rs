//! Single-flight: de-duplicate identical in-flight requests.
//!
//! This replaces Python's `_task_cache` (`scrapers/base.py:81-83,156-179`), with
//! the differences the card calls out:
//!
//! 1. **Namespaced by plugin.** Python's key is `(scraper.name, *key_parts)` but
//!    the cache is one module-level dict shared by every scraper in the process.
//!    Here the key carries the plugin id (`<plugin>\u{1f}<key>`), and each plugin
//!    process owns its own table, so two sources asking the same question can
//!    never share an answer.
//! 2. **No result caching.** An entry exists only while its computation is in
//!    flight and is dropped the moment it completes, exactly like Python's
//!    `task.done()` cleanup — a later identical call hits the upstream again
//!    (`base.py` is a de-duplicator, not a cache; the cache is `cache-*`).
//!
//! Implementation: one [`tokio::sync::OnceCell`] per key. `get_or_init` runs the
//! factory on exactly one caller and parks the rest on the same cell, which is
//! the whole of single-flight — no hand-rolled waiter bookkeeping to get wrong.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use tokio::sync::OnceCell;

/// The maximum number of tracked keys, matching `_MAX_TASK_CACHE_SIZE = 256`
/// (`base.py:83`). Python evicts only finished entries when it is exceeded; the
/// same rule applies here, so a burst of *in-flight* keys can temporarily exceed
/// it — dropping an in-flight entry would let a second caller start a duplicate
/// request, the exact thing single-flight exists to prevent.
pub const MAX_ENTRIES: usize = 256;

/// What a waiting caller gets back. Strings keep this module independent of the
/// WIT value types; the runtime converts them.
pub type SharedResult = Result<String, String>;

type Cell = Arc<OnceCell<SharedResult>>;

/// Per-plugin single-flight table.
#[derive(Debug)]
pub struct SingleFlight {
    plugin: String,
    entries: Mutex<HashMap<String, Cell>>,
}

impl SingleFlight {
    pub fn new(plugin: impl Into<String>) -> Self {
        Self {
            plugin: plugin.into(),
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The plugin this table belongs to.
    pub fn plugin(&self) -> &str {
        &self.plugin
    }

    /// The fully namespaced key: `<plugin>\u{1f}<key>`. The unit separator keeps
    /// a plugin id or key from being able to fabricate another plugin's entry.
    pub fn namespaced(&self, key: &str) -> String {
        format!("{}\u{1f}{key}", self.plugin)
    }

    /// Number of tracked keys (pending + not yet reaped), for assertions.
    pub fn len(&self) -> usize {
        self.entries.lock().expect("inflight lock poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many entries are still pending.
    pub fn pending(&self) -> usize {
        self.entries
            .lock()
            .expect("inflight lock poisoned")
            .values()
            .filter(|cell| !cell.initialized())
            .count()
    }

    /// Run `factory` once per key and share its result with every concurrent
    /// caller.
    ///
    /// The entry is reaped when its computation settles, so the table only ever
    /// holds what is currently in flight (plus anything a burst pushed past the
    /// cap that had no finished entry to evict).
    pub async fn run<F, Fut>(self: &Arc<Self>, key: &str, factory: F) -> SharedResult
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = SharedResult>,
    {
        let namespaced = self.namespaced(key);
        let cell = {
            let mut entries = self.entries.lock().expect("inflight lock poisoned");
            if !entries.contains_key(&namespaced) {
                Self::evict_finished(&mut entries);
            }
            Arc::clone(
                entries
                    .entry(namespaced.clone())
                    .or_insert_with(|| Arc::new(OnceCell::new())),
            )
        };

        let result = cell.get_or_init(factory).await.clone();
        // Reap once this caller is done. A caller that is still parked on the
        // same cell keeps a strong reference and therefore keeps reading the
        // same answer; only *new* callers start a fresh computation.
        {
            let mut entries = self.entries.lock().expect("inflight lock poisoned");
            if entries
                .get(&namespaced)
                .is_some_and(|stored| Arc::ptr_eq(stored, &cell) && cell.initialized())
            {
                entries.remove(&namespaced);
            }
        }
        result
    }

    /// Drop finished entries until there is room. Pending entries are kept.
    fn evict_finished(entries: &mut HashMap<String, Cell>) {
        if entries.len() < MAX_ENTRIES {
            return;
        }
        entries.retain(|_, cell| !cell.initialized());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// A factory counter plus a small delay, so two callers really overlap and
    /// single-flight has something to merge.
    async fn overlapping(
        table: &Arc<SingleFlight>,
        counter: &Arc<AtomicUsize>,
        key: &str,
    ) -> SharedResult {
        let counter_inner = Arc::clone(counter);
        table
            .run(key, move || async move {
                let call = counter_inner.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok(format!("value-from-call-{call}"))
            })
            .await
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_computation() {
        let table = Arc::new(SingleFlight::new("tmdb"));
        let counter = Arc::new(AtomicUsize::new(0));
        let (left, right) = tokio::join!(
            overlapping(&table, &counter, "detail:603"),
            overlapping(&table, &counter, "detail:603"),
        );
        assert_eq!(
            counter.load(Ordering::SeqCst),
            1,
            "exactly one upstream call"
        );
        assert_eq!(left.expect("ok"), right.expect("ok"));
        assert!(
            table.is_empty(),
            "the entry is reaped once every caller has the result"
        );
    }

    #[tokio::test]
    async fn a_second_call_after_completion_starts_a_new_computation() {
        let table = Arc::new(SingleFlight::new("tmdb"));
        let counter = Arc::new(AtomicUsize::new(0));
        let first = overlapping(&table, &counter, "search:x").await.expect("ok");
        let second = overlapping(&table, &counter, "search:x").await.expect("ok");
        assert_eq!(counter.load(Ordering::SeqCst), 2);
        assert_ne!(first, second, "single-flight is not a result cache");
    }

    #[tokio::test]
    async fn two_plugins_do_not_share_a_key() {
        let tmdb = Arc::new(SingleFlight::new("tmdb"));
        let bangumi = Arc::new(SingleFlight::new("bangumi"));
        let tmdb_calls = Arc::new(AtomicUsize::new(0));
        let bangumi_calls = Arc::new(AtomicUsize::new(0));

        // The factories return different values so a merged answer would be
        // visible: `overlapping` numbers its results from a shared counter, which
        // would collide at "call 0" on both sides.
        let tmdb_task = {
            let table = Arc::clone(&tmdb);
            let counter = Arc::clone(&tmdb_calls);
            async move {
                table
                    .run("search:same-query", move || async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Ok("tmdb-answer".to_string())
                    })
                    .await
            }
        };
        let bangumi_task = {
            let table = Arc::clone(&bangumi);
            let counter = Arc::clone(&bangumi_calls);
            async move {
                table
                    .run("search:same-query", move || async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Ok("bangumi-answer".to_string())
                    })
                    .await
            }
        };
        let (a, b) = tokio::join!(tmdb_task, bangumi_task);

        assert_eq!(tmdb_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            bangumi_calls.load(Ordering::SeqCst),
            1,
            "a same-key call in another plugin is its own computation"
        );
        let (a, b) = (a.expect("ok"), b.expect("ok"));
        assert_eq!(a, "tmdb-answer");
        assert_eq!(
            b, "bangumi-answer",
            "the two plugins must not share a computation, even for the same key"
        );
        assert_ne!(a, b);
        // Even if both shared one table object, the namespacing would separate
        // them — the id is part of the key, not just of the map.
        assert_ne!(
            SingleFlight::new("tmdb").namespaced("search:same-query"),
            SingleFlight::new("bangumi").namespaced("search:same-query")
        );
    }

    #[tokio::test]
    async fn different_keys_do_not_merge() {
        let table = Arc::new(SingleFlight::new("tmdb"));
        let counter = Arc::new(AtomicUsize::new(0));
        let (left, right) = tokio::join!(
            overlapping(&table, &counter, "detail:603"),
            overlapping(&table, &counter, "detail:604"),
        );
        assert_eq!(counter.load(Ordering::SeqCst), 2);
        assert_ne!(left.expect("ok"), right.expect("ok"));
    }

    #[tokio::test]
    async fn finished_entries_do_not_accumulate() {
        let table = Arc::new(SingleFlight::new("tmdb"));
        let mut handles = Vec::new();
        for index in 0..MAX_ENTRIES + 8 {
            let table = Arc::clone(&table);
            handles.push(tokio::spawn(async move {
                table
                    .run(&format!("k{index}"), || async {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        Ok("done".to_string())
                    })
                    .await
            }));
        }
        for handle in handles {
            assert!(handle.await.expect("join").is_ok());
        }
        assert!(table.is_empty(), "finished entries never pile up");
    }
}
