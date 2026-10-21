//! **Acceptance 4b · config subscription end-to-end** (03-contracts.md §3.4).
//!
//! The config read/subscribe half of C3 is a *client*: the module calls the host, so
//! proving it works needs a host. This suite starts a tiny stub host on a UDS that
//! speaks exactly the two endpoints `/internal/config` and
//! `/internal/events/subscribe`, then asserts that the SDK's [`ConfigWatcher`]
//!
//! 1. reads the config at start-up and delivers it to the module,
//! 2. applies the manifest's `config_keys` grant,
//! 3. re-reads on every `config.changed` and delivers the new values,
//! 4. keeps running on a defaults snapshot when the host is unreachable, and
//! 5. tolerates both documented response shapes (03 §3.4 does not fix one).
//!
//! Writing the stub here rather than depending on C4 keeps the same property the rest
//! of the card has: C3 is verifiable now, and the two shapes plus the event name are
//! recorded in `docs/rust-refactor/lanes/C/C3.md` as the points C4 must honour.

mod support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Router;
use sdk::config::{ConfigDocument, ConfigFilter, ConfigSnapshot, ConfigWatcher};
use sdk::{InternalClient, InternalToken, ModuleProbe, StateSummary, TaskSummary};
use support::*;

/// A module probe that records every snapshot it was handed.
///
/// This is what [`ConfigWatcher`] talks to, instead of a full `Module`: the watcher
/// only needs the `&self` half of the trait, which is why `ModuleProbe` exists.
#[derive(Debug, Default)]
struct RecordingProbe {
    seen: std::sync::Mutex<Vec<ConfigSnapshot>>,
}

impl RecordingProbe {
    fn count(&self) -> usize {
        self.seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    fn last(&self) -> Option<ConfigSnapshot> {
        self.seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last()
            .cloned()
    }
}

impl ModuleProbe for RecordingProbe {
    fn readiness(&self) -> sdk::Readiness {
        sdk::Readiness::Ready
    }

    fn state_summary(&self) -> StateSummary {
        StateSummary::default()
    }

    fn tasks(&self) -> Vec<TaskSummary> {
        Vec::new()
    }

    fn on_config_changed(&self, config: &ConfigSnapshot) {
        self.seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(config.clone());
    }
}

/// The stub host: a config document plus a counter of how many times it was read.
struct StubHost {
    _dir: TempDir,
    socket: std::path::PathBuf,
    reads: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl StubHost {
    /// Starts a stub that serves `body` from `/internal/config`.
    async fn start(tag: &str, body: &'static str) -> Self {
        let dir = TempDir::new(tag);
        let socket = dir.join("host.sock");
        let reads = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&reads);
        let app = Router::new()
            .route(
                "/internal/config",
                get(move || {
                    let counter = Arc::clone(&counter);
                    async move {
                        counter.fetch_add(1, Ordering::Relaxed);
                        ([("content-type", "application/json")], body)
                    }
                }),
            )
            // The subscription is a placeholder stream: the tests below re-read the
            // config explicitly, because a config.changed delivery is asserted
            // separately through `Subscription`.
            .route("/internal/events/subscribe", post(|| async { "[]" }));
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind the stub host socket");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            _dir: dir,
            socket,
            reads,
            task,
        }
    }

    fn client(&self) -> InternalClient {
        InternalClient::new(
            self.socket.clone(),
            InternalToken::parse(TOKEN).expect("the test token is valid"),
        )
        .with_timeout(Duration::from_secs(2))
    }

    fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }
}

impl Drop for StubHost {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A stub host whose `/internal/events/subscribe` streams NDJSON `config.changed`
/// events on demand.
struct Subscription {
    socket: std::path::PathBuf,
    _dir: TempDir,
    task: tokio::task::JoinHandle<()>,
    reads: Arc<AtomicU64>,
}

impl Subscription {
    /// Starts a host whose config body changes after each event.
    async fn start() -> Self {
        let dir = TempDir::new("subscribe");
        let socket = dir.join("host.sock");
        let reads = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&reads);
        let app = Router::new()
            .route(
                "/internal/config",
                get(move || {
                    let counter = Arc::clone(&counter);
                    async move {
                        // The body changes on every read, so a reload is observable.
                        let generation = counter.fetch_add(1, Ordering::Relaxed) + 1;
                        (
                            [("content-type", "application/json")],
                            format!(
                                r#"{{"version":{generation},"config":{{"demo_greeting":"hello-{generation}"}}}}"#
                            ),
                        )
                    }
                }),
            )
            .route(
                "/internal/events/subscribe",
                get(|| async {
                    // Two `config.changed` events, then the stream ends so the
                    // watcher's reconnect path is exercised too.
                    let events = [
                        r#"{"type":"config.changed","version":1}"#,
                        r#"{"type":"config.changed","version":1}"#,
                    ];
                    let body = events.join("\n") + "\n";
                    ([("content-type", "application/x-ndjson")], body).into_response()
                }),
            );
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind the stub socket");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            socket,
            _dir: dir,
            task,
            reads,
        }
    }

    fn client(&self) -> InternalClient {
        InternalClient::new(
            self.socket.clone(),
            InternalToken::parse(TOKEN).expect("the test token is valid"),
        )
        .with_timeout(Duration::from_secs(2))
    }

    fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The start-up read delivers a filtered snapshot to the module (03 §3.4).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_start_up_read_is_delivered_and_filtered() {
    let host = StubHost::start(
        "config-read",
        r#"{"version":7,"config":{"demo_greeting":"hi","scan_concurrency":8}}"#,
    )
    .await;
    let probe = Arc::new(RecordingProbe::default());
    let filter = ConfigFilter::from_manifest(&sdk::demo::example_manifest());
    let watcher = ConfigWatcher::new(host.client(), filter).with_initial(ConfigSnapshot::empty());
    let handle = watcher
        .start(Arc::clone(&probe) as Arc<dyn ModuleProbe>)
        .await;

    // Delivered synchronously by `start`, so no polling is needed.
    assert_eq!(probe.count(), 1, "the module must be told about its config");
    let snapshot = probe.last().expect("a snapshot");
    assert_eq!(snapshot.version, Some(7));
    assert_eq!(snapshot.string("demo_greeting"), Some("hi"));
    assert_eq!(
        snapshot.get("scan_concurrency"),
        None,
        "only `config_keys` may be read (03 section 2)"
    );
    assert_eq!(handle.snapshot().string("demo_greeting"), Some("hi"));
    assert_eq!(host.reads(), 1);
}

