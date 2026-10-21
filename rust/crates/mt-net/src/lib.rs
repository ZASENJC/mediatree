//! Outbound HTTP: host allowlist, per-hop redirect checking, response size cap,
//! offline mode.
//!
//! 02-architecture.md section 2.3 lists the three Python sources this replaces
//! (`config.fetch_safe_image` and the bare `httpx` clients in the scrapers), and
//! 03-contracts.md section 8 states the rules the plugin host must enforce:
//!
//! > `http-fetch` 只能访问插件清单 `permissions.net` 中的主机；手动跟随重定向，
//! > 每一跳都重新检查白名单；响应体上限 8 MiB。
//!
//! ## Why redirects are followed by hand
//!
//! `reqwest`'s built-in redirect policy is a whole-request decision: it can cap the
//! hop count but it cannot ask "is *this* host allowed?" between hops, and a policy
//! callback that calls `stop()` aborts every redirect rather than just the
//! disallowed ones. So the client is built with `.redirect(Policy::none())` and
//! [`Client::fetch_allowing_status`] walks the chain itself, which is the only way
//! to make "every hop re-checked" true rather than aspirational.
//!
//! The SSRF shape this blocks: an allowlisted host answers `302 Location:
//! http://169.254.169.254/latest/meta-data/`. With an automatic follow policy the
//! metadata service is contacted and its body handed to the caller; with a per-hop
//! check the second hop is refused and no socket is opened for it.
//!
//! ## Offline mode (06 red line 13)
//!
//! `MT_NET_OFFLINE=1` makes [`Client::fetch`] return [`NetError::Offline`] before
//! any socket is opened. Red line 13 requires it of the test environment ("测试中
//! 不允许访问真实网络"), and the acceptance evidence is a listener bound by the test
//! that records zero `accept()` calls.
//!
//! That reason is what makes the mode a *safety property* rather than a
//! configuration convenience: a test that forgot to stub a scraper must fail
//! loudly, not silently reach `api.themoviedb.org` and make the suite depend on the
//! internet.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::io::Read;
use std::time::{Duration, Instant};

/// Maximum response body, from 03-contracts.md section 8 and 02 section 7.
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum redirects followed, matching reqwest's default and `httpx`'s.
pub const MAX_REDIRECTS: usize = 10;

/// Default timeout for a single request. Covers DNS + connect + body for one hop;
/// a chain of several hops may take longer in total.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Environment variable that disables all real connections (06 red line 13).
pub const OFFLINE_ENV: &str = "MT_NET_OFFLINE";

/// Why a request was refused or failed.
#[derive(Debug)]
pub enum NetError {
    /// `MT_NET_OFFLINE=1`: no socket was opened, and none will be.
    Offline {
        /// The URL that was not requested.
        url: String,
    },
    /// The host is not in the allowlist.
    HostNotAllowed {
        /// Host that was refused, lowercased.
        host: String,
        /// What was allowed, for the log line.
        allowed: Vec<String>,
    },
    /// The URL could not be parsed, or was not http/https.
    InvalidUrl {
        /// The offending string.
        url: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// Too many redirects.
    TooManyRedirects {
        /// How many hops were followed before giving up.
        followed: usize,
    },
    /// The body exceeded [`MAX_RESPONSE_BYTES`]. The connection is dropped
    /// immediately; reading the rest would be the attack.
    ResponseTooLarge {
        /// The URL whose body was too large.
        url: String,
        /// How many bytes were read before giving up.
        read: usize,
    },
    /// The request timed out.
    Timeout {
        /// The limit that elapsed.
        timeout: Duration,
    },
    /// Transport-level failure (DNS, connect, TLS, reset).
    Transport(String),
    /// A non-success status that the caller did not opt into.
    Status {
        /// HTTP status code.
        status: u16,
        /// The URL that returned it.
        url: String,
    },
    /// A redirect with no `Location`, or one that is not a valid URL.
    BadRedirect {
        /// The URL that answered with the redirect.
        url: String,
    },
}

impl std::fmt::Display for NetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline { url } => write!(
                formatter,
                "network access is disabled ({OFFLINE_ENV}=1); refusing to request {url}"
            ),
            Self::HostNotAllowed { host, allowed } => {
                write!(
                    formatter,
                    "host {host:?} is not in the allowlist {allowed:?}"
                )
            }
            Self::InvalidUrl { url, reason } => write!(formatter, "invalid URL {url:?}: {reason}"),
            Self::TooManyRedirects { followed } => {
                write!(formatter, "more than {followed} redirects")
            }
            Self::ResponseTooLarge { url, read } => write!(
                formatter,
                "{url} returned more than {MAX_RESPONSE_BYTES} bytes (stopped at {read})"
            ),
            Self::Timeout { timeout } => write!(formatter, "timed out after {timeout:?}"),
            Self::Transport(message) => write!(formatter, "transport error: {message}"),
            Self::Status { status, url } => write!(formatter, "{url} returned HTTP {status}"),
            Self::BadRedirect { url } => write!(formatter, "{url} redirected without a location"),
        }
    }
}

