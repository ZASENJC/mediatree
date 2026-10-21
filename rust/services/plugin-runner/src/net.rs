//! Host-side network policy for `http-fetch`.
//!
//! Every rule in `03-contracts.md` section 8 that a plugin might otherwise
//! bypass lives here, and the transport is injected so the tests can drive the
//! policy without a socket:
//!
//! 1. **Allowlist** — only hosts in the manifest's `permissions.net`.
//! 2. **Per-hop redirect re-check** — the host follows redirects itself instead
//!    of letting the HTTP client do it, so hop 2 of a redirect chain is checked
//!    exactly like hop 1. `reqwest`'s `Policy::none()` is what makes this
//!    possible; letting the client follow would check only the first URL.
//! 3. **Body cap** — 8 MiB, enforced while reading, so a hostile/broken upstream
//!    cannot stream the host out of memory before the check.
//! 4. **`min_interval_ms`** — "start-to-start" spacing (B5 Q1: Javdatabase's
//!    3 s is measured from the moment a request is *initiated*, not from the
//!    previous response). One lock plus one monotonic timestamp, and the waiting
//!    happens here — a plugin must never sleep itself.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::manifest::normalize_host;

/// One outbound request, after the host has validated it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

/// One response handed back to the plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The HTTP client, isolated so the policy is testable and so swapping the
/// implementation for `mt-net` later (once C7 lands) touches one file.
pub trait Transport: Send + Sync + std::fmt::Debug {
    /// A single request, with redirects **already disabled** on the client.
    ///
    /// `max_bytes` is the body ceiling: the transport must stop reading as soon
    /// as it is exceeded instead of buffering the whole body and letting the
    /// caller check afterwards. [`fetch_with_policy`] re-checks the length, so a
    /// transport that ignores the hint is still safe — only slower.
    fn send(&self, request: &HttpRequest, max_bytes: u64) -> Result<HttpResponse, String>;
}

/// Real transport: `reqwest` with redirects off and rustls only.
#[derive(Debug)]
pub struct ReqwestTransport {
    client: reqwest::blocking::Client,
}

impl ReqwestTransport {
    /// Build once per plugin process. Redirect following is disabled here and
    /// reimplemented in [`fetch_with_policy`].
    pub fn new() -> Result<Self, String> {
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(false)
            .build()
            .map_err(|error| format!("无法创建 HTTP 客户端：{error}"))?;
        Ok(Self { client })
    }
}

impl Transport for ReqwestTransport {
    fn send(&self, request: &HttpRequest, max_bytes: u64) -> Result<HttpResponse, String> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|error| format!("非法 HTTP 方法 `{}`：{error}", request.method))?;
        let mut builder = self
            .client
            .request(method, &request.url)
            .timeout(request.timeout);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        let response = builder
            .send()
            .map_err(|error| format!("请求上游失败：{}", trim_error(&error.to_string())))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        // `Content-Length` first: a declared oversize body is rejected before a
        // single byte is buffered.
        if let Some(length) = response.content_length() {
            if length > max_bytes {
                return Err(format!(
                    "响应体超过上限 {max_bytes} 字节（声明 Content-Length={length}）"
                ));
            }
        }
        let mut body: Vec<u8> = Vec::new();
        let mut reader = response;
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let read = std::io::Read::read(&mut reader, &mut chunk)
                .map_err(|error| format!("读取上游响应失败：{}", trim_error(&error.to_string())))?;
            if read == 0 {
                break;
            }
            // Checked *before* extending, so the peak allocation stays inside the
            // cap no matter how the upstream chunks the body.
            if body.len() as u64 + read as u64 > max_bytes {
                return Err(format!("响应体超过上限 {max_bytes} 字节"));
            }
            body.extend_from_slice(&chunk[..read]);
        }
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

fn trim_error(message: &str) -> String {
    const LIMIT: usize = 200;
    let mut trimmed: String = message.chars().take(LIMIT).collect();
    if message.chars().count() > LIMIT {
        trimmed.push('…');
    }
    trimmed
}

/// A rejected `http-fetch`, with the reason the plugin (and the log) sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetError(pub String);

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The policy object: allowlist + spacing + caps.
#[derive(Debug)]
pub struct NetPolicy {
    allowlist: Vec<String>,
    min_interval: Duration,
    timeout_ceiling: Duration,
    max_response_bytes: u64,
    max_redirects: u32,
    /// `Instant` of the previous request's *start* (B5 Q1's start-to-start
    /// semantics) plus the lock that makes the read-modify-write atomic.
    last_start: Mutex<Option<Instant>>,
}

