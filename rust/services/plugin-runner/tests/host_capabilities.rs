//! Acceptance: network allowlist, cache semantics, `config-get` scope.
//!
//! Card E6 acceptance items 2, 3 and 4.
//!
//! Every case drives the **real** host imports from the real component; the HTTP
//! transport is scripted (06 section 3 rule 13: tests never touch the network) and
//! the clock is fake, so nothing depends on wall time.

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use plugin_runner::{CacheStore, PluginError, PluginRunner, ScrapeContext};
use support::{FakeClock, ScriptedTransport};

/// Build a runner over the example component.
fn runner(
    transport: Arc<ScriptedTransport>,
    clock: Option<Arc<FakeClock>>,
    store: Arc<plugin_runner::MemoryCacheStore>,
    config: BTreeMap<String, String>,
) -> Option<Arc<PluginRunner>> {
    let (wasm, manifest) = support::example_component()?;
    let runner = PluginRunner::load(plugin_runner::RunnerConfig {
        manifest,
        wasm,
        cache_dir: None,
        config,
        transport: Some(transport as Arc<dyn plugin_runner::Transport>),
        clock: Some(match clock {
            Some(clock) => clock as Arc<dyn plugin_runner::Clock>,
            None => FakeClock::at(1_000_000) as Arc<dyn plugin_runner::Clock>,
        }),
        cache_store: Some(store as Arc<dyn plugin_runner::CacheStore>),
    })
    .expect("the example component loads");
    Some(runner)
}

/// The guest reports through `scrape-error`, so the text is the payload.
fn message(error: &PluginError) -> String {
    error.to_string()
}