impl std::error::Error for NetError {}

/// A parsed absolute URL, kept minimal on purpose.
///
/// Only the parts needed for allowlisting and redirect resolution are modelled:
/// scheme, host, port, and path+query. A full RFC 3986 parser would be a large
/// dependency, and the allowlist decision must not depend on normalisation
/// subtleties it might apply - percent-decoding the host, for example, would let
/// `api.example.com%2eattacker.tld` past a naive check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    /// `http` or `https`, lowercased.
    pub scheme: String,
    /// Host, lowercased, without brackets for IPv6.
    pub host: String,
    /// Explicit port, if any.
    pub port: Option<u16>,
    /// Path plus query, always starting with `/`.
    pub path: String,
}

impl Url {
    /// Parse an absolute `http(s)` URL.
    pub fn parse(input: &str) -> Result<Self, NetError> {
        let invalid = |reason: &'static str| NetError::InvalidUrl {
            url: input.to_string(),
            reason,
        };

        let (scheme, rest) = input
            .split_once("://")
            .ok_or_else(|| invalid("missing scheme"))?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(invalid("only http and https are supported"));
        }

        // Authority ends at the first '/', '?' or '#'.
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        let remainder = if end == rest.len() { "/" } else { &rest[end..] };
        if authority.is_empty() {
            return Err(invalid("empty host"));
        }

        // Reject userinfo. `http://allowed.host@169.254.169.254/` is read as host
        // `allowed.host` by a lax parser and as `169.254.169.254` by a strict one;
        // refusing it removes the ambiguity, and no media URL needs credentials in
        // the authority.
        if authority.contains('@') {
            return Err(invalid("userinfo is not allowed in a request URL"));
        }

        let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
            let (host, after) = bracketed
                .split_once(']')
                .ok_or_else(|| invalid("bad IPv6 literal"))?;
            let port = match after.strip_prefix(':') {
                Some(port) => Some(port.parse::<u16>().map_err(|_| invalid("bad port"))?),
                None if after.is_empty() => None,
                None => return Err(invalid("junk after IPv6 literal")),
            };
            (host.to_string(), port)
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) if !port.is_empty() => (
                    host.to_string(),
                    Some(port.parse::<u16>().map_err(|_| invalid("bad port"))?),
                ),
                // A trailing colon with no digits is malformed.
                Some(_) => return Err(invalid("empty port")),
                None => (authority.to_string(), None),
            }
        };

        if host.is_empty() {
            return Err(invalid("empty host"));
        }
        // A percent sign in the host means the URL is trying to smuggle a
        // normalisation difference past the allowlist.
        if host.contains('%') {
            return Err(invalid("percent-encoded host"));
        }

        Ok(Self {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
            path: remainder.to_string(),
        })
    }

    /// The host as it appears in the allowlist (lowercase, no port).
    #[must_use]
    pub fn host_key(&self) -> &str {
        &self.host
    }

    /// Resolve a `Location` header against this URL (RFC 3986 section 5.2, the
    /// subset redirects actually use).
    pub fn join(&self, location: &str) -> Result<Self, NetError> {
        let location = location.trim();
        if location.is_empty() {
            return Err(NetError::BadRedirect {
                url: self.to_string(),
            });
        }
        if location.contains("://") {
            return Self::parse(location);
        }
        if let Some(rest) = location.strip_prefix("//") {
            return Self::parse(&format!("{}://{rest}", self.scheme));
        }
        if location.starts_with('/') {
            return Self::parse(&format!(
                "{}://{}{}",
                self.scheme,
                self.host_with_port(),
                location
            ));
        }
        // Relative to the current directory.
        let base = match self.path.rfind('/') {
            Some(0) => "/",
            Some(index) => &self.path[..=index],
            None => "/",
        };
        Self::parse(&format!(
            "{}://{}{}{}",
            self.scheme,
            self.host_with_port(),
            base,
            location
        ))
    }

    fn host_with_port(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.host),
            None => self.host.clone(),
        }
    }
}

