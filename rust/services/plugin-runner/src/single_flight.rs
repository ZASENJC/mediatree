use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tokio::sync::watch;
use tokio::task::AbortHandle;

/// Merges identical requests that overlap in time; results are not kept.
///
/// The work runs in its own task and is aborted when the last caller waiting for it goes
/// away, so whatever its future owns is released only once it has really stopped.
#[derive(Debug)]
pub struct SingleFlight<K, V> {
    flights: Arc<Mutex<Flights<K, V>>>,
}

#[derive(Debug)]
struct Flights<K, V> {
    started: u64,
    by_key: HashMap<K, (u64, Weak<Flight<V>>)>,
}

#[derive(Debug)]
struct Flight<V> {
    outcome: watch::Receiver<Option<V>>,
    work: AbortHandle,
}

impl<V> Drop for Flight<V> {
    fn drop(&mut self) {
        self.work.abort();
    }
}

/// Removes a flight's entry when its work ends, however it ends.
struct Entry<K: Eq + Hash, V> {
    flights: Arc<Mutex<Flights<K, V>>>,
    key: K,
    number: u64,
}

impl<K: Eq + Hash, V> Drop for Entry<K, V> {
    fn drop(&mut self) {
        let mut flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(flights.by_key.get(&self.key), Some((number, _)) if *number == self.number) {
            flights.by_key.remove(&self.key);
        }
    }
}

impl<K, V> SingleFlight<K, V>
where
    K: Clone + Eq + Hash + Send + 'static,
    V: Clone + Send + Sync + 'static,
{
    pub fn new() -> Self {
        Self {
            flights: Arc::new(Mutex::new(Flights {
                started: 0,
                by_key: HashMap::new(),
            })),
        }
    }

    /// Joins the running work for `key`, or starts `work`; `None` never merges.
    ///
    /// Returns `None` when the work panicked.
    pub async fn run<W>(&self, key: Option<K>, work: impl FnOnce() -> W) -> Option<V>
    where
        W: Future<Output = V> + Send + 'static,
    {
        let flight = match key {
            Some(key) => self.join_or_start(key, work),
            None => start(work(), None::<Entry<K, V>>),
        };
        let mut outcome = flight.outcome.clone();
        let value = outcome.wait_for(Option::is_some).await.ok()?.clone();
        value
    }

    fn join_or_start<W>(&self, key: K, work: impl FnOnce() -> W) -> Arc<Flight<V>>
    where
        W: Future<Output = V> + Send + 'static,
    {
        let mut flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        let running = flights.by_key.get(&key).and_then(|(_, it)| it.upgrade());
        if let Some(flight) = running {
            return flight;
        }
        flights.started += 1;
        let number = flights.started;
        let entry = Entry {
            flights: Arc::clone(&self.flights),
            key: key.clone(),
            number,
        };
        let flight = start(work(), Some(entry));
        flights
            .by_key
            .insert(key, (number, Arc::downgrade(&flight)));
        flight
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.flights.lock().unwrap().by_key.len()
    }
}

fn start<K, V, W>(work: W, entry: Option<Entry<K, V>>) -> Arc<Flight<V>>
where
    K: Eq + Hash + Send + 'static,
    V: Send + Sync + 'static,
    W: Future<Output = V> + Send + 'static,
{
    let (sender, outcome) = watch::channel(None);
    let work = tokio::spawn(async move {
        let value = work.await;
        // Later callers start afresh, even before the current ones have read the value.
        drop(entry);
        sender.send_replace(Some(value));
    });
    Arc::new(Flight {
        outcome,
        work: work.abort_handle(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    /// Counts the works started and those still holding their resources.
    #[derive(Clone, Default)]
    struct Works {
        started: Arc<AtomicUsize>,
        held: Arc<()>,
    }

    impl Works {
        fn work(&self) -> impl Future<Output = usize> + Send + 'static {
            let (started, held) = (Arc::clone(&self.started), Arc::clone(&self.held));
            async move {
                let number = started.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(1)).await;
                drop(held);
                number
            }
        }

        fn held(&self) -> usize {
            Arc::strong_count(&self.held) - 1
        }
    }

    async fn soon<F: Future>(future: F) -> Option<F::Output> {
        let result = tokio::time::timeout(Duration::from_millis(100), future).await;
        tokio::task::yield_now().await;
        result.ok()
    }

    #[tokio::test(start_paused = true)]
    async fn overlapping_calls_share_one_result_and_later_ones_do_not() {
        let (table, works) = (SingleFlight::new(), Works::default());
        let run = |key| table.run(key, || works.work());
        let same = tokio::join!(run(Some("a")), run(Some("a")), run(Some("b")), run(None));
        assert_eq!(same.0, same.1);
        assert_eq!(works.started.load(Ordering::SeqCst), 3);
        assert_eq!(run(Some("a")).await, Some(3));
        assert_eq!((table.len(), works.held()), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn the_work_stops_with_its_last_caller() {
        let (table, works) = (SingleFlight::new(), Works::default());
        let run = || table.run(Some("a"), || works.work());

        assert_eq!(soon(run()).await, None);
        assert_eq!((table.len(), works.held()), (0, 0));

        let mut first = Box::pin(run());
        let mut second = Box::pin(run());
        assert_eq!(soon(&mut first).await, None);
        assert_eq!(soon(&mut second).await, None);
        drop(first);
        assert_eq!(works.held(), 1);
        assert_eq!(second.await, Some(1));
        assert_eq!((table.len(), works.held()), (0, 0));
    }

    #[tokio::test]
    async fn a_panic_reaches_every_caller_and_leaves_no_entry() {
        let table: SingleFlight<&str, usize> = SingleFlight::new();
        let run = || {
            table.run(Some("a"), || async {
                tokio::task::yield_now().await;
                panic!("expected by this test")
            })
        };
        assert_eq!(tokio::join!(run(), run()), (None, None));
        assert_eq!(table.len(), 0);
    }
}
