//! Who is asking: the source address and, behind a configured proxy, the address the
//! browser used.

use std::net::IpAddr;

use axum::extract::ConnectInfo;
use axum::http::{header, request::Parts, HeaderMap};

use crate::connection::ConnectionClosed;
use crate::headers::{self, Forwarded};

/// The proxies whose `X-Forwarded-*` headers are believed (`TRUSTED_PROXIES`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedProxies(Vec<(IpAddr, u8)>);

impl TrustedProxies {
    /// Parse a comma-separated list of addresses and CIDR ranges. Entries that are neither
    /// are returned separately so startup can report them.
    #[must_use]
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut networks = Vec::new();
        let mut invalid = Vec::new();
        for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            match network(entry) {
                Some(network) => networks.push(network),
                None => invalid.push(entry.to_owned()),
            }
        }
        (Self(networks), invalid)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn contains(&self, address: IpAddr) -> bool {
        let address = address.to_canonical();
        self.0
            .iter()
            .any(|(network, prefix)| match (network, address) {
                (IpAddr::V4(network), IpAddr::V4(address)) => {
                    let shift = 32 - u32::from(*prefix);
                    network.to_bits().checked_shr(shift) == address.to_bits().checked_shr(shift)
                }
                (IpAddr::V6(network), IpAddr::V6(address)) => {
                    let shift = 128 - u32::from(*prefix);
                    network.to_bits().checked_shr(shift) == address.to_bits().checked_shr(shift)
                }
                _ => false,
            })
    }
}

fn network(entry: &str) -> Option<(IpAddr, u8)> {
    let (address, prefix) = match entry.split_once('/') {
        Some((address, prefix)) => (address, Some(prefix)),
        None => (entry, None),
    };
    let address = address.parse::<IpAddr>().ok()?.to_canonical();
    let widest = if address.is_ipv4() { 32 } else { 128 };
    let prefix = prefix.map_or(Some(widest), |prefix| prefix.parse().ok())?;
    (prefix <= widest).then_some((address, prefix))
}

/// Is this a loopback or private address, where a reverse proxy usually sits?
pub(crate) fn is_private(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

/// One request's origin.
#[derive(Debug)]
pub(crate) struct Client {
    /// The address that failed logins count against. `None` on an in-process call.
    pub(crate) address: Option<IpAddr>,
    /// `X-Forwarded-*` for the module.
    pub(crate) forwarded: Forwarded,
}

impl Client {
    pub(crate) fn of(
        parts: &Parts,
        proxies: &TrustedProxies,
        scheme: &str,
        default_port: &str,
    ) -> Self {
        let peer = parts
            .extensions
            .get::<ConnectInfo<ConnectionClosed>>()
            .and_then(|info| info.0.peer());
        let proxied = peer.is_some_and(|peer| proxies.contains(peer));
        let address = if proxied {
            peer.map(|peer| behind_proxies(peer, &parts.headers, proxies))
        } else {
            peer
        };
        let host = text(&parts.headers, header::HOST.as_str());
        let peer = address.map_or_else(|| "unknown".to_owned(), |address| address.to_string());
        let forwarded = if proxied {
            through_proxy(&parts.headers, host, &peer, scheme)
        } else {
            Forwarded::derive(host, &peer, scheme, default_port)
        };
        Self { address, forwarded }
    }
}

/// Walk `X-Forwarded-For` from the nearest hop outwards. The first address that is not one
/// of our proxies is the client; everything further left is whatever that client claimed.
fn behind_proxies(peer: IpAddr, headers: &HeaderMap, proxies: &TrustedProxies) -> IpAddr {
    let mut nearest = peer;
    let hops = headers
        .get_all(headers::FORWARDED_FOR)
        .iter()
        .rev()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.rsplit(','));
    for hop in hops {
        let Some(address) = hop_address(hop.trim()) else {
            return nearest;
        };
        nearest = address;
        if !proxies.contains(address) {
            return nearest;
        }
    }
    nearest
}

/// Some proxies append the port.
fn hop_address(hop: &str) -> Option<IpAddr> {
    let address = hop
        .parse::<IpAddr>()
        .ok()
        .or_else(|| hop.parse::<std::net::SocketAddr>().ok().map(|a| a.ip()))
        .or_else(|| hop.strip_prefix('[')?.strip_suffix(']')?.parse().ok())?;
    Some(address.to_canonical())
}