impl std::fmt::Display for Url {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}://{}{}",
            self.scheme,
            self.host_with_port(),
            self.path
        )
    }
}

/// The hosts a client may contact.
///
/// Matching is exact (no suffix matching): `example.com` does not allow
/// `evil.example.com`, because a suffix rule is how `<allowed>.attacker.tld` gets
/// past a check. Wildcards would be a second source of bugs for no benefit - the
/// scrapers talk to three fixed hosts.
#[derive(Debug, Clone, Default)]
pub struct Allowlist {
    hosts: BTreeSet<String>,
}

impl Allowlist {
    /// An empty allowlist, which refuses everything. That is the correct default: a
    /// client that forgot to load its permissions must not reach the internet.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Build from host names. Wildcards, ports and schemes are rejected.
    pub fn new(hosts: impl IntoIterator<Item = impl Into<String>>) -> Result<Self, NetError> {
        let mut set = BTreeSet::new();
        for entry in hosts {
            let entry: String = entry.into();
            let host = entry.trim().to_ascii_lowercase();
            if host.is_empty() {
                return Err(NetError::InvalidUrl {
                    url: entry,
                    reason: "empty allowlist entry",
                });
            }
            if host.contains('*') {
                return Err(NetError::InvalidUrl {
                    url: entry,
                    reason: "wildcards are not supported; list the exact host",
                });
            }
            if host.contains('/') || host.contains(':') {
                return Err(NetError::InvalidUrl {
                    url: entry,
                    reason: "allowlist entries are host names, without a scheme or port",
                });
            }
            set.insert(host);
        }
        Ok(Self { hosts: set })
    }

    /// Is `host` allowed? Case-insensitive on the host only.
    #[must_use]
    pub fn allows(&self, host: &str) -> bool {
        self.hosts.contains(&host.to_ascii_lowercase())
    }

    /// The entries, sorted, for log lines.
    #[must_use]
    pub fn hosts(&self) -> Vec<String> {
        self.hosts.iter().cloned().collect()
    }

    /// How many hosts are allowed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    /// Is the allowlist empty (and therefore refusing everything)?
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }
}

/// One HTTP response, fully buffered and size-checked.
#[derive(Debug, Clone)]
pub struct Response {
    /// HTTP status of the final hop.
    pub status: u16,
    /// Final URL, after redirects.
    pub url: String,
    /// Response body, at most [`MAX_RESPONSE_BYTES`].
    pub body: Vec<u8>,
}

