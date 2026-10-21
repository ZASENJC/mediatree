//! Acceptance: resource limits actually fire.
//!
//! Card E6 acceptance item 1 — "内存超限、执行超时（fuel/epoch）、并发上限".
//!
//! Every case here runs the real `wasm32-wasip2` example component; skipping (when
//! the target is missing) prints the reason through [`support::example_component`].

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use plugin_runner::{PluginError, PluginRunner, ScrapeContext};

/// Build a runner for the example component with optional manifest overrides.
fn runner_with(edit: impl FnOnce(&mut plugin_runner::Manifest)) -> Option<Arc<PluginRunner>> {
    let (wasm, mut manifest) = support::example_component()?;
    edit(&mut manifest);
    let runner = PluginRunner::load(plugin_runner::RunnerConfig {
        manifest,
        wasm,
        cache_dir: None,
        config: BTreeMap::new(),
        transport: Some(support::ScriptedTransport::always(200, "{}")),
        clock: None,
        cache_store: Some(Arc::new(plugin_runner::MemoryCacheStore::new())),
    })
    .expect("the example component loads");
    Some(runner)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn memory_limit_traps_when_the_guest_allocates_past_64_mib() {
    let Some(runner) = runner_with(|_| {}) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    // `search("hog")` allocates 4 MiB blocks until the store refuses to grow
    // linear memory, then reports how far it got. The reported byte count *is* the
    // measured ceiling, which is the strongest evidence that a real limit applied:
    // an unlimited store would have let this loop run until the OS gave up.
    let error = runner
        .search(&ctx, "hog", None, 1)
        .await
        .expect_err("allocating past the limit must fail");
    println!("memory limit result: {error:?}");
    let allocated = allocated_bytes(&error);
    println!("measured allocation ceiling at 64 MiB limit: {allocated} bytes");
    assert!(
        (48..=64).contains(&(allocated / (1024 * 1024))),
        "the guest must stop just under the 64 MiB ceiling, got {allocated} bytes ({error})"
    );

    // The ceiling is a *hard* one: the guest reports the linear memory size the
    // store allowed, and it never exceeds the configured 64 MiB.
    let size = runner
        .search(&ctx, "mem", None, 1)
        .await
        .expect_err("the size probe reports itself through the error channel");
    println!("linear memory after the probe: {size}");
    let reported = memory_bytes(&size);
    assert!(
        reported <= 64 * 1024 * 1024,
        "linear memory must never exceed the 64 MiB ceiling, guest saw {reported} bytes"
    );
    assert!(
        reported >= 32 * 1024 * 1024,
        "the probe must have grown the memory before failing, guest saw {reported} bytes"
    );
    assert_eq!(
        reported / 65536,
        977,
        "the guest must see exactly the ceiling the store imposed (977 pages of 64 KiB = 64,028,672 bytes)"
    );
}

/// Pull the `memory-size=… (N bytes)` number out of the guest's message.
fn memory_bytes(error: &PluginError) -> usize {
    let text = error.to_string();
    let start = text
        .find('(')
        .unwrap_or_else(|| panic!("no marker in {text}"))
        + 1;
    let rest = &text[start..];
    let end = rest.find(' ').unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|_| panic!("bad number in {text}"))
}

