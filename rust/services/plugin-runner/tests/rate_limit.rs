//! Acceptance: Javdatabase's 3 s spacing is enforced by the **host**.
//!
//! B5 Q1 established the semantics and the card repeats them: "`javdb` 的 3 秒间隔
//! 由宿主执行（start-to-start，单个锁 + monotonic；值 3000 是内部策略，插件不得
//! 自己 sleep）". So the test has to show two things:
//!
//! 1. the host waits, and the wait is measured **start to start**;
//! 2. the plugin cannot shorten it — the interval lives in the manifest, and the
//!    example component never sleeps for spacing (it only busy-waits when the test
//!    asks for a slow call).
//!
//! The interval here is 200 ms rather than 3000 ms: the mechanism is the same and
//! a 3 s test would add 9 s to every acceptance run. `net_policy` in `src/net.rs`
//! covers the algorithm; this file covers it end to end through the Wasm host.

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use plugin_runner::{PluginRunner, ScrapeContext};
use support::ScriptedTransport;

/// Load the example component with `min_interval_ms` overridden.
fn runner_with_interval(
    millis: u64,
    transport: Arc<ScriptedTransport>,
) -> Option<Arc<PluginRunner>> {
    let (wasm, mut manifest) = support::example_component()?;
    manifest.net.min_interval_ms = millis;
    let runner = PluginRunner::load(plugin_runner::RunnerConfig {
        manifest,
        wasm,
        cache_dir: None,
        config: BTreeMap::new(),
        transport: Some(transport as Arc<dyn plugin_runner::Transport>),
        clock: None,
        cache_store: Some(Arc::new(plugin_runner::MemoryCacheStore::new())),
    })
    .expect("loads");
    Some(runner)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn consecutive_requests_are_spaced_by_the_host() {
    let transport = ScriptedTransport::always(200, "{}");
    // 200 ms for the test; the shipped Javdatabase value is 3000 (see the doc
    // comment above and `NetPolicy::min_interval`).
    let Some(runner) = runner_with_interval(200, Arc::clone(&transport)) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");

    let started = Instant::now();
    for index in 0..3 {
        runner
            .search(
                &ctx,
                &format!("http:http://api.example.test/{index}"),
                None,
                1,
            )
            .await
            .expect_err("the fixture reports through the error channel");
    }
    let elapsed = started.elapsed();
    println!("three spaced requests took {elapsed:?} with min_interval_ms=200");
    assert_eq!(transport.seen_urls().len(), 3);
    // Three requests need two gaps of at least 200 ms.
    assert!(
        elapsed >= Duration::from_millis(400),
        "two 200 ms gaps are required, took {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_interval_is_start_to_start_not_response_to_request() {
    // Start-to-start (B5 Q1 point 4): the clock starts when a request is
    // *initiated*, so a slow response does not extend the wait. Here the
    // transport takes 150 ms and the interval is 200 ms, so the second request
    // must start ~200 ms after the first started — not 350 ms.
    let transport = Arc::new(ScriptedTransport::with_delay(150));
    let Some(runner) = runner_with_interval(200, Arc::clone(&transport)) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let started = Instant::now();
    for index in 0..2 {
        runner
            .search(
                &ctx,
                &format!("http:http://api.example.test/{index}"),
                None,
                1,
            )
            .await
            .expect_err("fixture");
    }
    let elapsed = started.elapsed();
    println!("two requests, 150 ms responses, 200 ms interval: {elapsed:?}");
    // start-to-start: 150 (response) + 50 (top-up to 200) + 150 (response) = 350.
    // response-to-request would be 150 + 200 + 150 = 500.
    assert!(
        elapsed < Duration::from_millis(480),
        "spacing must be start-to-start, not response-to-request; took {elapsed:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(320),
        "the gap must still be honoured, took {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_manifest_interval_is_what_the_runner_reports() {
    let transport = ScriptedTransport::always(200, "{}");
    let Some(runner) = runner_with_interval(3000, transport) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    assert_eq!(
        runner.describe().min_interval_ms,
        3000,
        "the shipped Javdatabase interval is 3000 ms (internal policy, not a user setting)"
    );
}
