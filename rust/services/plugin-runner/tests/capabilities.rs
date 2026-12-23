//! What a plugin can reach through the host: the network, its cache and its configuration.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use plugin_runner::{PluginRunner, RunnerConfig, ScrapeContext, Source, TIMEOUT_KEY};
use support::{config, report, report_with, strings, FakeClock, Upstream};

#[tokio::test]
async fn only_listed_hosts_are_reached_on_every_hop() {
    let upstream = Arc::new(Upstream {
        redirects: strings([("sub.api.example.test", "https://evil.example/x")]),
        ..Upstream::default()
    });
    let runner = PluginRunner::load(config(upstream.clone())).await.unwrap();

    let direct = report(&runner, "http:https://evil.example/x").await;
    assert_eq!(direct, refused("evil.example"));
    assert!(upstream.urls().is_empty());

    let redirected = report(&runner, "http:http://sub.api.example.test/").await;
    assert_eq!(
        redirected,
        "fetch-error: `http://sub.api.example.test` 跳转到了 `https://evil.example`，\
         后者不在允许访问的名单内"
    );
    let answered = report(&runner, "http:http://api.example.test/a").await;
    assert_eq!(answered, "status=200 body=hi headers=0");
    assert_eq!(
        upstream.urls(),
        ["http://sub.api.example.test/", "http://api.example.test/a"]
    );
}

// DIFF-091: `mt-net` checks addresses by this source, which must survive redirects.
#[tokio::test]
async fn every_hop_carries_the_source_the_host_recorded() {
    for source in [Source::Builtin, Source::ThirdParty] {
        let upstream = Arc::new(Upstream {
            redirects: strings([("sub.api.example.test", "http://api.example.test/")]),
            ..Upstream::default()
        });
        let runner = PluginRunner::load(RunnerConfig {
            source,
            ..config(upstream.clone())
        });
        let runner = runner.await.unwrap();
        report(&runner, "http:http://sub.api.example.test/").await;
        let hops = upstream.hops.lock().unwrap();
        let sources: Vec<_> = hops.iter().map(|hop| hop.source).collect();
        assert_eq!(sources, [source, source]);
    }
}

#[tokio::test]
async fn requests_start_at_least_the_interval_apart() {
    let upstream = Upstream::slow(Duration::from_millis(100));
    let mut config = config(upstream.clone());
    config.manifest.net.min_interval_ms = 300;
    let runner = PluginRunner::load(config).await.unwrap();
    let started = Instant::now();
    report(&runner, "http:http://api.example.test/1").await;
    // New configuration must not reset the interval.
    runner.set_config(strings([("hello.api_key", "k")]));
    report(&runner, "http:http://api.example.test/2").await;
    assert!(started.elapsed() >= Duration::from_millis(400));
}

#[tokio::test]
async fn each_request_waits_only_as_long_as_the_user_allows() {
    let upstream = Arc::new(Upstream::default());
    let mut config = config(upstream.clone());
    config.manifest.net.timeout_ms = 45_000;
    let runner = PluginRunner::load(config).await.unwrap();
    let waited = |query: &'static str| {
        let (runner, upstream) = (&runner, &upstream);
        async move {
            report(runner, query).await;
            let hops = upstream.hops.lock().unwrap();
            hops.last().unwrap().timeout.as_secs_f64()
        }
    };
    let whole = "http:http://api.example.test/";
    assert_eq!(waited(whole).await, 10.0);
    for (setting, seconds) in [
        ("30", 30.0),
        ("2.5", 2.5),
        ("0", 1.0),
        ("-3", 1.0),
        ("600", 45.0), // what the manifest allows
        ("inf", 10.0),
        ("soon", 10.0),
        ("20.0", 20.0),
    ] {
        runner.set_config(strings([(TIMEOUT_KEY, setting)]));
        assert_eq!(waited(whole).await, seconds, "{setting}");
    }
    assert_eq!(waited("wait:3000:http://api.example.test/").await, 3.0);
    assert_eq!(waited("wait:40000:http://api.example.test/").await, 20.0);
    // The plugin did not ask to read it.
    let read = report(&runner, "cfg:scraper_http_timeout").await;
    assert_eq!(read, "cfg: scraper_http_timeout -> None");
}

