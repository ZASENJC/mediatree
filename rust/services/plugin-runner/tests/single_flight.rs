//! Acceptance: single-flight is per plugin, and bypass really bypasses it.
//!
//! Card E6 acceptance item 5 — "single-flight 按插件隔离（两个插件同键不互相合并）".
//!
//! The unit tests in `src/singleflight.rs` prove the table's semantics in
//! isolation. This file proves the property **through the real Wasm host**, and it
//! measures it on [`PluginRunner::guest_calls`] — the number of times a guest
//! export was actually entered. That is the honest observable:
//!
//! * two *identical* concurrent calls on one plugin → **1** guest entry (merged);
//! * the same earlier pair with `bypass-cache` → **2** guest entries (merged into
//!   nothing, `base.py:161-162`);
//! * the same key on two different plugin processes → **1 + 1** entries, because
//!   each process owns its own table and the key carries the plugin id.

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use plugin_runner::{PluginError, PluginRunner, ScrapeContext};
use support::ScriptedTransport;

/// Load the example component under a chosen plugin id.
fn runner_as(id: &str) -> Option<Arc<PluginRunner>> {
    let (wasm, mut manifest) = support::example_component()?;
    manifest.id = id.to_string();
    let runner = PluginRunner::load(plugin_runner::RunnerConfig {
        manifest,
        wasm,
        cache_dir: None,
        config: BTreeMap::new(),
        transport: Some(ScriptedTransport::always(200, "{}") as Arc<dyn plugin_runner::Transport>),
        clock: None,
        cache_store: Some(Arc::new(plugin_runner::MemoryCacheStore::new())),
    })
    .expect("the example component loads");
    Some(runner)
}

fn message(error: &PluginError) -> String {
    error.to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_identical_concurrent_calls_share_one_guest_entry() {
    let Some(runner) = runner_as("tmdb") else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let before = runner.guest_calls();
    let (left, right) = tokio::join!(
        runner.search(&ctx, "merge-me", None, 1),
        runner.search(&ctx, "merge-me", None, 1),
    );
    assert!(left.is_ok() && right.is_ok());
    let entries = runner.guest_calls() - before;
    println!("two identical concurrent calls -> {entries} guest entry/entries");
    assert_eq!(
        entries, 1,
        "single-flight must merge two concurrent identical calls into one guest entry"
    );
    assert!(
        runner.inflight_table().is_empty(),
        "single-flight is not a result cache: the entry is dropped once it settles"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_sequential_calls_are_two_entries() {
    // The counterpart of the test above: the merge is only for *concurrent*
    // callers. A later identical call hits the plugin again (the result cache is
    // `cache-*`, not single-flight).
    let Some(runner) = runner_as("tmdb") else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let before = runner.guest_calls();
    runner
        .search(&ctx, "sequential", None, 1)
        .await
        .expect("first");
    runner
        .search(&ctx, "sequential", None, 1)
        .await
        .expect("second");
    let entries = runner.guest_calls() - before;
    println!("two sequential calls -> {entries} guest entries");
    assert_eq!(entries, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bypass_cache_also_bypasses_the_merge() {
    let Some(runner) = runner_as("tmdb") else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let bypass = ScrapeContext::new("hello").with_bypass(true);
    let before = runner.guest_calls();
    let (left, right) = tokio::join!(
        runner.search(&bypass, "bypassed", None, 1),
        runner.search(&bypass, "bypassed", None, 1),
    );
    assert!(left.is_ok() && right.is_ok());
    let entries = runner.guest_calls() - before;
    println!("two bypassed concurrent calls -> {entries} guest entries");
    assert_eq!(
        entries, 2,
        "bypass-cache must call the factory directly, neither registering nor reusing a task (base.py:161-162)"
    );
    assert!(
        runner.inflight_table().is_empty(),
        "bypass registers nothing in the table"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_plugins_asking_the_same_key_each_run_once() {
    let (Some(tmdb), Some(bangumi)) = (runner_as("tmdb"), runner_as("bangumi")) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    assert_ne!(tmdb.id(), bangumi.id());

    let tmdb_ctx = ScrapeContext::new("hello");
    let bangumi_ctx = ScrapeContext::new("hello");
    let tmdb_before = tmdb.guest_calls();
    let bangumi_before = bangumi.guest_calls();
    let (left, right) = tokio::join!(
        tmdb.search(&tmdb_ctx, "same-key", None, 1),
        bangumi.search(&bangumi_ctx, "same-key", None, 1),
    );
    assert!(left.is_ok() && right.is_ok());

    let tmdb_entries = tmdb.guest_calls() - tmdb_before;
    let bangumi_entries = bangumi.guest_calls() - bangumi_before;
    println!(
        "same key on two plugins -> tmdb={tmdb_entries} entry, bangumi={bangumi_entries} entry"
    );
    assert_eq!(
        (tmdb_entries, bangumi_entries),
        (1, 1),
        "each plugin must run its own computation: the key is namespaced by plugin id"
    );

    // The namespacing is structural, not just two separate maps: even a shared
    // table would keep them apart.
    assert_ne!(
        tmdb.inflight_table().namespaced("same-key"),
        bangumi.inflight_table().namespaced("same-key")
    );
    println!(
        "namespaced keys: {:?} vs {:?}",
        tmdb.inflight_table().namespaced("same-key"),
        bangumi.inflight_table().namespaced("same-key")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_error_is_shared_with_every_waiter() {
    let Some(runner) = runner_as("tmdb") else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let before = runner.guest_calls();
    let (left, right) = tokio::join!(
        runner.search(&ctx, "err:rate-limited", None, 1),
        runner.search(&ctx, "err:rate-limited", None, 1),
    );
    let left = message(&left.expect_err("error"));
    let right = message(&right.expect_err("error"));
    println!("shared error: {left}");
    assert!(left.contains("rate-limited"), "got: {left}");
    assert_eq!(left, right, "every waiter sees the same error");
    assert_eq!(
        runner.guest_calls() - before,
        1,
        "the failing computation is shared too"
    );
}
