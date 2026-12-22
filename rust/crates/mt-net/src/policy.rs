use std::time::Duration;

use url::{Host, Url};

use crate::NetError;

/// Hard ceiling on a response body, whatever a manifest asks for.
pub const MAX_BODY: u64 = 8 * 1024 * 1024;

/// Who supplied the code that is making the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    /// Shipped with the application. Hosts files and LAN proxies keep working.
    Builtin,
    /// Uploaded, or of unknown origin: the resolved address is checked on every hop.
    #[default]
    ThirdParty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    host: String,
    port: Option<u16>,
}

/// Hosts a caller may contact. An entry covers its subdomains, and every port unless it
/// names one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hosts(Vec<Rule>);

impl Hosts {
    /// # Errors
    ///
    /// When an entry is not `host` or `host:port`.
    pub fn new<S: AsRef<str>>(entries: impl IntoIterator<Item = S>) -> Result<Self, NetError> {
        entries
            .into_iter()
            .map(|entry| rule(entry.as_ref()))
            .collect::<Result<_, _>>()
            .map(Self)
    }

    #[must_use]
    pub fn allows(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let port = url.port_or_known_default();
        self.0.iter().any(|rule| {
            let subdomain = || {
                url.domain().is_some()
                    && host
                        .strip_suffix(&rule.host)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            };
            (rule.port.is_none() || rule.port == port) && (host == rule.host || subdomain())
        })
    }
}

fn rule(entry: &str) -> Result<Rule, NetError> {
    let invalid = || NetError::InvalidRequest(format!("主机名单条目无效：{entry}"));
    let (host, port) = match entry.rsplit_once(':') {
        Some((host, port)) if !entry.ends_with(']') => {
            (host, Some(port.parse().map_err(|_| invalid())?))
        }
        _ => (entry, None),
    };
    let host = Host::parse(host).map_err(|_| invalid())?.to_string();
    Ok(Rule { host, port })
}

/// The limits one caller's requests run under.
#[derive(Debug, Clone)]
pub struct Policy {
    pub source: Source,
    pub hosts: Hosts,
    /// Spacing between the starts of two hops.
    pub min_interval: Duration,
    /// Longest silence tolerated: up to the response headers, then between chunks.
    pub timeout: Duration,
    /// Clamped to [`MAX_BODY`].
    pub max_body: u64,
    pub max_redirects: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allows(entry: &str, url: &str) -> bool {
        Hosts::new([entry])
            .unwrap()
            .allows(&Url::parse(url).unwrap())
    }

    #[test]
    fn an_entry_covers_itself_its_subdomains_and_only_a_named_port() {
        assert!(allows("bgm.tv", "https://bgm.tv/x"));
        assert!(allows("BGM.tv", "https://api.bgm.tv:8443/x"));
        assert!(allows("127.0.0.1:8080", "http://127.0.0.1:8080/"));
        assert!(allows("bgm.tv:443", "https://bgm.tv/"));
        assert!(allows("[::1]:80", "http://[::1]/"));

        assert!(!allows("bgm.tv", "https://evilbgm.tv/"));
        assert!(!allows("bgm.tv", "https://bgm.tv.evil.example/"));
        assert!(!allows("bgm.tv", "https://bgm.tv@evil.example/"));
        assert!(!allows("bgm.tv", "https://evil.example\\@bgm.tv/"));
        assert!(!allows("127.0.0.1:8080", "http://127.0.0.1:9090/"));
        assert!(!allows("0.0.1", "http://127.0.0.1/"));
    }

    #[test]
    fn malformed_entries_are_refused() {
        for entry in ["", "https://bgm.tv", "bgm.tv/path", "bgm.tv:port", "a b"] {
            assert!(Hosts::new([entry]).is_err(), "{entry}");
        }
    }
}
