//! The policy around a scripted transport, on a paused clock.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use mt_net::{
    fetch_image, Client, Hop, Hosts, NetError, Policy, Request, Response, SendFuture, Source,
    Transport, IMAGE_TIMEOUT, MAX_BODY,
};
use tokio::time::Instant;

/// Plays back responses in order, each after `delay`, and records every hop.
#[derive(Debug, Default)]
struct Script {
    responses: Mutex<VecDeque<Response>>,
    hops: Mutex<Vec<(Instant, Hop)>>,
    delay: Duration,
}

impl Script {
    fn new(responses: impl IntoIterator<Item = Response>) -> Arc<Self> {
        Self::slow(Duration::ZERO, responses)
    }

    fn slow(delay: Duration, responses: impl IntoIterator<Item = Response>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into_iter().collect()),
            hops: Mutex::default(),
            delay,
        })
    }

    fn urls(&self) -> Vec<String> {
        let hops = self.hops.lock().unwrap();
        hops.iter().map(|(_, hop)| hop.url.to_string()).collect()
    }

    fn starts(&self) -> Vec<Instant> {
        let hops = self.hops.lock().unwrap();
        hops.iter().map(|(start, _)| *start).collect()
    }

    fn header_names(&self, hop: usize) -> Vec<String> {
        let hops = self.hops.lock().unwrap();
        let headers = &hops[hop].1.headers;
        headers.iter().map(|(name, _)| name.clone()).collect()
    }
}

impl Transport for Script {
    fn send(&self, hop: Hop) -> SendFuture<'_> {
        self.hops.lock().unwrap().push((Instant::now(), hop));
        let response = self.responses.lock().unwrap().pop_front();
        Box::pin(async move {
            tokio::time::sleep(self.delay).await;
            response.ok_or_else(|| NetError::Upstream("script exhausted".to_string()))
        })
    }
}

fn reply(status: u16, headers: &[(&str, &str)], body: &'static str) -> Response {
    Response {
        status,
        headers: headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        body: Bytes::from_static(body.as_bytes()),
    }
}

fn to(location: &str) -> Response {
    reply(302, &[("Location", location)], "")
}