/// Fingerprint of the policy, for a log line at startup.
impl NetPolicy {
    /// Build from the manifest.
    pub fn from_manifest(manifest: &crate::manifest::Manifest) -> Self {
        Self {
            allowlist: manifest.net_allowlist().into_iter().collect(),
            min_interval: Duration::from_millis(manifest.net.min_interval_ms),
            timeout_ceiling: Duration::from_millis(manifest.net.timeout_ms),
            max_response_bytes: manifest.net.max_response_bytes,
            max_redirects: manifest.net.max_redirects,
            last_start: Mutex::new(None),
        }
    }

    /// The declared hosts, sorted, for the startup log.
    pub fn allowlist(&self) -> &[String] {
        &self.allowlist
    }

    /// Spacing between two request *starts*.
    pub fn min_interval(&self) -> Duration {
        self.min_interval
    }

    /// Is `url`'s host on the allowlist? Returns the offending host when not.
    pub fn check_url(&self, url: &str) -> Result<(), NetError> {
        let host =
            host_of(url).ok_or_else(|| NetError(format!("无法解析请求 URL 的主机名：{url}")))?;
        if self
            .allowlist
            .iter()
            .any(|allowed| host_matches(allowed, &host))
        {
            Ok(())
        } else {
            Err(NetError(format!(
                "主机 `{host}` 不在插件清单 permissions.net 白名单内（{url}）"
            )))
        }
    }

    /// Block until the spacing has elapsed, then record the start. Called
    /// immediately before each hop so a redirect chain is spaced too.
    fn wait_for_interval(&self) {
        if self.min_interval.is_zero() {
            return;
        }
        let mut guard = self.last_start.lock().expect("net lock poisoned");
        if let Some(previous) = *guard {
            let elapsed = previous.elapsed();
            if elapsed < self.min_interval {
                std::thread::sleep(self.min_interval - elapsed);
            }
        }
        // Recorded *after* the wait and *before* the request, which is exactly
        // Python's `_last_request = time.monotonic()` placed before
        // `client.get()` (`javdb.py:31`).
        *guard = Some(Instant::now());
    }

    /// Effective per-request timeout: the smaller of what the plugin asked for
    /// and the manifest ceiling.
    fn effective_timeout(&self, requested: Duration) -> Duration {
        if requested.is_zero() {
            return self.timeout_ceiling;
        }
        requested.min(self.timeout_ceiling)
    }
}

/// Host extraction from a URL, normalized the same way the allowlist is.
///
/// Deliberately not `url::Url`: the policy must agree with
/// [`crate::manifest::normalize_host`] byte for byte, and going through a second
/// parser is how `user@host` spoofing gets reintroduced.
pub fn host_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => {}
        _ => return None,
    }
    normalize_host(rest)
}

/// Does an allowlist entry match the request host?
///
/// Exact match, or a subdomain of an allowed entry (`api.bgm.tv` allows
/// `api.bgm.tv`; `bgm.tv` allows `api.bgm.tv`). A **port** in the allowlist entry
/// must match exactly, so allowing `127.0.0.1:8080` does not allow
/// `127.0.0.1:9090`.
fn host_matches(allowed: &str, host: &str) -> bool {
    if allowed == host {
        return true;
    }
    if allowed.contains(':') {
        // An explicit port pins the match.
        return false;
    }
    host.rsplit_once(':')
        .map(|(bare, _port)| bare == allowed || bare.ends_with(&format!(".{allowed}")))
        .unwrap_or_else(|| host.ends_with(&format!(".{allowed}")))
}