#[tokio::test]
async fn a_cached_value_is_read_until_bypassed_or_expired() {
    let directory = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let runner = PluginRunner::load(RunnerConfig {
        cache_dir: Some(directory.path().to_path_buf()),
        clock: clock.clone(),
        ..config(Arc::new(Upstream::default()))
    });
    let runner = runner.await.unwrap();
    let bypass = ScrapeContext {
        bypass_cache: true,
        ..ScrapeContext::default()
    };
    assert!(report(&runner, "io:k").await.starts_with("io: before=None"));
    assert_ne!(report(&runner, "get:k").await, "get: k -> None");
    assert_eq!(
        report_with(&runner, &bypass, "get:k").await,
        "get: k -> None"
    );

    // Written while bypassing, and there afterwards.
    report_with(&runner, &bypass, "put:new=1").await;
    assert_eq!(report(&runner, "get:new").await, "get: new -> Some(\"1\")");
    report(&runner, "put:new=[]").await;
    assert_eq!(report(&runner, "get:new").await, "get: new -> None");

    // The plugin asks for far more than the 3600 s its manifest allows.
    report(&runner, "ttl:long=999999").await;
    clock.advance(3600);
    assert_ne!(report(&runner, "get:long").await, "get: long -> None");
    assert_eq!(report(&runner, "get:k").await, "get: k -> None");
    clock.advance(1);
    assert_eq!(report(&runner, "get:long").await, "get: long -> None");
}

#[tokio::test]
async fn plugins_sharing_a_cache_directory_do_not_see_each_other() {
    let directory = tempfile::tempdir().unwrap();
    let load = |id: &str| {
        let mut config = config(Arc::new(Upstream::default()));
        config.manifest.set_id(id.to_string()).unwrap();
        config.cache_dir = Some(directory.path().to_path_buf());
        PluginRunner::load(config)
    };
    let (one, two) = (load("one").await.unwrap(), load("two").await.unwrap());
    report(&one, "put:k=1").await;
    assert_eq!(report(&two, "get:k").await, "get: k -> None");
    assert_eq!(report(&one, "get:k").await, "get: k -> Some(\"1\")");

    // A restarted process finds what the last one stored.
    let again = load("one").await.unwrap();
    assert_eq!(report(&again, "get:k").await, "get: k -> Some(\"1\")");
}

#[tokio::test]
async fn configuration_is_limited_to_declared_keys_and_can_change() {
    let load = |source| {
        let mut config = config(Arc::new(Upstream::default()));
        config
            .manifest
            .config_keys
            .push("tmdb_access_token".to_string());
        config.source = source;
        PluginRunner::load(config)
    };
    let values = |key| {
        strings([
            ("hello.api_key", key),
            ("other", "x"),
            ("tmdb_access_token", "t"),
        ])
    };
    let builtin = load(Source::Builtin).await.unwrap();
    assert_eq!(
        report(&builtin, "cfg:hello.api_key").await,
        "cfg: hello.api_key -> None"
    );
    builtin.set_config(values("1"));
    assert_eq!(
        report(&builtin, "cfg:hello.api_key").await,
        "cfg: hello.api_key -> Some(\"1\")"
    );
    builtin.set_config(values("2"));
    assert_eq!(
        report(&builtin, "cfg:hello.api_key").await,
        "cfg: hello.api_key -> Some(\"2\")"
    );
    assert_eq!(report(&builtin, "cfg:other").await, "cfg: other -> None");
    let token = "cfg:tmdb_access_token";
    assert_eq!(
        report(&builtin, token).await,
        "cfg: tmdb_access_token -> Some(\"t\")"
    );

    // Declared or not, the user's credentials stay with the built-in plugins.
    let third_party = load(Source::ThirdParty).await.unwrap();
    third_party.set_config(values("1"));
    assert_eq!(
        report(&third_party, token).await,
        "cfg: tmdb_access_token -> None"
    );
}