impl Response {
    /// Body as UTF-8, lossily.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    /// Was the status 2xx?
    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// A transport hop, as seen by [`Client`].
///
/// Injection point for the deterministic tests: the production implementation wraps
/// `reqwest`, the tests use [`FakeTransport`], so redirect chains, allowlist checks
/// and size caps are all exercised without a socket.
pub trait Transport {
    /// Perform exactly one request, with **no** redirect following.
    ///
    /// `max_bytes` is a hard cap: the implementation must stop reading once it is
    /// reached rather than buffering the whole body first.
    fn get(&self, url: &Url, timeout: Duration, max_bytes: usize) -> Result<RawResponse, NetError>;
}

/// A single hop's response.
#[derive(Debug, Clone)]
pub struct RawResponse {
    /// Status code.
    pub status: u16,
    /// `Location` header, if present.
    pub location: Option<String>,
    /// Body bytes, already capped.
    pub body: Vec<u8>,
    /// Set when the transport stopped because the body was larger than the cap.
    pub truncated: bool,
}

/// The real transport: blocking `reqwest` with redirects disabled.
///
/// `redirect(Policy::none())` is the load-bearing configuration. Without it every
/// per-hop allowlist check in [`Client`] would be decorative.
pub struct HttpTransport {
    client: reqwest::blocking::Client,
    offline: bool,
}

impl HttpTransport {
    /// Build a transport.
    ///
    /// The client records whether the process is offline so the transport itself
    /// refuses as well; `Client` already checks first, so this is the second line.
    pub fn new() -> Result<Self, NetError> {
        let client = reqwest::blocking::Client::builder()
            // The whole point of this module: no automatic redirects.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(DEFAULT_TIMEOUT)
            // Some CDNs reject an empty user agent.
            .user_agent("mediatree-rust")
            .build()
            .map_err(|error| NetError::Transport(error.to_string()))?;
        Ok(Self {
            client,
            offline: offline_from_env(),
        })
    }

    /// Build a transport that talks to the network regardless of `MT_NET_OFFLINE`.
    ///
    /// Test-only: the acceptance tests bind a loopback listener to prove that the
    /// *offline* path opens no socket, and they need a control run against the same
    /// listener. Using `new()` there would make the control depend on the ambient
    /// environment of whichever test binary happens to be running.
    ///
    /// The name says what it does rather than "for tesets" so a reviewer sees the
    /// bypass at the call site.
    #[must_use]
    pub fn new_online() -> Self {
        let mut transport = Self::new().expect("a client with rustls always builds");
        transport.offline = false;
        transport
    }

    /// Is real networking disabled?
    #[must_use]
    pub fn is_offline(&self) -> bool {
        self.offline
    }
}

impl Transport for HttpTransport {
    fn get(&self, url: &Url, timeout: Duration, max_bytes: usize) -> Result<RawResponse, NetError> {
        // Belt and braces: `Client::fetch` already refuses in offline mode, but a
        // direct `Transport` call must not be able to open a socket either.
        if self.offline {
            return Err(NetError::Offline {
                url: url.to_string(),
            });
        }

        let response = self
            .client
            .get(url.to_string())
            .timeout(timeout)
            .send()
            .map_err(|error| {
                if error.is_timeout() {
                    NetError::Timeout { timeout }
                } else {
                    NetError::Transport(error.to_string())
                }
            })?;

        let status = response.status().as_u16();
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);

        // Read with a hard cap: `Content-Length` is attacker-controlled, so the
        // limit is enforced on the stream, not on the header.
        let mut body = Vec::new();
        let mut truncated = false;
        let mut reader = response.take(max_bytes as u64 + 1);
        reader
            .read_to_end(&mut body)
            .map_err(|error| NetError::Transport(error.to_string()))?;
        if body.len() > max_bytes {
            truncated = true;
            body.truncate(max_bytes);
        }

        Ok(RawResponse {
            status,
            location,
            body,
            truncated,
        })
    }
}

/// A `Transport` that answers from a script.
///
/// Each entry maps a URL (exactly as [`Url::to_string`] renders it) to a response.
/// An unknown URL is an error by construction: a stub that silently allowed
/// unlisted requests would hide the very calls the tests exist to prevent.
#[derive(Debug, Default)]
pub struct FakeTransport {
    responses: std::collections::BTreeMap<String, RawResponse>,
    calls: std::sync::Mutex<Vec<String>>,
}

impl FakeTransport {
    /// An empty transport.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a response.
    #[must_use]
    pub fn on(mut self, url: &str, response: RawResponse) -> Self {
        self.responses.insert(url.to_string(), response);
        self
    }

    /// Register a 200 with a body.
    #[must_use]
    pub fn on_ok(self, url: &str, body: impl Into<Vec<u8>>) -> Self {
        self.on(
            url,
            RawResponse {
                status: 200,
                location: None,
                body: body.into(),
                truncated: false,
            },
        )
    }