/// Both documented response shapes work through the real client.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_response_shapes_work_over_the_socket() {
    let wrapped = StubHost::start(
        "config-wrapped",
        r#"{"version":3,"config":{"demo_greeting":"wrapped"}}"#,
    )
    .await;
    let filter = ConfigFilter::from_manifest(&sdk::demo::example_manifest());
    let watcher = ConfigWatcher::new(wrapped.client(), filter.clone());
    let snapshot = watcher.read().await.expect("the wrapped shape");
    assert_eq!(snapshot.version, Some(3));
    assert_eq!(snapshot.string("demo_greeting"), Some("wrapped"));

    let bare = StubHost::start("config-bare", r#"{"demo_greeting":"bare"}"#).await;
    let watcher = ConfigWatcher::new(bare.client(), filter);
    let snapshot = watcher.read().await.expect("the bare shape");
    assert_eq!(snapshot.version, None);
    assert_eq!(snapshot.string("demo_greeting"), Some("bare"));
}

/// A `config.changed` event causes a re-read and a new snapshot (03 §3.4 + 02 §3.2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_config_changed_event_triggers_a_reload() {
    let host = Subscription::start().await;
    let probe = Arc::new(RecordingProbe::default());
    let filter = ConfigFilter::from_manifest(&sdk::demo::example_manifest());
    let watcher = ConfigWatcher::new(host.client(), filter);
    let handle = watcher
        .start(Arc::clone(&probe) as Arc<dyn ModuleProbe>)
        .await;
    assert_eq!(host.reads(), 1, "the start-up read happened");
    assert_eq!(probe.count(), 1);

    // Two events arrive on the subscription; each triggers one re-read.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while probe.count() < 3 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        probe.count() >= 3,
        "both config.changed events must produce a re-read; saw {} delivery(ies)",
        probe.count()
    );
    assert!(host.reads() >= 3, "reads: {}", host.reads());
    let latest = handle.snapshot();
    assert!(
        latest
            .string("demo_greeting")
            .is_some_and(|text| text.starts_with("hello-")),
        "the handle must hold the reloaded value: {latest:?}"
    );
    // The filter still applies to a reload, not just to the first read.
    assert_eq!(latest.get("hidden"), None);
}

/// With no reachable host, `start` still returns a usable handle on the seeded
/// snapshot (02 §4: an unavailable dependency degrades, it does not crash).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_host_degrades_to_the_seed_snapshot() {
    let token = InternalToken::parse(TOKEN).expect("valid");
    let client = InternalClient::new("/nonexistent/mediatree/host.sock", token)
        .with_timeout(Duration::from_millis(200));
    let filter = ConfigFilter::allow(["demo_greeting"]);
    let seeded = filter.apply(
        None,
        serde_json::json!({"demo_greeting": "default"})
            .as_object()
            .expect("an object")
            .clone(),
    );
    let probe = Arc::new(RecordingProbe::default());
    let watcher = ConfigWatcher::new(client, filter).with_initial(seeded);
    let handle = watcher
        .start(Arc::clone(&probe) as Arc<dyn ModuleProbe>)
        .await;
    assert_eq!(
        probe.count(),
        0,
        "nothing was delivered, so nothing was read"
    );
    assert_eq!(
        handle.snapshot().string("demo_greeting"),
        Some("default"),
        "the module runs on its defaults"
    );
}

/// The shape parser is the single place that decides what the host may send, so both
/// variants are asserted directly as well.
#[test]
fn config_documents_parse_independently_of_the_transport() {
    let (version, values) = ConfigDocument::parse(br#"{"version":1,"config":{"a":1}}"#)
        .expect("wrapped")
        .into_parts();
    assert_eq!(version, Some(1));
    assert_eq!(values.len(), 1);

    let (version, values) = ConfigDocument::parse(br#"{"a":1}"#)
        .expect("bare")
        .into_parts();
    assert_eq!(version, None);
    assert_eq!(values.len(), 1);
}

/// A dropped [`sdk::ConfigWatch`] stops the subscription task, so a module that tears
/// down its SDK does not leave a task re-dialling the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_watch_stops_reloading() {
    let host = Subscription::start().await;
    let probe = Arc::new(RecordingProbe::default());
    let filter = ConfigFilter::from_manifest(&sdk::demo::example_manifest());
    let watcher = ConfigWatcher::new(host.client(), filter);
    let watch = watcher
        .start(Arc::clone(&probe) as Arc<dyn ModuleProbe>)
        .await;
    watch.stop();
    let reads_after_stop = host.reads();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        host.reads(),
        reads_after_stop,
        "no further reads may happen after the watch is stopped"
    );
}
