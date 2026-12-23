//! The event log as a live feed (CCR-009 §5): publish, resume, commit, retain.

use std::sync::{Arc, Mutex};

use contracts::events::{EventEnvelope, EventType, ModuleStateChangedData};
use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::http::lock;
use crate::ids::{iso8601, now_iso, now_ms, ulid};
use crate::runtime_db::{RuntimeDb, RuntimeDbError, StoredEvent};
use crate::supervisor::StateChange;

/// Events every consumer has handled stay this long.
const KEEP_CONSUMED_MS: i64 = 24 * 60 * 60 * 1000;
/// Above this many events, consumed ones go regardless of age.
const MAX_EVENTS: i64 = 100_000;
/// How many publications pass between two checks of [`MAX_EVENTS`].
const PRUNE_EVERY: i64 = 1024;
const BATCH: usize = 128;

#[derive(Debug, Clone, Copy)]
struct Tip {
    seq: i64,
    closed: bool,
}

#[derive(Debug)]
struct Inner {
    runtime: Arc<Mutex<RuntimeDb>>,
    tip: watch::Sender<Tip>,
}

/// The event service.
#[derive(Debug, Clone)]
pub struct EventLog {
    inner: Arc<Inner>,
}

/// Where a subscription begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// With the next event.
    Now,
    /// After this sequence number.
    After(i64),
    /// Where this consumer last committed, per type; from the beginning if it never did.
    Committed(String),
}

impl EventLog {
    /// Wraps the log in `runtime`.
    #[must_use]
    pub fn new(runtime: Arc<Mutex<RuntimeDb>>) -> Self {
        let tip = Tip {
            seq: 0,
            closed: false,
        };
        Self {
            inner: Arc::new(Inner {
                runtime,
                tip: watch::Sender::new(tip),
            }),
        }
    }

    /// The database behind the log.
    #[must_use]
    pub fn runtime(&self) -> &Arc<Mutex<RuntimeDb>> {
        &self.inner.runtime
    }

    /// Stores an event and wakes its subscribers. Publishing the same id twice is one event.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`]; nothing was published.
    pub fn publish(&self, event: &EventEnvelope) -> Result<i64, RuntimeDbError> {
        let seq = lock(&self.inner.runtime).publish_event(event)?;
        self.wake(seq);
        Ok(seq)
    }

    /// Publishes an event of the host's own.
    ///
    /// # Errors
    ///
    /// As [`EventLog::publish`].
    pub fn publish_own(
        &self,
        kind: EventType,
        key: &str,
        data: Map<String, Value>,
    ) -> Result<i64, RuntimeDbError> {
        self.publish(&own(kind, key, data))
    }

    /// Stores a module's new state together with its `module.state_changed`.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`]; neither was stored.
    pub fn record_transition(&self, change: &StateChange) -> Result<i64, RuntimeDbError> {
        let data = ModuleStateChangedData {
            module: change.module.clone(),
            from: change.from.as_str().to_string(),
            to: change.to.as_str().to_string(),
            generation: change.generation,
            error: change.error.clone(),
        };
        let data = match serde_json::to_value(&data) {
            Ok(Value::Object(data)) => data,
            _ => Map::new(),
        };
        let key = format!("module:{}", change.module);
        let event = own(EventType::ModuleStateChanged, &key, data);
        let seq = lock(&self.inner.runtime).record_transition(change, &event)?;
        self.wake(seq);
        Ok(seq)
    }

    fn wake(&self, seq: i64) {
        self.inner.tip.send_modify(|tip| tip.seq = tip.seq.max(seq));
        if seq % PRUNE_EVERY == 0 {
            let _ = self.prune();
        }
    }

    /// Follows `types` from `start`.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`] when the consumer's position cannot be read.
    pub fn subscribe(
        &self,
        start: &Start,
        types: &[EventType],
    ) -> Result<Subscription, RuntimeDbError> {
        let tip = self.inner.tip.subscribe();
        let runtime = lock(&self.inner.runtime);
        let mut positions = Vec::with_capacity(types.len());
        for kind in types {
            let position = match start {
                Start::Now => runtime.latest_seq()?,
                Start::After(seq) => *seq,
                Start::Committed(consumer) => {
                    // Registers the consumer, so that retention waits for it from now on.
                    runtime.commit_offset(consumer, *kind, 0)?;
                    runtime.offset(consumer, *kind)?
                }
            };
            positions.push((*kind, position));
        }
        drop(runtime);
        Ok(Subscription {
            log: self.clone(),
            positions,
            tip,
        })
    }

    /// Notes that `consumer` handled everything up to `seq` of `types`. Never goes back.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`].
    pub fn commit(
        &self,
        consumer: &str,
        types: &[EventType],
        seq: i64,
    ) -> Result<(), RuntimeDbError> {
        let runtime = lock(&self.inner.runtime);
        // A position past the end would silently swallow the events in between.
        let seq = seq.min(runtime.latest_seq()?);
        for kind in types {
            runtime.commit_offset(consumer, *kind, seq)?;
        }
        Ok(())
    }

    /// Deletes consumed events that are old, or that exceed the cap.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`].
    pub fn prune(&self) -> Result<usize, RuntimeDbError> {
        let cutoff = iso8601(now_ms() - KEEP_CONSUMED_MS);
        lock(&self.inner.runtime).prune_events(&cutoff, MAX_EVENTS)
    }

    /// Ends every subscription, so that open connections do not delay a shutdown.
    pub fn close(&self) {
        self.inner.tip.send_modify(|tip| tip.closed = true);
    }
}

