//! 一次任务里连不上的来源：暂停使用，过几分钟再试一次。
//!
//! 有些网络根本连不上 TMDB。每部影片都等到超时，整库会慢得没法用。

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

pub const PAUSE: Duration = Duration::from_secs(5 * 60);
/// 连续这么多部影片连不上就暂停。
const FAILURES: u32 = 3;

#[derive(Debug)]
pub struct Outages {
    pause: Duration,
    sources: Mutex<BTreeMap<String, Source>>,
}

#[derive(Debug, Default)]
struct Source {
    failures: u32,
    retry_at: Option<Instant>,
}

impl Outages {
    #[must_use]
    pub fn new(pause: Duration) -> Self {
        Self {
            pause,
            sources: Mutex::default(),
        }
    }

    fn sources(&self) -> MutexGuard<'_, BTreeMap<String, Source>> {
        self.sources.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 现在能不能用。暂停期满时只放行一次，结果决定恢复还是继续暂停。
    pub fn allows(&self, plugin: &str) -> bool {
        let mut sources = self.sources();
        let Some(source) = sources.get_mut(plugin) else {
            return true;
        };
        let now = Instant::now();
        match source.retry_at {
            Some(at) if now < at => false,
            Some(_) => {
                source.retry_at = Some(now + self.pause);
                true
            }
            None => true,
        }
    }

    /// 一部影片用过它之后，记下能不能连上。
    pub fn record(&self, plugin: &str, reachable: bool) {
        let mut sources = self.sources();
        if reachable {
            sources.remove(plugin);
            return;
        }
        let source = sources.entry(plugin.to_owned()).or_default();
        source.failures += 1;
        if source.failures >= FAILURES {
            source.retry_at = Some(Instant::now() + self.pause);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn one_try_decides_after_the_pause() {
        let outages = Outages::new(PAUSE);
        for _ in 0..FAILURES {
            assert!(outages.allows("tmdb"));
            outages.record("tmdb", false);
        }
        assert!(!outages.allows("tmdb"));
        assert!(outages.allows("bangumi"));

        tokio::time::advance(PAUSE).await;
        assert!(outages.allows("tmdb"));
        assert!(!outages.allows("tmdb"), "only one movie tries");
        outages.record("tmdb", false);
        tokio::time::advance(PAUSE - Duration::from_secs(1)).await;
        assert!(!outages.allows("tmdb"));

        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(outages.allows("tmdb"));
        outages.record("tmdb", true);
        assert!(outages.allows("tmdb") && outages.allows("tmdb"));
    }

    #[test]
    fn only_failures_in_a_row_count() {
        let outages = Outages::new(PAUSE);
        for reachable in [false, false, true, false, false] {
            outages.record("tmdb", reachable);
        }
        assert!(outages.allows("tmdb"));
    }
}
