use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::probe::Probe;

const MAX_ENTRIES: usize = 256;
/// 键里有修改时间和大小，文件一变就换键，所以成功的结果可以留得久一些。
const KEEP: Duration = Duration::from_secs(600);
/// 失败可能是暂时的（磁盘刚唤醒、挂载未就绪），很快重试，但不让每个请求都等一次超时。
const KEEP_FAILURE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub(crate) path: String,
    pub(crate) modified: SystemTime,
    pub(crate) size: u64,
}

type Cell = Arc<OnceCell<Option<Arc<Probe>>>>;

struct Entry {
    cell: Cell,
    created: Instant,
}

impl Entry {
    fn is_fresh(&self) -> bool {
        let keep = match self.cell.get() {
            Some(None) => KEEP_FAILURE,
            _ => KEEP,
        };
        self.created.elapsed() < keep
    }
}

/// 探测结果缓存，同一文件的并发请求只探测一次。
#[derive(Default)]
pub(crate) struct ProbeCache {
    entries: Mutex<HashMap<Key, Entry>>,
}

impl ProbeCache {
    /// 取缓存，没有就执行 `probe`。发起探测的请求断开后，由下一个等待者接手。
    pub(crate) async fn get<F>(&self, key: Key, probe: F) -> Option<Arc<Probe>>
    where
        F: Future<Output = Option<Probe>>,
    {
        let cell = self.cell(key);
        cell.get_or_init(|| async { probe.await.map(Arc::new) })
            .await
            .clone()
    }

    fn cell(&self, key: Key) -> Cell {
        let mut entries = sdk::lock(&self.entries);
        if let Some(entry) = entries.get(&key).filter(|entry| entry.is_fresh()) {
            return Arc::clone(&entry.cell);
        }
        if entries.len() >= MAX_ENTRIES {
            entries.retain(|_, entry| entry.is_fresh());
        }
        if entries.len() >= MAX_ENTRIES {
            let oldest = entries.iter().min_by_key(|(_, entry)| entry.created);
            if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
                entries.remove(&oldest);
            }
        }
        let cell = Cell::default();
        let entry = Entry {
            cell: Arc::clone(&cell),
            created: Instant::now(),
        };
        entries.insert(key, entry);
        cell
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn key(path: &str) -> Key {
        Key {
            path: path.to_owned(),
            modified: SystemTime::UNIX_EPOCH,
            size: 1,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_requests_share_one_probe() {
        let (cache, runs) = (ProbeCache::default(), AtomicUsize::new(0));
        let probe = || async {
            runs.fetch_add(1, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(1)).await;
            Some(Probe::default())
        };
        let results = futures_util::future::join_all((0..10).map(|_| cache.get(key("a"), probe())));
        assert!(results.await.iter().all(Option::is_some));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiter_takes_over_when_the_first_request_goes_away() {
        let cache = Arc::new(ProbeCache::default());
        let abandoned = tokio::spawn({
            let cache = Arc::clone(&cache);
            async move { cache.get(key("a"), std::future::pending()).await }
        });
        tokio::task::yield_now().await;
        let waiting = cache.get(key("a"), async { Some(Probe::default()) });
        abandoned.abort();
        assert!(waiting.await.is_some());
    }

    // DIFF-112
    #[tokio::test(start_paused = true)]
    async fn failures_are_retried_sooner_than_results_expire() {
        let cache = ProbeCache::default();
        assert!(cache.get(key("a"), async { None }).await.is_none());
        let ok = || async { Some(Probe::default()) };
        assert!(cache.get(key("a"), ok()).await.is_none());
        tokio::time::advance(KEEP_FAILURE).await;
        assert!(cache.get(key("a"), ok()).await.is_some());
        tokio::time::advance(KEEP_FAILURE).await;
        assert!(cache.get(key("a"), async { None }).await.is_some());
    }

    // DIFF-112
    #[tokio::test(start_paused = true)]
    async fn the_oldest_entry_makes_room() {
        let cache = ProbeCache::default();
        for index in 0..MAX_ENTRIES + 20 {
            cache.get(key(&index.to_string()), async { None }).await;
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        let entries = sdk::lock(&cache.entries);
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert!(!entries.contains_key(&key("0")));
        assert!(entries.contains_key(&key("275")));
    }
}
