use std::time::Duration;

use url::{Host, Url};

use crate::client::parse_url;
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
    /// Added with [`Hosts::with_host_of`]: covers only itself, not its subdomains.
    configured: bool,
}

impl Rule {
    fn covers(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let subdomain = || {
            !self.configured
                && url.domain().is_some()
                && host
                    .strip_suffix(&self.host)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        };
        (self.port.is_none() || self.port == url.port_or_known_default())
            && (host == self.host || subdomain())
    }
}

/// Hosts a caller may contact. An entry covers its subdomains, and every port unless it
/// names one; a host added with [`Hosts::with_host_of`] covers only itself.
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

    /// Adds exactly the host and port that `url` points at. An `http` address on the default
    /// port also adds 443, because sites commonly redirect to `https`.
    ///
    /// # Errors
    ///
    /// When `url` is not an `http` or `https` address.
    pub fn with_host_of(mut self, url: &str) -> Result<Self, NetError> {
        let url = parse_url(url)?;
        let host = url.host_str().ok_or(NetError::InvalidUrl)?;
        let mut allow = |port| {
            self.0.push(Rule {
                host: host.to_string(),
                port,
                configured: true,
            });
        };
        allow(url.port_or_known_default());
        if url.scheme() == "http" && url.port().is_none() {
            allow(Some(443));
        }
        Ok(self)
    }

    #[must_use]
    pub fn allows(&self, url: &Url) -> bool {
        self.0.iter().any(|rule| rule.covers(url))
    }

    /// Whether `url` belongs to an address added with [`Hosts::with_host_of`].
    pub(crate) fn configured(&self, url: &Url) -> bool {
        self.0
            .iter()
            .any(|rule| rule.configured && rule.covers(url))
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
    let host = Host::parse(host).map_err(|_| invalid())?;
    if matches!(&host, Host::Domain(name) if is_shared_suffix(name)) {
        return Err(invalid());
    }
    Ok(Rule {
        host: host.to_string(),
        port,
        configured: false,
    })
}

/// Whether unrelated sites live under `name`, like `com` and `co.uk`, so that an entry for
/// it would cover all of them. Not a full public suffix list: `github.io` is not known here.
fn is_shared_suffix(name: &str) -> bool {
    let name = name.trim_end_matches('.');
    let Some((second, country)) = name.split_once('.') else {
        return true;
    };
    country.len() == 2 && REGISTRIES.contains(&second)
}

/// What countries put in front of their own domain for a kind of organization.
const REGISTRIES: [&str; 14] = [
    "ac", "co", "com", "edu", "go", "gob", "gouv", "gov", "mil", "ne", "net", "nom", "or", "org",
];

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
    fn a_configured_address_adds_one_host_and_one_port() {
        let allows = |configured: &str, url: &str| {
            Hosts::default()
                .with_host_of(configured)
                .unwrap()
                .allows(&Url::parse(url).unwrap())
        };
        let mirror = "https://mirror.example/base?x";
        assert!(allows(mirror, "https://mirror.example/movies"));
        assert!(allows("http://[::1]:8080", "http://[::1]:8080/"));
        assert!(!allows(mirror, "https://sub.mirror.example/"));
        assert!(!allows(mirror, "https://mirror.example:8443/"));
        assert!(!allows(mirror, "http://mirror.example/"));
        assert!(!allows("https://mirror.example:8443", mirror));

        for invalid in ["", "mirror.example", "ftp://mirror.example", "https://"] {
            assert!(Hosts::default().with_host_of(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn a_configured_http_address_may_move_to_https_on_the_same_host() {
        let allows = |configured: &str, url: &str| {
            Hosts::default()
                .with_host_of(configured)
                .unwrap()
                .allows(&Url::parse(url).unwrap())
        };
        let mirror = "http://mirror.example/base";
        assert!(allows(mirror, "http://mirror.example/movies"));
        let mirror_https = "https://mirror.example/movies";
        assert!(allows(mirror, mirror_https));
        assert!(!allows(mirror, "https://www.mirror.example/"));
        assert!(!allows(mirror, "https://other.example/"));
        assert!(!allows(mirror, "https://mirror.example:8443/"));

        let with_port = "http://mirror.example:8080";
        assert!(allows(with_port, "http://mirror.example:8080/movies"));
        assert!(!allows(with_port, mirror_https));
        assert!(!allows("https://mirror.example:80", mirror_https));
    }

    #[test]
    fn malformed_entries_are_refused() {
        for entry in ["", "https://bgm.tv", "bgm.tv/path", "bgm.tv:port", "a b"] {
            assert!(Hosts::new([entry]).is_err(), "{entry}");
        }
    }

    #[test]
    fn an_entry_that_covers_unrelated_sites_is_refused() {
        for entry in [
            "com",
            "COM.",
            "tv:443",
            "localhost",
            "co.uk",
            "com.cn",
            "or.jp.",
            "org.au:80",
        ] {
            assert!(Hosts::new([entry]).is_err(), "{entry}");
        }
        for entry in ["bgm.tv", "t.co", "co.com", "x.co.uk", "127.0.0.1", "[::1]"] {
            assert!(Hosts::new([entry]).is_ok(), "{entry}");
        }
    }
}