#[tokio::test]
async fn an_uploaded_plugin_does_not_see_credentials_in_an_address() {
    let load = |source| {
        let mut config = config(Arc::new(Upstream::default()));
        config.source = source;
        PluginRunner::load(config)
    };
    let (builtin, third_party) = (load(Source::Builtin), load(Source::ThirdParty));
    let (builtin, third_party) = (builtin.await.unwrap(), third_party.await.unwrap());
    for (value, visible) in [
        ("https://me:pw@a.example/x?y=1", "https://a.example/x?y=1"),
        ("http://token@a.example:81/", "http://a.example:81/"),
        ("https://a.example", "https://a.example"),
        ("me@example", "me@example"),
    ] {
        let read = |visible| format!("cfg: hello.api_key -> Some({visible:?})");
        builtin.set_config(strings([("hello.api_key", value)]));
        assert_eq!(report(&builtin, "cfg:hello.api_key").await, read(value));
        third_party.set_config(strings([("hello.api_key", value)]));
        let seen = report(&third_party, "cfg:hello.api_key").await;
        assert_eq!(seen, read(visible));
    }
}

/// The example plugin as a built-in one that also follows the address in its config key.
fn mirrored(upstream: Arc<Upstream>) -> RunnerConfig {
    let mut config = config(upstream);
    config.manifest.permissions.net_from_config = vec!["hello.api_key".to_string()];
    config.source = Source::Builtin;
    config
}

fn refused(host: &str) -> String {
    format!("fetch-error: 主机 `{host}` 不在插件清单 permissions.net 白名单内")
}

#[tokio::test]
async fn the_allowlist_follows_the_configured_address() {
    let runner = PluginRunner::load(mirrored(Arc::default())).await.unwrap();
    let set = |address| runner.set_config(strings([("hello.api_key", address)]));
    let fetch = |url: &str| {
        let query = format!("http:{url}");
        let runner = &runner;
        async move { report(runner, &query).await }
    };
    let answered = "status=200 body=hi headers=0";
    let (one, two) = ("https://one.example/x", "https://two.example:8443/x");

    assert_eq!(fetch(one).await, refused("one.example"));
    set("https://one.example/");
    assert_eq!(fetch(one).await, answered);
    let subdomain = fetch("https://sub.one.example/").await;
    assert_eq!(subdomain, refused("sub.one.example"));

    set("https://two.example:8443");
    assert_eq!(fetch(two).await, answered);
    assert_eq!(fetch(one).await, refused("one.example"));

    for unusable in ["two.example:8443", "ftp://two.example:8443", ""] {
        set(unusable);
        assert_eq!(fetch(two).await, refused("two.example:8443"), "{unusable}");
        assert_eq!(fetch("http://api.example.test/").await, answered);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_call_keeps_the_allowlist_it_started_with() {
    let upstream = Arc::new(Upstream {
        delay: Duration::from_millis(300),
        redirects: strings([("api.example.test", "https://one.example/x")]),
        ..Upstream::default()
    });
    let runner = PluginRunner::load(mirrored(upstream)).await.unwrap();
    runner.set_config(strings([("hello.api_key", "https://one.example")]));
    let query = "http:http://api.example.test/";
    let change = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        runner.set_config(strings([("hello.api_key", "https://two.example")]));
        // Identical to the running call, but under the new configuration.
        report(&runner, query).await
    };
    let (running, later) = tokio::join!(report(&runner, query), change);
    assert_eq!(running, "status=200 body=hi headers=0");
    assert_eq!(
        later,
        "fetch-error: `http://api.example.test` 跳转到了 `https://one.example`，\
         后者不在允许访问的名单内"
    );
}

#[tokio::test]
async fn an_uploaded_plugin_cannot_take_hosts_from_the_configuration() {
    let error = PluginRunner::load(RunnerConfig {
        source: Source::ThirdParty,
        ..mirrored(Arc::default())
    });
    let error = error.await.unwrap_err();
    assert_eq!(error.code(), "manifest", "{error}");
}
