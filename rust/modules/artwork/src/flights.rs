use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tokio::sync::OnceCell;

/// 同一个键同时只做一次，其余调用者等结果。做到一半被取消时由下一个等待者重做。
#[derive(Debug)]
pub struct Flights<T> {
    running: Mutex<HashMap<String, Weak<OnceCell<T>>>>,
}

impl<T> Default for Flights<T> {
    fn default() -> Self {
        Self {
            running: Mutex::default(),
        }
    }
}

impl<T: Clone> Flights<T> {
    pub async fn run(&self, key: String, work: impl Future<Output = T>) -> T {
        let cell = self.join(key);
        cell.get_or_init(|| work).await.clone()
    }

    fn join(&self, key: String) -> Arc<OnceCell<T>> {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        running.retain(|_, cell| cell.strong_count() > 0);
        if let Some(cell) = running.get(&key).and_then(Weak::upgrade) {
            return cell;
        }
        let cell = Arc::default();
        running.insert(key, Arc::downgrade(&cell));
        cell
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn callers_share_one_run_and_survive_a_cancelled_one() {
        let (flights, runs) = (Flights::default(), AtomicUsize::new(0));
        let work = || async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            runs.fetch_add(1, Ordering::Relaxed) + 1
        };
        let key = || "key".to_owned();
        let together = tokio::join!(flights.run(key(), work()), flights.run(key(), work()));
        assert_eq!(together, (1, 1));

        let first = tokio::time::timeout(Duration::from_millis(5), flights.run(key(), work()));
        let (first, second) = tokio::join!(first, flights.run(key(), work()));
        assert!(first.is_err());
        assert_eq!(second, 2);
        assert_eq!(flights.run(key(), work()).await, 3);
    }
}
