//! How calls are limited, merged, cancelled and refused.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use plugin_runner::{Operation, PluginRunner, RunnerConfig, ScrapeContext, Source};
use support::{config, report, search, Upstream};

async fn load(change: impl FnOnce(&mut RunnerConfig)) -> PluginRunner {
    let mut config = config(Arc::new(Upstream::default()));
    change(&mut config);
    PluginRunner::load(config).await.unwrap()
}

#[tokio::test]
async fn memory_is_capped_and_a_failed_call_leaves_the_next_one_alone() {
    const LIMIT: usize = 16 * 1024 * 1024;
    let runner = load(|config| config.manifest.resources.memory_bytes = LIMIT as u64).await;
    let message = report(&runner, "hog:1").await;
    let allocated = message
        .split(' ')
        .find_map(|word| word.parse::<usize>().ok());
    assert!(
        (LIMIT / 2..LIMIT).contains(&allocated.unwrap()),
        "{message}"
    );

    let context = ScrapeContext::default();
    let aborted = runner.call(&context, search(&"x".repeat(LIMIT)));
    let error = aborted.await.unwrap_err();
    assert_eq!(error.code(), "resource-exhausted", "{error}");
    let next = runner.call(&context, search("fine"));
    assert_eq!(next.await.unwrap()[0]["title"], "fine #0");
}

#[tokio::test]
async fn a_plugin_that_aborts_on_a_failed_allocation_only_loses_that_call() {
    let runner = load(|_| ()).await;
    let context = ScrapeContext::default();
    let aborted = runner.call(&context, search("hog-hard")).await;
    let error = aborted.unwrap_err();
    assert_eq!(error.code(), "resource-exhausted", "{error}");
    assert!(error.message().starts_with("插件内存超过上限"), "{error}");
    let next = runner.call(&context, search("fine")).await;
    assert_eq!(next.unwrap()[0]["title"], "fine #0");
}

#[tokio::test(flavor = "multi_thread")]
async fn uploaded_plugins_share_one_memory_limit_and_builtin_ones_do_not_wait() {
    let cache = tempfile::tempdir().unwrap();
    let directory = cache.path();
    let large = |id: &'static str, source, call_timeout_ms| {
        load(move |config| {
            config.manifest.id = id.to_string();
            config.manifest.resources.memory_bytes = 256 * 1024 * 1024;
            config.manifest.resources.call_timeout_ms = call_timeout_ms;
            config.source = source;
            config.cache_dir = Some(directory.to_path_buf());
        })
    };
    let busy = large("busy", Source::ThirdParty, 30_000).await;
    let impatient = large("impatient", Source::ThirdParty, 500).await;
    let patient = large("patient", Source::ThirdParty, 30_000).await;
    let builtin = large("builtin", Source::Builtin, 500).await;

    let context = ScrapeContext::default();
    let started = Instant::now();
    let (occupied, waited, ()) = tokio::join!(
        busy.call(&context, search("slow:3000")),
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            patient.call(&context, search("fine")).await.unwrap();
            started.elapsed()
        },
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            builtin.call(&context, search("fine")).await.unwrap();
            let refused = impatient.call(&context, search("fine")).await;
            let error = refused.unwrap_err();
            assert_eq!(error.code(), "resource-exhausted", "{error}");
            assert!(error.message().contains("占用内存过多"), "{error}");
            assert!(started.elapsed() < Duration::from_millis(2900));
        }
    );
    occupied.unwrap();
    assert!(waited >= Duration::from_secs(3), "{waited:?}");
    impatient.call(&context, search("fine")).await.unwrap();
}

#[tokio::test]
async fn oversized_answers_and_arguments_are_refused() {
    const MIB: usize = 1024 * 1024;
    let cache = tempfile::tempdir().unwrap();
    let runner = load(|config| {
        config.manifest.resources.memory_bytes = 256 * MIB as u64;
        config.cache_dir = Some(cache.path().to_path_buf());
    })
    .await;
    let context = ScrapeContext::default();
    let refusal = async |query: String| {
        let refused = runner.call(&context, search(&query)).await;
        let error = refused.unwrap_err();
        assert_eq!(error.code(), "resource-exhausted", "{error}");
        error.message().to_string()
    };
    let handed_over = "插件一次交出的内容超过 16 MiB";
    assert_eq!(refusal("x".repeat(17 * MIB)).await, handed_over);
    let stored = format!("put:k={}", "x".repeat(17 * MIB));
    assert_eq!(refusal(stored).await, handed_over);
    // Six times the size once it is written as JSON.
    let escaped = "\u{1}".repeat(3 * MIB);
    assert_eq!(refusal(escaped).await, "插件返回的内容超过 16 MiB");

    let title = "x".repeat(4 * MIB);
    let answer = runner.call(&context, search(&title)).await.unwrap();
    assert_eq!(answer[0]["title"], format!("{title} #0"));
}