    /// Register a redirect to `location`.
    #[must_use]
    pub fn on_redirect(self, url: &str, status: u16, location: &str) -> Self {
        self.on(
            url,
            RawResponse {
                status,
                location: Some(location.to_string()),
                body: Vec::new(),
                truncated: false,
            },
        )
    }

    /// The URLs requested so far, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl Transport for FakeTransport {
    fn get(
        &self,
        url: &Url,
        _timeout: Duration,
        max_bytes: usize,
    ) -> Result<RawResponse, NetError> {
        let key = url.to_string();
        self.calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(key.clone());
        match self.responses.get(&key) {
            Some(response) => {
                let mut response = response.clone();
                if response.body.len() > max_bytes {
                    response.body.truncate(max_bytes);
                    response.truncated = true;
                }
                Ok(response)
            }
            None => Err(NetError::Transport(format!(
                "FakeTransport has no scripted response for {key}"
            ))),
        }
    }
}

/// An outbound HTTP client bound to one allowlist.
pub struct Client<T: Transport> {
    allowlist: Allowlist,
    transport: T,
    offline: bool,
    max_bytes: usize,
    timeout: Duration,
}

impl<T: Transport> Client<T> {
    /// Build a client. Offline mode is read from `MT_NET_OFFLINE` here.
    #[must_use]
    pub fn new(allowlist: Allowlist, transport: T) -> Self {
        Self {
            allowlist,
            transport,
            offline: offline_from_env(),
            max_bytes: MAX_RESPONSE_BYTES,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Override the offline flag.
    #[must_use]
    pub fn with_offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    /// Override the response cap. Cannot be raised above [`MAX_RESPONSE_BYTES`],
    /// because that limit is part of the plugin contract.
    #[must_use]
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes.min(MAX_RESPONSE_BYTES);
        self
    }

    /// Override the per-request timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Is offline mode on?
    #[must_use]
    pub fn is_offline(&self) -> bool {
        self.offline
    }

    /// The allowlist in use.
    #[must_use]
    pub fn allowlist(&self) -> &Allowlist {
        &self.allowlist
    }

    /// The transport, for tests that need to inspect its call log.
    #[must_use]
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// The response cap in force.
    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Fetch a URL, following redirects by hand and re-checking the allowlist on
    /// every hop.
    ///
    /// Non-2xx statuses are an error. Callers that need to inspect a 404 (the
    /// scrapers treat "no such title" as data) use
    /// [`Client::fetch_allowing_status`].
    pub fn fetch(&self, url: &str) -> Result<Response, NetError> {
        self.fetch_allowing_status(url, &[])
    }

    /// Fetch, treating the listed statuses as successful.
    pub fn fetch_allowing_status(
        &self,
        url: &str,
        allowed_statuses: &[u16],
    ) -> Result<Response, NetError> {
        let mut current = Url::parse(url)?;

        // Offline is checked before anything else so the error names the real
        // reason and nothing downstream can be reached.
        if self.offline {
            return Err(NetError::Offline {
                url: current.to_string(),
            });
        }

        let mut followed = 0usize;
        loop {
            // THE per-hop check. Every iteration re-validates, so a redirect to a
            // host outside the allowlist is refused before a socket is opened for
            // it.
            if !self.allowlist.allows(current.host_key()) {
                return Err(NetError::HostNotAllowed {
                    host: current.host_key().to_string(),
                    allowed: self.allowlist.hosts(),
                });
            }

            let raw = self.transport.get(&current, self.timeout, self.max_bytes)?;

            if raw.truncated {
                return Err(NetError::ResponseTooLarge {
                    url: current.to_string(),
                    read: self.max_bytes,
                });
            }

            match raw.status {
                301 | 302 | 303 | 307 | 308 => {
                    let location = raw.location.ok_or_else(|| NetError::BadRedirect {
                        url: current.to_string(),
                    })?;
                    let next = current.join(&location)?;
                    if followed >= MAX_REDIRECTS {
                        return Err(NetError::TooManyRedirects { followed });
                    }
                    // Checked again here so the error names the disallowed target
                    // even though the next iteration would catch it too; a caller
                    // logging the failure gets both URLs.
                    if !self.allowlist.allows(next.host_key()) {
                        return Err(NetError::HostNotAllowed {
                            host: next.host_key().to_string(),
                            allowed: self.allowlist.hosts(),
                        });
                    }
                    current = next;
                    followed += 1;
                }
                status if (200..300).contains(&status) => {
                    return Ok(Response {
                        status,
                        url: current.to_string(),
                        body: raw.body,
                    });
                }
                status if allowed_statuses.contains(&status) => {
                    return Ok(Response {
                        status,
                        url: current.to_string(),
                        body: raw.body,
                    });
                }
                status => {
                    return Err(NetError::Status {
                        status,
                        url: current.to_string(),
                    })
                }
            }
        }
    }
}

/// Read `MT_NET_OFFLINE`, accepting the same truthy spellings as the Python code
/// (`config.py:66` uses this set for `FILE_WATCHER_ENABLED`).
#[must_use]
pub fn offline_from_env() -> bool {
    match std::env::var(OFFLINE_ENV) {
        Ok(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        ),
        Err(_) => false,
    }
}

/// Absolute monotonic instant, re-exported so callers that need a rate limit do not
/// have to agree on a clock type.
pub type InstantSource = fn() -> Instant;

#[cfg(test)]
mod tests {
    use super::*;