/// Pull the `alloc-failed after N bytes` number out of the guest's message.
fn allocated_bytes(error: &PluginError) -> usize {
    let text = error.to_string();
    let marker = "alloc-failed after ";
    let start = text
        .find(marker)
        .unwrap_or_else(|| panic!("no marker in {text}"));
    let rest = &text[start + marker.len()..];
    let end = rest.find(' ').unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|_| panic!("bad number in {text}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_memory_limit_is_configurable_and_still_enforced() {
    // A 16 MiB ceiling must trip sooner; this proves the value comes from the
    // manifest rather than being hard-coded.
    let Some(runner) = runner_with(|manifest| {
        manifest.resources.memory_bytes = 16 * 1024 * 1024;
    }) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    assert_eq!(
        runner.describe().memory_limit_bytes,
        16 * 1024 * 1024,
        "describe() reports the manifest value"
    );
    let ctx = ScrapeContext::new("hello");
    let error = runner
        .search(&ctx, "hog", None, 1)
        .await
        .expect_err("allocating past 16 MiB must fail");
    println!("16 MiB limit result: {error}");
    let allocated = allocated_bytes(&error);
    assert!(
        allocated <= 16 * 1024 * 1024,
        "a 16 MiB ceiling must bind well below 64 MiB, got {allocated} bytes"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn execution_timeout_fires_for_an_infinite_loop() {
    // 300 ms budget so the test is quick; the mechanism is the same 30 s epoch
    // deadline the manifest defaults to.
    let Some(runner) = runner_with(|manifest| {
        manifest.resources.call_timeout_ms = 300;
    }) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let started = Instant::now();
    let error = runner
        .search(&ctx, "spin", None, 1)
        .await
        .expect_err("an infinite loop must be interrupted");
    let elapsed = started.elapsed();
    println!("timeout result after {elapsed:?}: {error}");

    assert!(
        matches!(error, PluginError::ResourceExhausted(_)),
        "expected a resource-exhausted error, got {error:?}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "the call must be interrupted near its 300 ms budget, took {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_epoch_deadline_is_what_stops_a_runaway_call() {
    // Fuel is a *backstop*; the wall clock must be what fires. If fuel fired
    // first, a 30 s budget would silently become a few milliseconds of work —
    // exactly the regression the 5 M fuel/ms calibration guards against.
    let Some(runner) = runner_with(|manifest| {
        manifest.resources.call_timeout_ms = 1_000;
    }) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let started = Instant::now();
    let error = runner
        .search(&ctx, "spin", None, 1)
        .await
        .expect_err("an infinite loop must be interrupted");
    let elapsed = started.elapsed();
    println!("epoch deadline result after {elapsed:?}: {error}");
    assert!(
        error.to_string().contains("epoch"),
        "the epoch deadline must be the guard that fires, got {error}"
    );
    assert!(
        elapsed >= Duration::from_millis(900),
        "the call must get its full 1 s budget before being interrupted, took {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the call must be interrupted promptly after its budget, took {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_concurrency_limit_is_four_by_default_and_observable() {
    let Some(runner) = runner_with(|_| {}) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    assert_eq!(
        runner.describe().max_concurrency,
        4,
        "the default per-plugin concurrency limit is 4 (02-architecture.md section 7)"
    );

    // Six "slow" calls (1 s each) against a limit of 4: the first four start
    // together, the last two wait. Total wall time is therefore >= 2 rounds and
    // the peak in-flight count never exceeds 4.
    // Start the sampler first so it cannot miss the opening burst.
    let sampler = {
        let runner = Arc::clone(&runner);
        tokio::spawn(async move {
            let mut peak = 0usize;
            for _ in 0..200 {
                peak = peak.max(runner.in_flight());
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            peak
        })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;

    let mut handles = Vec::new();
    for index in 0..6 {
        let runner = Arc::clone(&runner);
        handles.push(tokio::spawn(async move {
            let ctx = ScrapeContext::new("hello");
            // Distinct keys: identical keys would be merged by single-flight and
            // the call count would be 1 regardless of the concurrency limit.
            // 800 ms each, so four waves are clearly visible to the sampler.
            runner
                .search(&ctx, &format!("slow:800:{index}"), None, 1)
                .await
        }));
    }

    let mut successes = 0;
    for handle in handles {
        if handle.await.expect("join").is_ok() {
            successes += 1;
        }
    }
    let peak = sampler.await.expect("sampler");
    println!("concurrency: peak in-flight = {peak}, successes = {successes}");
    assert_eq!(successes, 6);
    assert!(
        peak <= 4,
        "the semaphore must cap in-flight calls at 4, saw {peak}"
    );
    assert!(peak >= 2, "the calls must actually overlap, saw {peak}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_that_traps_does_not_break_the_next_one() {
    // Each call gets its own store, so a poisoned one cannot take the plugin
    // process down — the "一个模块出故障只影响它自己" requirement.
    let Some(runner) = runner_with(|manifest| {
        manifest.resources.memory_bytes = 16 * 1024 * 1024;
    }) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    assert!(runner.search(&ctx, "hog", None, 1).await.is_err());
    let recovered = runner
        .search(&ctx, "ok", None, 2)
        .await
        .expect("the runner still works after a trap");
    assert_eq!(recovered.len(), 2);
    println!("recovered after trap: {} candidates", recovered.len());
}