/// Execute a request with the full policy: allowlist, per-hop redirect
/// re-check, body cap and spacing.
///
/// Every hop is:
/// 1. host checked against the allowlist,
/// 2. spaced by `min_interval`,
/// 3. sent with redirects off,
/// 4. body read with the 8 MiB cap applied **while** reading.
pub fn fetch_with_policy(
    policy: &NetPolicy,
    transport: &dyn Transport,
    request: &HttpRequest,
) -> Result<HttpResponse, NetError> {
    let mut current = request.clone();
    current.timeout = policy.effective_timeout(request.timeout);
    let mut hops = 0u32;

    loop {
        policy.check_url(&current.url)?;
        policy.wait_for_interval();
        let response = transport
            .send(&current, policy.max_response_bytes)
            .map_err(NetError)?;

        if !is_redirect(response.status) {
            if response.body.len() as u64 > policy.max_response_bytes {
                return Err(NetError(format!(
                    "响应体超过上限 {} 字节（插件清单 net.max_response_bytes）",
                    policy.max_response_bytes
                )));
            }
            return Ok(response);
        }

        hops += 1;
        if hops > policy.max_redirects {
            return Err(NetError(format!(
                "重定向次数超过上限 {}（插件清单 net.max_redirects）",
                policy.max_redirects
            )));
        }
        let location = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))
            .map(|(_, value)| value.clone())
            .ok_or_else(|| NetError("上游返回重定向但没有 Location 头".to_string()))?;
        // Relative Location values are resolved against the current URL so the
        // next iteration checks the host it will actually connect to.
        let next = resolve_location(&current.url, &location);
        policy.check_url(&next)?;
        current.url = next;
        // RFC 9110: a 303, and a 301/302 in response to a non-GET/HEAD, becomes
        // a GET without a body. Following `reqwest`'s default keeps the
        // behaviour identical to what a plugin would see from a plain client.
        if response.status == 303
            || (matches!(response.status, 301 | 302)
                && current.method != "GET"
                && current.method != "HEAD")
        {
            current.method = "GET".to_string();
            current.body = None;
        }
    }
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Resolve a `Location` header against the request URL.
fn resolve_location(base: &str, location: &str) -> String {
    if location.contains("://") {
        return location.to_string();
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        return location.to_string();
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    if location.starts_with('/') {
        return format!("{scheme}://{authority}{location}");
    }
    // Relative path: keep everything up to the last '/' of the base path.
    let base_path = &rest[authority.len()..];
    let prefix = match base_path.rfind('/') {
        Some(index) => &base_path[..=index],
        None => "/",
    };
    format!("{scheme}://{authority}{prefix}{location}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A transport that replays a fixed script of responses and records every URL
    /// it was asked for.
    #[derive(Debug, Default)]
    struct ScriptedTransport {
        script: Mutex<Vec<HttpResponse>>,
        seen: Mutex<Vec<String>>,
    }

    impl ScriptedTransport {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                script: Mutex::new(responses),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<String> {
            self.seen.lock().expect("seen").clone()
        }
    }

    impl Transport for ScriptedTransport {
        fn send(&self, request: &HttpRequest, max_bytes: u64) -> Result<HttpResponse, String> {
            self.seen.lock().expect("seen").push(request.url.clone());
            let mut script = self.script.lock().expect("script");
            if script.is_empty() {
                return Err("script exhausted".to_string());
            }
            let response = script.remove(0);
            // Mirror the real transport: refuse an oversize body while "reading".
            if response.body.len() as u64 > max_bytes {
                return Err(format!("响应体超过上限 {max_bytes} 字节"));
            }
            Ok(response)
        }
    }

    fn policy(hosts: &[&str]) -> NetPolicy {
        NetPolicy {
            allowlist: hosts.iter().map(|host| host.to_string()).collect(),
            min_interval: Duration::ZERO,
            timeout_ceiling: Duration::from_secs(30),
            max_response_bytes: 8 * 1024 * 1024,
            max_redirects: 5,
            last_start: Mutex::new(None),
        }
    }

    fn request(url: &str) -> HttpRequest {
        HttpRequest {
            method: "GET".to_string(),
            url: url.to_string(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(5),
        }
    }

    #[test]
    fn allowlist_rejects_a_host_outside_the_manifest() {
        let policy = policy(&["api.tmdb.org"]);
        let error = policy
            .check_url("https://evil.example/x")
            .expect_err("rejected");
        assert!(error.0.contains("不在插件清单"), "{error}");
        assert!(policy.check_url("https://api.tmdb.org/3/movie/603").is_ok());
    }

    #[test]
    fn allowlist_pins_an_explicit_port() {
        let policy = policy(&["127.0.0.1:8080"]);
        assert!(policy.check_url("http://127.0.0.1:8080/x").is_ok());
        assert!(policy.check_url("http://127.0.0.1:9090/x").is_err());
        assert!(policy.check_url("http://127.0.0.1/x").is_err());
    }

    #[test]
    fn every_redirect_hop_is_rechecked_against_the_allowlist() {
        let transport = ScriptedTransport::new(vec![HttpResponse {
            status: 302,
            headers: vec![("location".into(), "https://evil.example/steal".into())],
            body: Vec::new(),
        }]);
        let error = fetch_with_policy(
            &policy(&["api.tmdb.org"]),
            &transport,
            &request("https://api.tmdb.org/3/movie/603"),
        )
        .expect_err("redirect to a non-allowlisted host must fail");
        assert!(error.0.contains("evil.example"), "{error}");
        // The off-list host is never contacted: only the first hop went out.
        assert_eq!(transport.seen(), vec!["https://api.tmdb.org/3/movie/603"]);
    }

    #[test]
    fn a_redirect_between_allowlisted_hosts_is_followed() {
        let transport = ScriptedTransport::new(vec![
            HttpResponse {
                status: 301,
                headers: vec![("Location".into(), "https://image.tmdb.org/a.jpg".into())],
                body: Vec::new(),
            },
            HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: b"image".to_vec(),
            },
        ]);
        let response = fetch_with_policy(
            &policy(&["api.tmdb.org", "image.tmdb.org"]),
            &transport,
            &request("https://api.tmdb.org/a.jpg"),
        )
        .expect("followed");
        assert_eq!(response.status, 200);
        assert_eq!(
            transport.seen(),
            vec!["https://api.tmdb.org/a.jpg", "https://image.tmdb.org/a.jpg"]
        );
    }

    #[test]
    fn a_relative_redirect_is_resolved_before_it_is_checked() {
        let transport = ScriptedTransport::new(vec![
            HttpResponse {
                status: 302,
                headers: vec![("location".into(), "/login".into())],
                body: Vec::new(),
            },
            HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: b"ok".to_vec(),
            },
        ]);
        let response = fetch_with_policy(
            &policy(&["www.javdatabase.com"]),
            &transport,
            &request("https://www.javdatabase.com/movies/abc"),
        )
        .expect("followed");
        assert_eq!(response.status, 200);
        assert_eq!(
            transport.seen(),
            vec![
                "https://www.javdatabase.com/movies/abc",
                "https://www.javdatabase.com/login"
            ]
        );
    }

    #[test]
    fn too_many_redirects_is_an_error() {
        let mut responses = Vec::new();
        for _ in 0..10 {
            responses.push(HttpResponse {
                status: 302,
                headers: vec![("location".into(), "https://a.example/next".into())],
                body: Vec::new(),
            });
        }
        let error = fetch_with_policy(
            &policy(&["a.example"]),
            &ScriptedTransport::new(responses),
            &request("https://a.example/start"),
        )
        .expect_err("loop");
        assert!(error.0.contains("重定向次数超过上限"), "{error}");
    }

    #[test]
    fn response_body_over_the_cap_is_rejected() {
        let mut policy = policy(&["a.example"]);
        policy.max_response_bytes = 4;
        let transport = ScriptedTransport::new(vec![HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: b"12345".to_vec(),
        }]);
        let error = fetch_with_policy(&policy, &transport, &request("https://a.example/x"))
            .expect_err("too big");
        assert!(error.0.contains("响应体超过上限"), "{error}");
    }

    #[test]
    fn spacing_is_start_to_start() {
        let mut policy = policy(&["a.example"]);
        policy.min_interval = Duration::from_millis(120);
        let transport = ScriptedTransport::new(vec![
            HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: b"1".to_vec(),
            },
            HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: b"2".to_vec(),
            },
        ]);
        let started = Instant::now();
        fetch_with_policy(&policy, &transport, &request("https://a.example/1")).expect("first");
        fetch_with_policy(&policy, &transport, &request("https://a.example/2")).expect("second");
        assert!(
            started.elapsed() >= Duration::from_millis(120),
            "the second call must wait for the interval, elapsed {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn subdomains_follow_the_allowlisted_parent() {
        let policy = policy(&["bgm.tv"]);
        assert!(policy.check_url("https://api.bgm.tv/v0/subjects/8").is_ok());
        assert!(policy.check_url("https://bgm.tv/").is_ok());
        assert!(policy.check_url("https://notbgm.tv/").is_err());
    }
}