    const ALLOWED: &str = "api.themoviedb.org";
    const ALSO_ALLOWED: &str = "api.bgm.tv";

    fn client(transport: FakeTransport) -> Client<FakeTransport> {
        Client::new(Allowlist::new([ALLOWED, ALSO_ALLOWED]).unwrap(), transport).with_offline(false)
    }

    #[test]
    fn allowlist_matching_is_exact_and_case_insensitive() {
        let list = Allowlist::new(["api.themoviedb.org"]).unwrap();
        assert!(list.allows("api.themoviedb.org"));
        assert!(list.allows("API.THEMOVIEDB.ORG"));
        // Suffix and prefix attacks.
        assert!(!list.allows("evil.api.themoviedb.org"));
        assert!(!list.allows("api.themoviedb.org.evil.tld"));
        assert!(!list.allows("themoviedb.org"));
        assert!(!list.allows(""));
    }

    #[test]
    fn allowlist_rejects_wildcards_and_ports() {
        // A wildcard or a port in an entry is a misunderstanding of the rule, and
        // silently accepting it would widen the allowlist by accident.
        assert!(Allowlist::new(["*.themoviedb.org"]).is_err());
        assert!(Allowlist::new(["api.themoviedb.org:443"]).is_err());
        assert!(Allowlist::new(["https://api.themoviedb.org"]).is_err());
    }

    #[test]
    fn empty_allowlist_refuses_everything() {
        let list = Allowlist::empty();
        assert!(!list.allows("api.themoviedb.org"));

        // Build the client with the EMPTY allowlist. `client()` above installs the
        // two-host list, so using it here would test the wrong thing - which it did
        // until this comment was written.
        let transport = FakeTransport::new().on_ok("https://api.themoviedb.org/3/x", "body");
        let strict = Client::new(list, transport).with_offline(false);
        let error = strict.fetch("https://api.themoviedb.org/3/x").unwrap_err();
        assert!(
            matches!(error, NetError::HostNotAllowed { .. }),
            "{error:?}"
        );
        // A client that refused the first hop must not have contacted it either.
        assert!(strict.transport().calls().is_empty());
    }

    #[test]
    fn a_url_with_userinfo_is_rejected() {
        // `http://api.themoviedb.org@169.254.169.254/` is read as host
        // `api.themoviedb.org` by a lax parser and as `169.254.169.254` by another.
        // Refusing userinfo removes the ambiguity.
        let error = Url::parse("http://api.themoviedb.org@169.254.169.254/latest").unwrap_err();
        assert!(matches!(error, NetError::InvalidUrl { .. }), "{error:?}");
    }

