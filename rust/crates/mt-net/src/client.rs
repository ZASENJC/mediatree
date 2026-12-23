use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::Mutex;
use tokio::time::{sleep_until, timeout_at, Instant};
use url::Url;

use crate::{Hop, Hosts, NetError, Policy, Response, Transport, MAX_BODY};

/// Headers the connection owns. Letting a caller set `host` would sidestep the allowlist on
/// shared front ends, and a compressed body would arrive undecoded.
const CONNECTION_HEADERS: [&str; 7] = [
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "accept-encoding",
    "proxy-authorization",
    "proxy-connection",
];

/// The only headers that follow a redirect to another origin.
pub(crate) const PORTABLE_HEADERS: [&str; 4] =
    ["accept", "accept-language", "content-type", "user-agent"];

#[derive(Clone, Default)]
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Bytes>,
    /// Shortens the policy's timeout; it cannot extend it.
    pub timeout: Option<Duration>,
}

impl Request {
    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: "GET".to_string(),
            url: url.into(),
            ..Self::default()
        }
    }
}

/// One caller's access to the network. Clones share the request spacing.
#[derive(Debug, Clone)]
pub struct Client {
    transport: Arc<dyn Transport>,
    policy: Policy,
    last_start: Arc<Mutex<Option<Instant>>>,
}

impl Client {
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>, policy: Policy) -> Self {
        Self {
            transport,
            policy: Policy {
                max_body: policy.max_body.min(MAX_BODY),
                ..policy
            },
            last_start: Arc::default(),
        }
    }

    /// The same client with another allowlist, still sharing the request spacing.
    #[must_use]
    pub fn with_hosts(&self, hosts: Hosts) -> Self {
        let mut client = self.clone();
        client.policy.hosts = hosts;
        client
    }

    /// Sends `request`, following redirects within the policy.
    ///
    /// `deadline` covers everything, including the wait for the request spacing. Dropping
    /// the future cancels the request.
    ///
    /// # Errors
    ///
    /// When the policy refuses a hop, a limit is hit, or the upstream cannot be reached.
    pub async fn fetch(&self, request: Request, deadline: Instant) -> Result<Response, NetError> {
        timeout_at(deadline, self.follow(request, deadline))
            .await
            .unwrap_or(Err(NetError::Timeout))
    }

    async fn follow(&self, request: Request, deadline: Instant) -> Result<Response, NetError> {
        let mut hop = Hop {
            method: request.method,
            url: parse_url(&request.url)?,
            headers: request.headers,
            body: request.body,
            source: self.policy.source,
            timeout: request
                .timeout
                .map_or(self.policy.timeout, |it| it.min(self.policy.timeout)),
            deadline,
            max_body: self.policy.max_body,
        };
        hop.headers
            .retain(|(name, _)| !contains(&CONNECTION_HEADERS, name));
        let hosts = &self.policy.hosts;
        if !hosts.allows(&hop.url) {
            return Err(NetError::HostNotAllowed(host_of(&hop.url)));
        }
        let mut redirects = 0;
        loop {
            self.wait_for_turn(deadline).await?;
            let response = self.transport.send(hop.clone()).await?;
            if response.body.len() as u64 > hop.max_body {
                return Err(NetError::TooLarge(hop.max_body));
            }
            let Some(location) = redirect_target(&response) else {
                return Ok(response);
            };
            redirects += 1;
            if redirects > self.policy.max_redirects {
                return Err(NetError::TooManyRedirects(self.policy.max_redirects));
            }
            let next = hop
                .url
                .join(location)
                .ok()
                .filter(is_http)
                .ok_or(NetError::InvalidUrl)?;
            if !hosts.allows(&next) {
                return Err(NetError::RedirectNotAllowed {
                    from: hop.url.origin().ascii_serialization(),
                    to: next.origin().ascii_serialization(),
                    configured: hosts.configured(&hop.url),
                });
            }
            redirect(&mut hop, next, response.status);
        }
    }

    async fn wait_for_turn(&self, deadline: Instant) -> Result<(), NetError> {
        let mut last_start = self.last_start.lock().await;
        let earliest = last_start.map_or_else(Instant::now, |last| last + self.policy.min_interval);
        if earliest.max(Instant::now()) >= deadline {
            return Err(NetError::Timeout);
        }
        sleep_until(earliest).await;
        *last_start = Some(Instant::now());
        Ok(())
    }
}

fn redirect_target(response: &Response) -> Option<&str> {
    matches!(response.status, 301 | 302 | 303 | 307 | 308)
        .then(|| response.header("location"))
        .flatten()
}

/// Rewrites `hop` the way httpx follows a redirect, except that no header outside
/// [`PORTABLE_HEADERS`] crosses to another origin.
fn redirect(hop: &mut Hop, next: Url, status: u16) {
    let becomes_get = match status {
        302 | 303 => hop.method != "HEAD",
        301 => hop.method == "POST",
        _ => false,
    };
    if becomes_get && hop.method != "GET" {
        hop.method = "GET".to_string();
        hop.body = None;
    }
    if !same_origin(&hop.url, &next) {
        hop.headers
            .retain(|(name, _)| contains(&PORTABLE_HEADERS, name));
    }
    hop.url = next;
}

/// The same origin, or its upgrade from `http` to `https` on default ports.
fn same_origin(from: &Url, to: &Url) -> bool {
    let upgrade = || {
        from.host() == to.host()
            && (from.scheme(), from.port()) == ("http", None)
            && (to.scheme(), to.port()) == ("https", None)
    };
    from.origin() == to.origin() || upgrade()
}

pub(crate) fn contains(names: &[&str], name: &str) -> bool {
    names.iter().any(|it| it.eq_ignore_ascii_case(name))
}

pub(crate) fn parse_url(url: &str) -> Result<Url, NetError> {
    Url::parse(url)
        .ok()
        .filter(is_http)
        .ok_or(NetError::InvalidUrl)
}

fn is_http(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

pub(crate) fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    url.port()
        .map_or_else(|| host.to_string(), |port| format!("{host}:{port}"))
}