fn own(kind: EventType, key: &str, data: Map<String, Value>) -> EventEnvelope {
    EventEnvelope::new(ulid(), kind, "host@1", now_iso(), key, data)
}

/// One reader of the log.
#[derive(Debug)]
pub struct Subscription {
    log: EventLog,
    positions: Vec<(EventType, i64)>,
    tip: watch::Receiver<Tip>,
}

impl Subscription {
    /// The next events, waiting for them if necessary; `None` when the log closes or
    /// cannot be read. Dropping the future loses nothing.
    pub async fn next(&mut self) -> Option<Vec<StoredEvent>> {
        loop {
            if self.tip.borrow_and_update().closed {
                return None;
            }
            let read = lock(&self.log.inner.runtime).events_after(&self.positions, BATCH);
            let batch = match read {
                Ok(batch) => batch,
                Err(error) => {
                    crate::logs::say(
                        crate::logs::LogLevel::Error,
                        &format!("事件读取失败，订阅已断开：{error}"),
                    );
                    return None;
                }
            };
            for event in &batch {
                let kind = event.envelope.kind;
                for (_, position) in self.positions.iter_mut().filter(|(own, _)| *own == kind) {
                    *position = event.seq;
                }
            }
            if !batch.is_empty() {
                return Some(batch);
            }
            self.tip.changed().await.ok()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn log() -> EventLog {
        let runtime = RuntimeDb::open_in_memory().expect("runtime.db");
        EventLog::new(Arc::new(Mutex::new(runtime)))
    }

    fn publish(log: &EventLog, kind: EventType, key: &str) -> i64 {
        log.publish_own(kind, key, Map::new()).expect("publish")
    }

    async fn seqs(subscription: &mut Subscription) -> Vec<i64> {
        let wait = Duration::from_secs(5);
        let batch = tokio::time::timeout(wait, subscription.next()).await;
        let batch = batch.expect("in time").expect("open");
        batch.iter().map(|event| event.seq).collect()
    }

    const CONFIG: EventType = EventType::ConfigChanged;
    const PLUGINS: EventType = EventType::PluginsChanged;

    #[tokio::test]
    async fn a_consumer_resumes_where_it_committed_type_by_type() {
        let log = log();
        for kind in [CONFIG, PLUGINS, CONFIG] {
            publish(&log, kind, "");
        }
        let resume = Start::Committed("scan".to_string());
        let both = [CONFIG, PLUGINS];
        let mut first = log.subscribe(&resume, &both).expect("subscribe");
        assert_eq!(seqs(&mut first).await, [1, 2, 3], "the backlog comes first");
        log.commit("scan", &[CONFIG], 1).expect("commit");
        log.commit("scan", &[CONFIG], 0).expect("no way back");

        let mut again = log.subscribe(&resume, &both).expect("subscribe");
        assert_eq!(seqs(&mut again).await, [2, 3]);
        log.commit("scan", &both, 999).expect("clamped to the end");
        let next = publish(&log, CONFIG, "");
        let mut later = log.subscribe(&resume, &both).expect("subscribe");
        assert_eq!(seqs(&mut later).await, [next]);
    }

    #[tokio::test]
    async fn an_event_wakes_a_waiting_subscriber_and_closing_ends_it() {
        let log = log();
        publish(&log, CONFIG, "");
        let mut now = log.subscribe(&Start::Now, &[CONFIG]).expect("subscribe");
        let waiting = tokio::spawn(async move {
            let first = seqs(&mut now).await;
            (first, now.next().await.is_none())
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        publish(&log, PLUGINS, "");
        let seq = publish(&log, CONFIG, "");
        tokio::time::sleep(Duration::from_millis(50)).await;
        log.close();
        assert_eq!(waiting.await.expect("join"), (vec![seq], true));
    }

    #[test]
    fn only_events_everyone_consumed_are_deleted() {
        let log = log();
        let old = |kind, id: &str| {
            let event = EventEnvelope::new(ulid(), kind, "host@1", iso8601(0), id, Map::new());
            log.publish(&event).expect("publish")
        };
        for _ in 0..3 {
            old(CONFIG, "");
        }
        let unclaimed = old(PLUGINS, "");
        let fresh = publish(&log, CONFIG, "");
        log.commit("slow", &[CONFIG], 1).expect("commit");
        log.commit("fast", &[CONFIG], fresh).expect("commit");
        assert_eq!(log.prune().expect("prune"), 2, "1 and {unclaimed}");
        let left = || {
            let runtime = lock(log.runtime());
            let all = runtime.events_after(&[(CONFIG, 0), (PLUGINS, 0)], 10);
            let all = all.expect("read");
            all.iter().map(|event| event.seq).collect::<Vec<_>>()
        };
        assert_eq!(left(), [2, 3, fresh]);

        // Over the cap, age does not matter, but an unread event still survives.
        log.commit("slow", &[CONFIG], 2).expect("commit");
        let runtime = Arc::clone(log.runtime());
        lock(&runtime).prune_events("", 0).expect("prune");
        assert_eq!(left(), [3, fresh]);
        assert_eq!(
            publish(&log, CONFIG, ""),
            fresh + 1,
            "numbers are not reused"
        );

        lock(&runtime).keep_consumers(&["fast"]).expect("forget");
        lock(&runtime).prune_events("", 0).expect("prune");
        assert_eq!(left(), [fresh + 1]);
    }
}