    #[test]
    fn a_percent_encoded_host_is_rejected() {
        let error = Url::parse("https://api.themoviedb%2eorg/x").unwrap_err();
        assert!(matches!(error, NetError::InvalidUrl { .. }), "{error:?}");
    }

    #[test]
    fn non_http_schemes_are_rejected() {
        for url in ["file:///etc/passwd", "ftp://example.com/x", "gopher://x/"] {
            let error = Url::parse(url).unwrap_err();
            assert!(
                matches!(error, NetError::InvalidUrl { .. }),
                "{url}: {error:?}"
            );
        }
    }

    #[test]
    fn a_redirect_to_a_host_outside_the_allowlist_is_refused_before_contacting_it() {
        // The SSRF shape: an allowed host redirects to the instance metadata
        // service. An automatic follow policy would have contacted it.
        let transport = FakeTransport::new()
            .on_redirect(
                "https://api.themoviedb.org/3/x",
                302,
                "http://169.254.169.254/latest/meta-data/",
            )
            .on_ok("http://169.254.169.254/latest/meta-data/", "SECRET");

        let client = client(transport);
        let error = client.fetch("https://api.themoviedb.org/3/x").unwrap_err();
        match error {
            NetError::HostNotAllowed { host, .. } => assert_eq!(host, "169.254.169.254"),
            other => panic!("expected HostNotAllowed, got {other:?}"),
        }
        // The metadata service was never contacted: only the first hop is logged.
        assert_eq!(
            client.transport().calls(),
            vec!["https://api.themoviedb.org/3/x".to_string()]
        );
    }

    #[test]
    fn every_hop_is_checked_not_just_the_first() {
        // allowed -> allowed -> disallowed. A one-shot check on the initial URL
        // would pass; a per-hop check refuses at the second hop.
        let transport = FakeTransport::new()
            .on_redirect("https://api.themoviedb.org/a", 302, "https://api.bgm.tv/b")
            .on_redirect("https://api.bgm.tv/b", 302, "http://127.0.0.1:1/c")
            .on_ok("http://127.0.0.1:1/c", "local");

        let client = client(transport);
        let error = client.fetch("https://api.themoviedb.org/a").unwrap_err();
        match error {
            NetError::HostNotAllowed { host, .. } => assert_eq!(host, "127.0.0.1"),
            other => panic!("expected HostNotAllowed, got {other:?}"),
        }
        // Both allowlisted hops were contacted; the disallowed one was not.
        assert_eq!(
            client.transport().calls(),
            vec![
                "https://api.themoviedb.org/a".to_string(),
                "https://api.bgm.tv/b".to_string()
            ]
        );
    }

    #[test]
    fn a_legitimate_redirect_chain_is_followed() {
        let transport = FakeTransport::new()
            .on_redirect("https://api.themoviedb.org/a", 301, "https://api.bgm.tv/b")
            .on_ok("https://api.bgm.tv/b", "final-body");
        let response = client(transport)
            .fetch("https://api.themoviedb.org/a")
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.text(), "final-body");
        assert_eq!(response.url, "https://api.bgm.tv/b");
    }

    #[test]
    fn relative_and_protocol_relative_locations_resolve() {
        let base = Url::parse("https://api.themoviedb.org/3/search/movie?q=x").unwrap();
        assert_eq!(
            base.join("/3/other").unwrap().to_string(),
            "https://api.themoviedb.org/3/other"
        );
        assert_eq!(
            base.join("//api.bgm.tv/x").unwrap().to_string(),
            "https://api.bgm.tv/x"
        );
        assert_eq!(
            base.join("detail").unwrap().to_string(),
            "https://api.themoviedb.org/3/search/detail"
        );
    }