// --------------------------------------------------------------------------- //
// 2. network allowlist
// --------------------------------------------------------------------------- //

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_outside_the_allowlist_is_refused_before_any_request() {
    let transport = ScriptedTransport::always(200, "should not be reached");
    let store = Arc::new(plugin_runner::MemoryCacheStore::new());
    let Some(runner) = runner(Arc::clone(&transport), None, store, BTreeMap::new()) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let error = runner
        .search(&ctx, "http:https://evil.example/steal", None, 1)
        .await
        .expect_err("an off-list host must be refused");
    let text = message(&error);
    println!("off-list result: {text}");
    assert!(
        text.contains("不在插件清单"),
        "the error must name the allowlist, got: {text}"
    );
    assert!(
        transport.seen_urls().is_empty(),
        "the request must never leave the process, saw {:?}",
        transport.seen_urls()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_allowlisted_host_is_reached() {
    let transport = ScriptedTransport::always(200, "hello body");
    let store = Arc::new(plugin_runner::MemoryCacheStore::new());
    let Some(runner) = runner(Arc::clone(&transport), None, store, BTreeMap::new()) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let error = runner
        .search(&ctx, "http:http://api.example.test/movies/1", None, 1)
        .await
        .expect_err("the fixture reports success through the error channel");
    let text = message(&error);
    println!("allowlisted result: {text}");
    assert!(text.contains("status=200"), "got: {text}");
    assert!(
        text.contains("hello body"),
        "the body must reach the guest: {text}"
    );
    assert_eq!(
        transport.seen_urls(),
        vec!["http://api.example.test/movies/1"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_redirect_to_a_host_outside_the_allowlist_is_refused_on_that_hop() {
    // Hop 1 is allowlisted; the Location points at a host that is not. The host
    // must stop at hop 1 — this is the "每一跳重新检查白名单" rule.
    let transport = Arc::new(ScriptedTransport::new(vec![plugin_runner::HttpResponse {
        status: 302,
        headers: vec![(
            "location".to_string(),
            "https://evil.example/payload".to_string(),
        )],
        body: Vec::new(),
    }]));
    let store = Arc::new(plugin_runner::MemoryCacheStore::new());
    let Some(runner) = runner(Arc::clone(&transport), None, store, BTreeMap::new()) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let error = runner
        .search(&ctx, "http:http://api.example.test/redirect", None, 1)
        .await
        .expect_err("the redirect must be refused");
    let text = message(&error);
    println!("redirect result: {text}");
    assert!(text.contains("evil.example"), "got: {text}");
    assert_eq!(
        transport.seen_urls(),
        vec!["http://api.example.test/redirect"],
        "the off-list host must never be contacted"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_redirect_between_allowlisted_hosts_is_followed() {
    // `api.example.test` and `127.0.0.1:8080` are both in the example manifest.
    let transport = Arc::new(ScriptedTransport::new(vec![
        plugin_runner::HttpResponse {
            status: 301,
            headers: vec![(
                "location".to_string(),
                "http://127.0.0.1:8080/final".to_string(),
            )],
            body: Vec::new(),
        },
        support::json_response("final body"),
    ]));
    let store = Arc::new(plugin_runner::MemoryCacheStore::new());
    let Some(runner) = runner(Arc::clone(&transport), None, store, BTreeMap::new()) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    let error = runner
        .search(&ctx, "http:http://api.example.test/start", None, 1)
        .await
        .expect_err("the fixture reports success through the error channel");
    let text = message(&error);
    println!("two-hop result: {text}");
    assert!(text.contains("status=200"), "got: {text}");
    assert_eq!(
        transport.seen_urls(),
        vec![
            "http://api.example.test/start",
            "http://127.0.0.1:8080/final"
        ]
    );
}

// --------------------------------------------------------------------------- //
// 3. cache semantics
// --------------------------------------------------------------------------- //

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cache_miss_then_hit_then_bypass_reads_and_still_writes() {
    let store = Arc::new(plugin_runner::MemoryCacheStore::new());
    let transport = ScriptedTransport::always(200, "{}");
    let Some(runner) = runner(
        Arc::clone(&transport),
        None,
        Arc::clone(&store),
        BTreeMap::new(),
    ) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };

    // 1. First call: miss, write, hit.
    let ctx = ScrapeContext::new("hello");
    let first = runner
        .search(&ctx, "io:k1", None, 1)
        .await
        .expect_err("fixture reports through the error channel");
    let first = message(&first);
    println!("first io: {first}");
    assert!(
        first.contains("before=None"),
        "first read is a miss: {first}"
    );
    assert!(
        first.contains("after=Some("),
        "the write must be visible to the next read: {first}"
    );

    // 2. Second call: hit.
    let second = message(
        &runner
            .search(&ctx, "io:k1", None, 1)
            .await
            .expect_err("fixture"),
    );
    println!("second io: {second}");
    assert!(
        second.contains("before=Some("),
        "the second read must hit: {second}"
    );

    // 3. bypass-cache: the read misses, the write still happens (B4: 只跳过读).
    let bypass_ctx = ScrapeContext::new("hello").with_bypass(true);
    let bypassed = message(
        &runner
            .search(&bypass_ctx, "io:k1", None, 1)
            .await
            .expect_err("fixture"),
    );
    println!("bypass io: {bypassed}");
    assert!(
        bypassed.contains("before=None"),
        "bypass must skip the read: {bypassed}"
    );
    assert!(bypassed.contains("bypass=true"), "got: {bypassed}");

    // ... and the write under bypass is still observable afterwards.
    let after_bypass = message(
        &runner
            .search(&ctx, "io:k1", None, 1)
            .await
            .expect_err("fixture"),
    );
    println!("after bypass io: {after_bypass}");
    assert!(
        after_bypass.contains("before=Some("),
        "cache-put must still write under bypass-cache: {after_bypass}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bypass_cache_does_not_even_touch_the_store() {
    // The read path is what B4 pinned: "cache-get 直接返回 None 且不碰数据库".
    // A store that panics on read proves no read happened.
    #[derive(Debug)]
    struct NoReadsStore;
    impl CacheStore for NoReadsStore {
        fn get(&self, key: &str) -> Result<Option<plugin_runner::CachedValue>, String> {
            panic!("cache-get must not reach the store under bypass-cache (key {key})");
        }
        fn put(&self, _key: &str, _value: plugin_runner::CachedValue) -> Result<(), String> {
            Ok(())
        }
        fn delete(&self, _key: &str) -> Result<(), String> {
            Ok(())
        }
    }

    let transport = ScriptedTransport::always(200, "{}");
    let Some((wasm, manifest)) = support::example_component() else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let runner = PluginRunner::load(plugin_runner::RunnerConfig {
        manifest,
        wasm,
        cache_dir: None,
        config: BTreeMap::new(),
        transport: Some(transport as Arc<dyn plugin_runner::Transport>),
        clock: None,
        cache_store: Some(Arc::new(NoReadsStore)),
    })
    .expect("loads");

    let ctx = ScrapeContext::new("hello").with_bypass(true);
    let text = message(
        &runner
            .search(&ctx, "io:untouched", None, 1)
            .await
            .expect_err("fixture"),
    );
    println!("bypass with a read-trap store: {text}");
    assert!(text.contains("before=None"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_payload_deletes_the_row_and_quotes_zero_false_do_not() {
    let store = Arc::new(plugin_runner::MemoryCacheStore::new());
    let transport = ScriptedTransport::always(200, "{}");
    let Some(runner) = runner(
        Arc::clone(&transport),
        None,
        Arc::clone(&store),
        BTreeMap::new(),
    ) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");

    // Seed a row, then send each empty payload and prove the row is gone.
    for empty in ["null", "{}", "[]"] {
        runner
            .search(&ctx, "put:empty-k=seed", None, 1)
            .await
            .expect_err("fixture");
        assert!(store.peek("empty-k").is_some(), "seed must land");
        let reported = message(
            &runner
                .search(&ctx, &format!("put:empty-k={empty}"), None, 1)
                .await
                .expect_err("fixture"),
        );
        println!("empty payload {empty}: {reported}");
        assert!(
            store.peek("empty-k").is_none(),
            "`{empty}` must DELETE the row (空结果不缓存的方式是 DELETE)"
        );
    }

    // `""`, `0`, `"false"` are NOT empty and must really be stored (B4's table).
    for kept in ["\"\"", "0", "false"] {
        runner
            .search(&ctx, &format!("put:kept-k={kept}"), None, 1)
            .await
            .expect_err("fixture");
        let stored = store.peek("kept-k");
        println!("non-empty payload {kept} -> stored {stored:?}");
        assert_eq!(
            stored.as_deref(),
            Some(kept),
            "`{kept}` must be stored verbatim, not treated as empty"
        );
    }

    // And the host recorded the DELETE vs write decisions.
    let outcomes = runner.cache_put_outcomes();
    println!("cache-put outcomes: {outcomes:?}");
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, plugin_runner::CachePutOutcome::Deleted))
            .count(),
        3,
        "three empty payloads must be recorded as DELETE"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ttl_is_clamped_by_the_manifest_ceiling() {
    // The example manifest caps the cache at 3600 s.
    let store = Arc::new(plugin_runner::MemoryCacheStore::new());
    let transport = ScriptedTransport::always(200, "{}");
    let Some(runner) = runner(
        Arc::clone(&transport),
        None,
        Arc::clone(&store),
        BTreeMap::new(),
    ) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    runner
        .search(&ctx, "ttl:clamped=999999", None, 1)
        .await
        .expect_err("fixture");
    let entry = store
        .get("clamped")
        .expect("store readable")
        .expect("row written");
    println!("requested 999999 s, stored ttl = {} s", entry.ttl_secs);
    assert_eq!(entry.ttl_secs, 3_600, "TTL must be clamped to max_ttl_secs");

    // A smaller TTL is kept as requested.
    runner
        .search(&ctx, "ttl:small=30", None, 1)
        .await
        .expect_err("fixture");
    let entry = store.get("small").expect("store").expect("row");
    assert_eq!(entry.ttl_secs, 30);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_entry_is_a_miss() {
    let store = Arc::new(plugin_runner::MemoryCacheStore::new());
    let clock = FakeClock::at(1_000_000);
    let transport = ScriptedTransport::always(200, "{}");
    let Some(runner) = runner(
        Arc::clone(&transport),
        Some(Arc::clone(&clock)),
        Arc::clone(&store),
        BTreeMap::new(),
    ) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");
    runner
        .search(&ctx, "ttl:expiring=60", None, 1)
        .await
        .expect_err("fixture");

    let hit = message(
        &runner
            .search(&ctx, "io:expiring", None, 1)
            .await
            .expect_err("fixture"),
    );
    assert!(hit.contains("before=Some("), "still fresh: {hit}");

    // 61 s later: the 60 s entry is expired (expiry is strictly `> ttl`).
    clock.advance(61);
    let expired = message(
        &runner
            .search(&ctx, "get:expiring", None, 1)
            .await
            .expect_err("fixture"),
    );
    println!("after 61 s: {expired}");
    assert!(
        expired.contains("-> None"),
        "an expired entry must read as a miss: {expired}"
    );
    // The host removes it on the miss, so the row does not linger.
    let still_there = store.peek("expiring");
    assert!(still_there.is_none(), "the expired entry must be removed");
}

// --------------------------------------------------------------------------- //
// 4. config-get scope
// --------------------------------------------------------------------------- //

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn config_get_only_returns_declared_keys() {
    let store = Arc::new(plugin_runner::MemoryCacheStore::new());
    let transport = ScriptedTransport::always(200, "{}");
    let mut config = BTreeMap::new();
    // Declared in the example manifest's `config_keys`.
    config.insert("hello.api_key".to_string(), "SECRET-OK".to_string());
    // NOT declared — must be unreachable even though the host was handed it.
    config.insert(
        "tmdb_access_token".to_string(),
        "SECRET-MUST-NOT-LEAK".to_string(),
    );
    config.insert(
        "auth_secret".to_string(),
        "SECRET-MUST-NOT-LEAK".to_string(),
    );

    // The host filters on load, so even a caller that passes the whole config
    // object cannot widen the surface.
    let Some(runner) = runner(Arc::clone(&transport), None, store, config) else {
        eprintln!("SKIP: example component unavailable");
        return;
    };
    let ctx = ScrapeContext::new("hello");

    let declared = message(
        &runner
            .search(&ctx, "cfg:hello.api_key", None, 1)
            .await
            .expect_err("fixture"),
    );
    println!("declared key: {declared}");
    assert!(
        declared.contains("SECRET-OK"),
        "a declared key must be readable: {declared}"
    );

    for undeclared in ["tmdb_access_token", "auth_secret", "hello.other"] {
        let text = message(
            &runner
                .search(&ctx, &format!("cfg:{undeclared}"), None, 1)
                .await
                .expect_err("fixture"),
        );
        println!("undeclared key {undeclared}: {text}");
        assert!(
            text.contains("-> None"),
            "`{undeclared}` must be unreachable: {text}"
        );
        assert!(
            !text.contains("SECRET-MUST-NOT-LEAK"),
            "`{undeclared}` leaked its value: {text}"
        );
    }
}