fn policy() -> Policy {
    Policy {
        source: Source::Builtin,
        hosts: Hosts::new(["a.example", "b.example"]).unwrap(),
        min_interval: Duration::ZERO,
        timeout: Duration::from_secs(10),
        max_body: MAX_BODY,
        max_redirects: 5,
    }
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

async fn get(script: &Arc<Script>, url: &str) -> Result<Response, NetError> {
    let client = Client::new(Arc::clone(script) as Arc<dyn Transport>, policy());
    client.fetch(Request::get(url), soon()).await
}

#[tokio::test(start_paused = true)]
async fn every_hop_is_checked_against_the_allowlist() {
    let script = Script::new([to("https://evil.example/x?api_key=secret")]);
    let refused = get(&script, "https://a.example/").await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        "`https://a.example` 跳转到了 `https://evil.example`，后者不在允许访问的名单内"
    );
    assert_eq!(script.urls(), ["https://a.example/"]);

    let script = Script::new([]);
    let refused = get(&script, "https://evil.example/").await.unwrap_err();
    assert_eq!(refused, NetError::HostNotAllowed("evil.example".into()));
    assert!(script.urls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_configured_site_that_moved_names_the_address_to_configure() {
    let script = Script::new([to("https://www.mirror.example/movies?key=secret")]);
    let hosts = Hosts::default().with_host_of("http://mirror.example");
    let client = Client::new(
        Arc::clone(&script) as Arc<dyn Transport>,
        Policy {
            hosts: hosts.unwrap(),
            ..policy()
        },
    );
    let request = Request::get("http://mirror.example/movies");
    let refused = client.fetch(request, soon()).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        "`http://mirror.example` 跳转到了 `https://www.mirror.example`，后者不在允许访问的名单内\
         。请在设置里直接填写最终地址 `https://www.mirror.example`"
    );
    assert_eq!(script.urls(), ["http://mirror.example/movies"]);
}

#[tokio::test(start_paused = true)]
async fn a_relative_location_resolves_like_any_url() {
    for (location, expected) in [
        ("?page=2", "https://a.example/movies/list?page=2"),
        ("next", "https://a.example/movies/next"),
        ("../tv/1", "https://a.example/tv/1"),
        ("/root", "https://a.example/root"),
        ("//b.example/x", "https://b.example/x"),
    ] {
        let script = Script::new([to(location), reply(200, &[], "")]);
        get(&script, "https://a.example/movies/list?page=1")
            .await
            .unwrap();
        assert_eq!(script.urls()[1], expected, "{location}");
    }
    let script = Script::new([to("file:///etc/passwd")]);
    let refused = get(&script, "https://a.example/").await.unwrap_err();
    assert_eq!(refused, NetError::InvalidUrl);
}

#[tokio::test(start_paused = true)]
async fn credentials_stay_with_the_origin_they_were_sent_to() {
    let headers = ["Authorization", "Cookie", "X-Api-Key", "Accept", "Host"];
    for (from, location, expected) in [
        ("https://a.example/", "https://b.example/", &["Accept"][..]),
        ("https://a.example/", "https://a.example:8443/", &["Accept"]),
        ("https://a.example/", "http://a.example/", &["Accept"]),
        ("https://a.example/", "/next", &headers[..4]),
        ("http://a.example/", "https://a.example/", &headers[..4]),
    ] {
        let script = Script::new([to(location), reply(200, &[], "")]);
        let client = Client::new(Arc::clone(&script) as Arc<dyn Transport>, policy());
        let request = Request {
            headers: headers.map(|it| (it.to_string(), "v".to_string())).to_vec(),
            ..Request::get(from)
        };
        client.fetch(request, soon()).await.unwrap();
        assert_eq!(script.header_names(0), headers[..4], "{from}");
        assert_eq!(script.header_names(1), expected, "{from} -> {location}");
    }
}

#[tokio::test(start_paused = true)]
async fn redirects_rewrite_the_method_like_httpx() {
    for (method, status, expected) in [
        ("POST", 301, "GET"),
        ("PUT", 301, "PUT"),
        ("PUT", 302, "GET"),
        ("HEAD", 303, "HEAD"),
        ("POST", 307, "POST"),
    ] {
        let moved = reply(status, &[("location", "/next")], "");
        let script = Script::new([moved, reply(200, &[], "")]);
        let client = Client::new(Arc::clone(&script) as Arc<dyn Transport>, policy());
        let request = Request {
            method: method.to_string(),
            body: Some(Bytes::from_static(b"x")),
            ..Request::get("https://a.example/")
        };
        client.fetch(request, soon()).await.unwrap();
        let hops = script.hops.lock().unwrap();
        assert_eq!(hops[1].1.method, expected, "{method} {status}");
        assert_eq!(hops[1].1.body.is_some(), expected == method);
    }
}

#[tokio::test(start_paused = true)]
async fn redirect_and_size_limits_hold() {
    let script = Script::new((0..9).map(|_| to("/again")));
    let refused = get(&script, "https://a.example/").await.unwrap_err();
    assert_eq!(refused, NetError::TooManyRedirects(5));
    assert_eq!(script.urls().len(), 6);

    let script = Script::new([Response {
        body: vec![0; MAX_BODY as usize + 1].into(),
        ..reply(200, &[], "")
    }]);
    let generous = Policy {
        max_body: u64::MAX,
        ..policy()
    };
    let client = Client::new(script, generous);
    let refused = client.fetch(Request::get("https://a.example/"), soon());
    assert_eq!(refused.await.unwrap_err(), NetError::TooLarge(MAX_BODY));

    // httpx hands back a redirect that names no target.
    let script = Script::new([reply(302, &[], "body")]);
    let response = get(&script, "https://a.example/").await.unwrap();
    assert_eq!(response.status, 302);
}

fn spaced(script: &Arc<Script>) -> Client {
    let spaced = Policy {
        min_interval: Duration::from_secs(3),
        ..policy()
    };
    Client::new(Arc::clone(script) as Arc<dyn Transport>, spaced)
}

#[tokio::test(start_paused = true)]
async fn hops_start_at_least_the_interval_apart_across_clones() {
    let script = Script::new([to("/2"), reply(200, &[], ""), reply(200, &[], "")]);
    let client = spaced(&script);
    let other = client.with_hosts(Hosts::new(["b.example"]).unwrap());
    let (one, two) = tokio::join!(
        client.fetch(Request::get("https://a.example/1"), soon()),
        other.fetch(Request::get("https://b.example/3"), soon()),
    );
    one.unwrap();
    two.unwrap();
    let starts = script.starts();
    for pair in starts.windows(2) {
        assert!(pair[1] - pair[0] >= Duration::from_secs(3), "{starts:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn one_deadline_covers_the_spacing_and_every_hop() {
    // Hops at 0 s, 3 s and 6 s, each answered after 1 s: the third would start too late.
    let script = Script::slow(Duration::from_secs(1), (0..9).map(|_| to("/again")));
    let started = Instant::now();
    let client = spaced(&script);
    let deadline = started + Duration::from_secs(5);
    let late = client.fetch(Request::get("https://a.example/"), deadline);
    assert_eq!(late.await.unwrap_err(), NetError::Timeout);
    assert!(started.elapsed() <= Duration::from_secs(5));
    assert_eq!(script.urls().len(), 2);

    // A request already past its deadline never starts, nor uses up a turn.
    let expired = client.fetch(Request::get("https://a.example/"), started);
    assert_eq!(expired.await.unwrap_err(), NetError::Timeout);
    assert_eq!(script.urls().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn images_come_only_from_the_artwork_hosts() {
    let image = || reply(200, &[("content-type", "image/webp")], "RIFF");
    let fetch = |script: Arc<Script>, url: &'static str| async move {
        let headers = [("Referer".to_string(), "https://x.example".to_string())];
        let none = Hosts::default();
        let result = fetch_image(script.as_ref(), &none, url, &headers, IMAGE_TIMEOUT).await;
        (result, script)
    };

    let redirected = Script::new([to("https://lain.bgm.tv/b.webp"), image()]);
    let (result, script) = fetch(redirected, "https://image.tmdb.org/a.jpg").await;
    assert_eq!(result.unwrap().content_type, "image/webp");
    assert_eq!(script.header_names(1), ["Referer"]);

    let untyped = Script::new([reply(200, &[], "x")]);
    let (result, _) = fetch(untyped, "http://www.javdatabase.com/a").await;
    assert_eq!(result.unwrap().content_type, "image/jpeg");

    for (script, url, refusal) in [
        (
            Script::new([]),
            "https://evil.example/a.jpg",
            NetError::HostNotAllowed("evil.example".into()),
        ),
        (
            Script::new([to("http://127.0.0.1/a.jpg")]),
            "https://image.tmdb.org/a.jpg",
            NetError::HostNotAllowed("127.0.0.1".into()),
        ),
        (Script::new([]), "/cover.jpg", NetError::InvalidUrl),
        (
            Script::new([reply(200, &[("content-type", "text/html")], "")]),
            "https://bgm.tv/a.jpg",
            NetError::NotAnImage,
        ),
        (
            Script::new([reply(404, &[], "")]),
            "https://bgm.tv/a.jpg",
            NetError::Status(404),
        ),
        (
            Script::new([reply(304, &[], "")]),
            "https://bgm.tv/a.jpg",
            NetError::Status(304),
        ),
        (
            Script::new((0..9).map(|_| to("/again.jpg"))),
            "https://bgm.tv/a.jpg",
            NetError::TooManyRedirects(4),
        ),
    ] {
        let (result, script) = fetch(script, url).await;
        assert_eq!(result.unwrap_err(), refusal, "{url}");
        assert!(script.urls().len() <= 5);
    }
}

// DIFF-140
#[tokio::test(start_paused = true)]
async fn images_of_uploaded_plugins_keep_every_other_rule() {
    let image = || reply(200, &[("content-type", "image/png")], "PNG");
    let fetch = |script: Arc<Script>, url: &'static str| async move {
        let headers = [("Referer".to_string(), "https://x.example".to_string())];
        let plugins = Hosts::new(["covers.example", "10.0.0.9"]).unwrap();
        let result = fetch_image(script.as_ref(), &plugins, url, &headers, IMAGE_TIMEOUT).await;
        (result, script)
    };

    // Each hop is judged by its own host, whichever kind of host the first one was.
    let script = Script::new([
        to("https://image.tmdb.org/b.png"),
        to("https://cdn.covers.example/c.png"),
        image(),
    ]);
    let (result, script) = fetch(script, "https://covers.example/a.png").await;
    assert_eq!(result.unwrap().bytes, "PNG");
    let sources: Vec<_> = {
        let hops = script.hops.lock().unwrap();
        hops.iter().map(|(_, hop)| hop.source).collect()
    };
    let (third_party, builtin) = (Source::ThirdParty, Source::Builtin);
    assert_eq!(sources, [third_party, builtin, third_party]);
    assert_eq!(script.header_names(0), ["User-Agent"]);
    assert_eq!(script.header_names(1), ["Referer"]);

    // An address may be listed, but whether it is local is still up to the transport.
    let (_, script) = fetch(Script::new([image()]), "http://10.0.0.9/a.png").await;
    assert_eq!(script.hops.lock().unwrap()[0].1.source, third_party);

    let url = "https://covers.example/a.png";
    for (script, refusal) in [
        (
            Script::new([to("https://evil.example/a.png")]),
            NetError::HostNotAllowed("evil.example".into()),
        ),
        (
            Script::new([to("http://127.0.0.1/a.png")]),
            NetError::HostNotAllowed("127.0.0.1".into()),
        ),
        (
            Script::new([reply(200, &[("content-type", "text/html")], "")]),
            NetError::NotAnImage,
        ),
        (
            Script::new((0..9).map(|_| to("/again.png"))),
            NetError::TooManyRedirects(4),
        ),
    ] {
        let (result, script) = fetch(script, url).await;
        assert_eq!(result.unwrap_err(), refusal);
        let hops = script.hops.lock().unwrap();
        assert!(hops.iter().all(|(_, hop)| hop.max_body == MAX_BODY));
    }
}

#[test]
fn debug_output_carries_no_credentials() {
    let url = "https://someone:secret@a.example/3/search?api_key=secret#secret";
    let headers = vec![
        ("Authorization".to_string(), "Bearer secret".to_string()),
        ("X-Plugin-Key".to_string(), "secret".to_string()),
        ("Accept".to_string(), "text/html".to_string()),
    ];
    let request = Request {
        headers: headers.clone(),
        body: Some("password=secret".into()),
        ..Request::get(url)
    };
    let hop = Hop {
        method: "GET".to_string(),
        url: url.parse().unwrap(),
        headers,
        body: request.body.clone(),
        source: Source::Builtin,
        timeout: Duration::from_secs(1),
        deadline: Instant::now(),
        max_body: 1,
    };
    for text in [format!("{request:?}"), format!("{hop:?}")] {
        assert!(!text.contains("secret"), "{text}");
        assert!(text.contains(r#""a.example/3/search""#), "{text}");
        assert!(
            text.contains(r#"("Authorization", "<redacted>")"#),
            "{text}"
        );
        assert!(text.contains(r#"("Accept", "text/html")"#), "{text}");
    }
    let unusable = Request::get("someone:secret@a.example/?api_key=secret");
    assert!(!format!("{unusable:?}").contains("secret"));
}