    #[test]
    fn too_many_redirects_is_refused() {
        let mut transport = FakeTransport::new();
        for index in 0..(MAX_REDIRECTS + 2) {
            transport = transport.on_redirect(
                &format!("https://api.themoviedb.org/{index}"),
                302,
                &format!("https://api.themoviedb.org/{}", index + 1),
            );
        }
        let error = client(transport)
            .fetch("https://api.themoviedb.org/0")
            .unwrap_err();
        assert!(
            matches!(error, NetError::TooManyRedirects { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn an_oversized_body_is_refused() {
        // The transport caps at `max_bytes` and sets `truncated`, which the client
        // turns into an error rather than returning a partial body. A partial body
        // would parse as JSON garbage and look like an upstream bug.
        let transport =
            FakeTransport::new().on_ok("https://api.themoviedb.org/big", vec![0u8; 2048]);
        let client = client(transport).with_max_bytes(1024);
        let error = client.fetch("https://api.themoviedb.org/big").unwrap_err();
        match error {
            NetError::ResponseTooLarge { read, .. } => assert_eq!(read, 1024),
            other => panic!("expected ResponseTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn max_bytes_cannot_be_raised_above_the_contract_limit() {
        let client = client(FakeTransport::new()).with_max_bytes(usize::MAX);
        assert_eq!(client.max_bytes(), MAX_RESPONSE_BYTES);
    }

    #[test]
    fn offline_mode_refuses_without_calling_the_transport() {
        // Red line 13: the transport must not be invoked at all. This is the unit
        // form of the acceptance evidence; the integration test proves it with a
        // real listener that records zero accepts.
        let transport = FakeTransport::new().on_ok("https://api.themoviedb.org/3/x", "body");
        let client = Client::new(Allowlist::new([ALLOWED]).unwrap(), transport).with_offline(true);
        let error = client.fetch("https://api.themoviedb.org/3/x").unwrap_err();
        assert!(matches!(error, NetError::Offline { .. }), "{error:?}");
        assert!(client.transport().calls().is_empty());
    }

    #[test]
    fn offline_env_parsing_matches_the_python_truthy_set() {
        for (value, expected) in [
            ("1", true),
            ("true", true),
            ("yes", true),
            ("TRUE", true),
            ("0", false),
            ("false", false),
            ("no", false),
            ("off", false),
            ("", false),
        ] {
            std::env::set_var(OFFLINE_ENV, value);
            assert_eq!(offline_from_env(), expected, "value {value:?}");
        }
        std::env::remove_var(OFFLINE_ENV);
        assert!(!offline_from_env());
    }

    #[test]
    fn statuses_are_errors_unless_explicitly_allowed() {
        let transport = FakeTransport::new().on(
            "https://api.themoviedb.org/missing",
            RawResponse {
                status: 404,
                location: None,
                body: b"[]".to_vec(),
                truncated: false,
            },
        );
        let client = client(transport);
        assert!(matches!(
            client
                .fetch("https://api.themoviedb.org/missing")
                .unwrap_err(),
            NetError::Status { status: 404, .. }
        ));
        let response = client
            .fetch_allowing_status("https://api.themoviedb.org/missing", &[404])
            .unwrap();
        assert_eq!(response.status, 404);
        assert!(!response.is_success());
    }

    #[test]
    fn a_redirect_without_a_location_is_an_error() {
        let transport = FakeTransport::new().on(
            "https://api.themoviedb.org/x",
            RawResponse {
                status: 302,
                location: None,
                body: Vec::new(),
                truncated: false,
            },
        );
        assert!(matches!(
            client(transport)
                .fetch("https://api.themoviedb.org/x")
                .unwrap_err(),
            NetError::BadRedirect { .. }
        ));
    }

    #[test]
    fn url_parsing_handles_ports_and_ipv6() {
        let url = Url::parse("https://api.themoviedb.org:8443/3/x?y=1").unwrap();
        assert_eq!(url.host, "api.themoviedb.org");
        assert_eq!(url.port, Some(8443));
        assert_eq!(url.path, "/3/x?y=1");

        let ipv6 = Url::parse("http://[::1]:8080/x").unwrap();
        assert_eq!(ipv6.host, "::1");
        assert_eq!(ipv6.port, Some(8080));

        assert!(Url::parse("https://api.themoviedb.org:").is_err());
        assert!(Url::parse("https://:443/x").is_err());
        assert!(Url::parse("api.themoviedb.org/3").is_err());
    }
}