fn through_proxy(headers: &HeaderMap, host: Option<&str>, peer: &str, scheme: &str) -> Forwarded {
    let proto = match text(headers, headers::FORWARDED_PROTO) {
        Some(proto) if proto.eq_ignore_ascii_case("https") => "https",
        Some(proto) if proto.eq_ignore_ascii_case("http") => "http",
        _ => scheme,
    };
    let host = text(headers, headers::FORWARDED_HOST).or(host);
    let port = text(headers, headers::FORWARDED_PORT)
        .filter(|port| port.parse::<u16>().is_ok())
        .unwrap_or(if proto == "https" { "443" } else { "80" });
    Forwarded::derive(host, peer, proto, port)
}

/// The first element of a possibly repeated, comma-separated header.
fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let first = headers.get(name)?.to_str().ok()?.split(',').next()?.trim();
    (!first.is_empty()).then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;

    fn client(peer: &str, trusted: &str, headers: &[(&str, &str)]) -> Client {
        let mut request = Request::builder().uri("/api/folders");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let (mut parts, ()) = request.body(()).unwrap().into_parts();
        let (_, closed) = crate::connection::channel_from(peer.parse().unwrap());
        parts.extensions.insert(ConnectInfo(closed));
        let (proxies, invalid) = TrustedProxies::parse(trusted);
        assert!(invalid.is_empty());
        Client::of(&parts, &proxies, "http", "27580")
    }

    #[test]
    fn forwarded_headers_are_ignored_without_configuration() {
        let client = client(
            "203.0.113.7",
            "",
            &[
                ("host", "tree.lan:27580"),
                ("x-forwarded-for", "198.51.100.1"),
                ("x-forwarded-proto", "https"),
                ("x-forwarded-host", "evil.example"),
            ],
        );
        assert_eq!(client.address, "203.0.113.7".parse().ok());
        assert_eq!(client.forwarded.peer, "203.0.113.7");
        assert_eq!(client.forwarded.proto, "http");
        assert_eq!(client.forwarded.host, "tree.lan");
        assert_eq!(client.forwarded.port, "27580");
    }

    #[test]
    fn a_trusted_proxy_restores_the_browser_address_and_the_nearest_untrusted_client() {
        let client = client(
            "::ffff:10.0.0.2",
            "10.0.0.0/8, 2001:db8::1",
            &[
                ("host", "gateway:80"),
                // The left end was typed by the client itself.
                ("x-forwarded-for", "127.0.0.1, 198.51.100.9:4711"),
                ("x-forwarded-for", "2001:db8::1, 10.1.1.1"),
                ("x-forwarded-proto", "https"),
                ("x-forwarded-host", "media.example"),
            ],
        );
        assert_eq!(client.address, "198.51.100.9".parse().ok());
        assert_eq!(client.forwarded.proto, "https");
        assert_eq!(client.forwarded.host, "media.example");
        assert_eq!(client.forwarded.port, "443");
    }

    #[test]
    fn garbage_in_the_chain_stops_at_the_last_known_hop() {
        let client = client(
            "10.0.0.2",
            "10.0.0.0/8",
            &[("x-forwarded-for", "198.51.100.1, unknown, 10.0.0.3")],
        );
        assert_eq!(client.address, "10.0.0.3".parse().ok());
    }

    #[test]
    fn private_addresses() {
        for (address, private) in [
            ("127.0.0.1", true),
            ("172.18.0.1", true),
            ("192.168.1.2", true),
            ("169.254.0.1", true),
            ("::ffff:10.0.0.2", true),
            ("::1", true),
            ("fd12::1", true),
            ("fe80::1", true),
            ("172.32.0.1", false),
            ("203.0.113.7", false),
            ("2001:db8::1", false),
        ] {
            assert_eq!(is_private(address.parse().unwrap()), private, "{address}");
        }
    }

    #[test]
    fn malformed_entries_are_reported_and_ranges_match() {
        let (proxies, invalid) =
            TrustedProxies::parse("172.16.0.0/12,nginx,10.0.0.1/33, ,fd00::/8,0.0.0.0/0");
        assert_eq!(invalid, ["nginx", "10.0.0.1/33"]);
        assert!(proxies.contains("172.31.255.1".parse().unwrap()));
        assert!(proxies.contains("fd12::1".parse().unwrap()));
        assert!(proxies.contains("8.8.8.8".parse().unwrap()));
        assert!(!proxies.contains("2001:db8::1".parse().unwrap()));
        assert!(!TrustedProxies::default().contains("127.0.0.1".parse().unwrap()));
    }
}