#[tokio::test]
async fn one_time_budget_covers_computing_and_waiting_for_the_upstream() {
    let upstream = Upstream::slow(Duration::from_secs(5));
    let mut config = config(upstream);
    config.manifest.resources.call_timeout_ms = 300;
    config.manifest.resources.max_concurrency = 1;
    let runner = PluginRunner::load(config).await.unwrap();
    let exceeded = "插件执行时间超过上限";
    let waiting = format!("{exceeded}。最近一次请求失败：请求上游超时");
    for (query, message) in [
        ("spin", exceeded),
        ("http:http://api.example.test/", &waiting),
    ] {
        let started = Instant::now();
        let result = runner.call(&ScrapeContext::default(), search(query)).await;
        let error = result.unwrap_err();
        assert_eq!(
            (error.code(), error.message()),
            ("resource-exhausted", message)
        );
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(290),
            "{query}: {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(1), "{query}: {elapsed:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_more_than_the_allowed_calls_run_at_once() {
    let upstream = Upstream::slow(Duration::from_millis(300));
    let mut config = config(upstream.clone());
    config.manifest.resources.max_concurrency = 2;
    // Waiting for a slot must not use up the time of the call itself.
    config.manifest.resources.call_timeout_ms = 500;
    let runner = PluginRunner::load(config).await.unwrap();
    let started = Instant::now();
    let calls = (0..4).map(|number| {
        let url = format!("http:http://api.example.test/{number}");
        let runner = &runner;
        async move { report(runner, &url).await }
    });
    let mut calls: Vec<_> = calls.map(Box::pin).collect();
    let (d, c, b, a) = (calls.pop(), calls.pop(), calls.pop(), calls.pop());
    let reports = tokio::join!(a.unwrap(), b.unwrap(), c.unwrap(), d.unwrap());
    for report in [reports.0, reports.1, reports.2, reports.3] {
        assert_eq!(report, "status=200 body=hi headers=0");
    }
    assert!(started.elapsed() >= Duration::from_millis(600));
    assert_eq!(upstream.urls().len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_calls_that_agree_in_everything_share_one_run() {
    let upstream = Upstream::slow(Duration::from_millis(100));
    let runner = PluginRunner::load(config(upstream.clone())).await.unwrap();
    let context = ScrapeContext::default();
    let fetch = |media_type: Option<&str>| Operation::Search {
        query: "http:http://api.example.test/".to_string(),
        media_type: media_type.map(str::to_string),
        limit: 1,
    };

    let same = tokio::join!(
        runner.call(&context, fetch(None)),
        runner.call(&context, fetch(None))
    );
    assert_eq!(same.0, same.1);
    assert_eq!(upstream.urls().len(), 1);

    let (tv, library) = (Some("tv".to_string()), "/media/a".to_string());
    let hinted = ScrapeContext {
        media_type_hint: tv,
        ..context.clone()
    };
    let elsewhere = ScrapeContext {
        library_root: library,
        ..context.clone()
    };
    let bypass = ScrapeContext {
        bypass_cache: true,
        ..context.clone()
    };
    let _ = tokio::join!(
        runner.call(&context, fetch(None)),
        runner.call(&context, fetch(Some("tv"))),
        runner.call(&hinted, fetch(None)),
        runner.call(&elsewhere, fetch(None)),
        runner.call(&bypass, fetch(None)),
        runner.call(&bypass, fetch(None)),
    );
    assert_eq!(upstream.urls().len(), 7);
}

#[tokio::test(flavor = "multi_thread")]
async fn simultaneous_movie_and_tv_calls_keep_their_own_results() {
    let upstream = Arc::new(Upstream {
        delay: Duration::from_millis(100),
        numbered: true,
        ..Upstream::default()
    });
    let runner = PluginRunner::load(config(upstream)).await.unwrap();
    let context = |scraper: &str| ScrapeContext {
        scraper_name: scraper.to_string(),
        ..ScrapeContext::default()
    };
    let (movie, tv) = (context("tmdb_movie"), context("tmdb_tv"));

    // The same request under both names: two runs, so two numbered answers.
    let query = "http:http://api.example.test/";
    let (first, second) = tokio::join!(
        support::report_with(&runner, &movie, query),
        support::report_with(&runner, &tv, query),
    );
    let mut answers = [first, second];
    answers.sort();
    let expected = ["1", "2"].map(|body| format!("status=200 body={body} headers=0"));
    assert_eq!(answers, expected);

    // The same id is a different title for a movie and a series.
    let detail = |media_type: &str| Operation::Detail {
        source_id: "603".to_string(),
        media_type: Some(media_type.to_string()),
    };
    let (first, second) = tokio::join!(
        runner.call(&movie, detail("movie")),
        runner.call(&tv, detail("tv")),
    );
    assert_eq!(first.unwrap()["tmdb-type"], "movie");
    assert_eq!(second.unwrap()["tmdb-type"], "tv");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_stops_when_nobody_waits_for_it_any_more() {
    let runner = load(|config| config.manifest.resources.max_concurrency = 1).await;
    let context = ScrapeContext::default();
    let within = |limit, query| {
        let call = runner.call(&context, search(query));
        tokio::time::timeout(Duration::from_millis(limit), call)
    };

    // The endless call held the only slot; the guest hands over every 50 ms.
    within(100, "spin").await.unwrap_err();
    within(1000, "next").await.unwrap().unwrap();

    // One of two callers leaving does not disturb the other.
    let (patient, hasty) = tokio::join!(within(2000, "slow:400"), within(100, "slow:400"));
    assert!(patient.unwrap().is_ok() && hasty.is_err());
}
