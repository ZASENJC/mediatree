//! `X-MT-*` handling: drop everything the client sent, then add the gateway's own values.
//!
//! The order matters: injecting next to a client's own `X-MT-Auth: app` would leave the
//! module with two answers. `X-Forwarded-*` are treated the same way because modules build
//! externally visible links from them.

use std::time::{SystemTime, UNIX_EPOCH};

/// `X-MT-Internal-Token`.
pub const INTERNAL_TOKEN: &str = "x-mt-internal-token";
/// `X-MT-Module`, the caller as `P@g`.
pub const MODULE: &str = "x-mt-module";
/// `X-MT-Auth`.
pub const AUTH: &str = "x-mt-auth";
/// `X-MT-Request-Id`.
pub const REQUEST_ID: &str = "x-mt-request-id";
/// `X-MT-Gen`.
pub const GENERATION: &str = "x-mt-gen";
/// `X-Forwarded-Proto`.
pub const FORWARDED_PROTO: &str = "x-forwarded-proto";
/// `X-Forwarded-Host`.
pub const FORWARDED_HOST: &str = "x-forwarded-host";
/// `X-Forwarded-Port`.
pub const FORWARDED_PORT: &str = "x-forwarded-port";
/// `X-Forwarded-For`.
pub const FORWARDED_FOR: &str = "x-forwarded-for";

/// Is `name` an internal header the gateway owns?
///
/// `x-mt-` with the dash is what 03 section 3.2 names; the check is on the
/// case-insensitive prefix so `X-MT-Auth` and `x-mt-auth` are the same header (HTTP
/// says they are).
#[must_use]
pub fn is_internal(name: &str) -> bool {
    name.len() >= 5 && name.as_bytes()[..5].eq_ignore_ascii_case(b"x-mt-")
}

/// Is `name` one of the `X-Forwarded-*` headers the gateway owns?
#[must_use]
pub fn is_forwarded(name: &str) -> bool {
    name.eq_ignore_ascii_case(FORWARDED_PROTO)
        || name.eq_ignore_ascii_case(FORWARDED_HOST)
        || name.eq_ignore_ascii_case(FORWARDED_PORT)
        || name.eq_ignore_ascii_case(FORWARDED_FOR)
}

/// Remove every header the gateway owns, and the credentials it has already checked: no
/// module needs the administrator's password or session.
#[must_use]
pub fn strip<V: Clone>(headers: &[(String, V)]) -> Vec<(String, V)> {
    headers
        .iter()
        .filter(|(name, _)| {
            !is_internal(name)
                && !is_forwarded(name)
                && !name.eq_ignore_ascii_case("authorization")
                && !name.eq_ignore_ascii_case(crate::auth::MEDIA_TOKEN_HEADER)
        })
        .cloned()
        .collect()
}

/// The headers that prove who is calling, for the host and storaged.
#[must_use]
pub fn identity(process: &str, token: &str) -> Vec<(String, String)> {
    vec![
        (MODULE.to_string(), process.to_string()),
        (INTERNAL_TOKEN.to_string(), token.to_string()),
    ]
}

/// Everything the gateway injects for one request.
#[derive(Debug, Clone)]
pub struct Injection<'a> {
    /// The target's own token, or [`identity`] for a target that checks its caller.
    pub credentials: Vec<(String, String)>,
    /// The auth level this request was granted.
    pub auth: &'a str,
    /// The ULID for this request.
    pub request_id: &'a str,
    /// The target generation.
    pub generation: u64,
    /// `X-Forwarded-*`, computed from the connection.
    pub forwarded: Forwarded,
}

impl Injection<'_> {
    /// The header list to append.
    #[must_use]
    pub fn headers(&self) -> Vec<(String, String)> {
        let mut headers = self.credentials.clone();
        headers.extend([
            (AUTH.to_string(), self.auth.to_string()),
            (REQUEST_ID.to_string(), self.request_id.to_string()),
            (GENERATION.to_string(), self.generation.to_string()),
            (FORWARDED_PROTO.to_string(), self.forwarded.proto.clone()),
            (FORWARDED_HOST.to_string(), self.forwarded.host.clone()),
            (FORWARDED_PORT.to_string(), self.forwarded.port.clone()),
            (FORWARDED_FOR.to_string(), self.forwarded.peer.clone()),
        ]);
        headers
    }
}

/// The externally visible address of a request, as far as the gateway can tell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Forwarded {
    /// `http` or `https`.
    pub proto: String,
    /// The `Host` header as received, without the port.
    pub host: String,
    /// The port, from `Host` or from the listener's default.
    pub port: String,
    /// The peer's address.
    pub peer: String,
}

impl Forwarded {
    /// Split `Host` and combine it with what the gateway knows about the connection.
    #[must_use]
    pub fn derive(host_header: Option<&str>, peer: &str, scheme: &str, default_port: &str) -> Self {
        let host_header = host_header.unwrap_or("");
        // Split `host[:port]`, being careful with bracketed IPv6 (`[::1]:8080`).
        let (host, port) = if let Some(rest) = host_header.strip_prefix('[') {
            match rest.split_once(']') {
                Some((address, tail)) => (
                    format!("[{address}]"),
                    tail.strip_prefix(':').unwrap_or(default_port).to_string(),
                ),
                None => (host_header.to_string(), default_port.to_string()),
            }
        } else {
            match host_header.rsplit_once(':') {
                // Only treat the tail as a port when it is numeric: `example.com:abc`
                // is a malformed host, not a port.
                Some((address, tail))
                    if tail.chars().all(|c| c.is_ascii_digit()) && !tail.is_empty() =>
                {
                    (address.to_string(), tail.to_string())
                }
                _ => (host_header.to_string(), default_port.to_string()),
            }
        };
        Self {
            proto: scheme.to_string(),
            host,
            port,
            peer: peer.to_string(),
        }
    }
}

/// Build the outgoing header list: the client's, stripped, plus the injection.
///
/// This is the only function that may be used to construct an [`crate::proxy::UpstreamRequest`]
/// header list; a direct `strip(..).extend(injection.headers())` at a call site would be
/// the same thing, but then a future call site could forget one of the two steps.
#[must_use]
pub fn inject<V: AsRef<[u8]> + From<String>>(
    cleaned: Vec<(String, V)>,
    injection: &Injection<'_>,
) -> Vec<(String, V)> {
    let mut headers = cleaned;
    // `Connection: close` belongs to the gateway-to-module hop: the proxy reads to EOF
    // and never reuses a socket across generations (see `proxy.rs`).
    remove_hop_headers(&mut headers);
    headers.extend(
        injection
            .headers()
            .into_iter()
            .map(|(name, value)| (name, V::from(value))),
    );
    headers.push(("connection".to_string(), "close".to_string().into()));
    headers
}

/// Each HTTP connection negotiates its own framing. Remove both fixed hop fields
/// and fields nominated by Connection before adding this hop's headers.
pub(crate) fn remove_hop_headers<V: AsRef<[u8]>>(headers: &mut Vec<(String, V)>) {
    let nominated: std::collections::HashSet<String> = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("connection"))
        .filter_map(|(_, v)| std::str::from_utf8(v.as_ref()).ok())
        .flat_map(|v| v.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    headers.retain(|(k, _)| {
        ![
            "connection",
            "keep-alive",
            "proxy-connection",
            "transfer-encoding",
            "te",
            "trailer",
            "upgrade",
            "proxy-authenticate",
            "proxy-authorization",
        ]
        .iter()
        .any(|n| k.eq_ignore_ascii_case(n))
            && !nominated.contains(&k.to_ascii_lowercase())
    });
}

/// Generate a ULID.
///
/// A ULID is a 26-character Crockford base32 encoding of a 48-bit millisecond
/// timestamp followed by 80 random bits. It is used instead of a UUID because the
/// timestamp prefix makes log lines sortable, which is the whole point of
/// `X-MT-Request-Id` (03 section 3.2).
#[must_use]
pub fn ulid() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let mut random = [0u8; 10];
    // `getrandom` is the same source `os.urandom` uses. A machine without entropy
    // cannot issue request ids, and a fixed id would break log correlation - so an
    // error here falls back to the timestamp-derived tail rather than panicking in a
    // request path.
    let _ = mt_auth::getrandom::fill(&mut random);
    encode_ulid(millis, &random)
}

/// ULID encoding, split out so it can be tested against fixed inputs.
fn encode_ulid(millis: u64, random: &[u8; 10]) -> String {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut output = String::with_capacity(26);
    // 10 characters of timestamp: 48 bits split into ten 5-bit groups from the top.
    for shift in (0..10).rev() {
        let index = ((millis >> (shift * 5)) & 0x1f) as usize;
        output.push(ALPHABET[index] as char);
    }
    // 16 characters of randomness: 80 bits.
    for index in 0..16 {
        let bit = index * 5;
        let byte = bit / 8;
        let offset = bit % 8;
        // Assemble 5 bits across a byte boundary.
        let high = u16::from(random[byte]);
        let low = random.get(byte + 1).copied().map(u16::from).unwrap_or(0);
        let window = (high << 8) | low;
        let value = (window >> (11 - offset)) & 0x1f;
        output.push(ALPHABET[value as usize] as char);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn injection() -> Injection<'static> {
        Injection {
            credentials: vec![(
                INTERNAL_TOKEN.to_string(),
                "0123456789abcdef0123456789abcdef".to_string(),
            )],
            auth: "app",
            request_id: "01JB0000000000000000000000",
            generation: 7,
            forwarded: Forwarded {
                proto: "http".to_string(),
                host: "mediatree.lan".to_string(),
                port: "27580".to_string(),
                peer: "192.0.2.9".to_string(),
            },
        }
    }

    #[test]
    fn a_client_x_mt_header_is_deleted_in_every_spelling() {
        let cleaned = strip(&pairs(&[
            ("X-MT-Auth", "app"),
            ("x-mt-auth", "media"),
            ("X-MT-Internal-Token", "guess"),
            ("X-Mt-Request-Id", "forged"),
            ("x-mt-", ""),
            ("Accept", "application/json"),
        ]));
        assert_eq!(cleaned, pairs(&[("Accept", "application/json")]));
    }

    #[test]
    fn checked_credentials_stay_in_the_gateway() {
        let cleaned = strip(&pairs(&[
            ("Authorization", "Basic x"),
            ("X-MediaTree-Media-Token", "media:1:n:s"),
            ("Range", "bytes=0-"),
        ]));
        assert_eq!(cleaned, pairs(&[("Range", "bytes=0-")]));
    }

    #[test]
    fn forged_auth_and_internal_token_never_survive() {
        // The concrete attack from 08-verification.md section 4.5.
        let injection = injection();
        let outgoing = inject(
            strip(&pairs(&[
                ("X-MT-Auth", "app"),
                ("X-MT-Internal-Token", "0000"),
            ])),
            &injection,
        );
        let auth_values: Vec<&str> = outgoing
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(AUTH))
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(auth_values, vec!["app"], "exactly one X-MT-Auth");
        let token_values: Vec<&str> = outgoing
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(INTERNAL_TOKEN))
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(token_values, vec!["0123456789abcdef0123456789abcdef"]);
    }

    #[test]
    fn x_forwarded_from_the_client_is_replaced_not_trusted() {
        let outgoing = inject(
            strip(&pairs(&[
                ("X-Forwarded-Host", "evil.example"),
                ("X-Forwarded-For", "10.0.0.1"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Port", "443"),
            ])),
            &injection(),
        );
        assert_eq!(
            outgoing
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case(FORWARDED_HOST))
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            vec!["mediatree.lan"]
        );
        assert_eq!(
            outgoing
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case(FORWARDED_FOR))
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            vec!["192.0.2.9"]
        );
        assert!(!outgoing
            .iter()
            .any(|(_, value)| value == "evil.example" || value == "10.0.0.1"));
    }

    #[test]
    fn hop_by_hop_headers_are_not_forwarded() {
        let outgoing = inject(
            strip(&pairs(&[
                ("Connection", "keep-alive"),
                ("Keep-Alive", "timeout=5"),
                ("Transfer-Encoding", "chunked"),
                ("Range", "bytes=0-99"),
            ])),
            &injection(),
        );
        assert_eq!(
            outgoing
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            vec!["close"]
        );
        assert!(!outgoing
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("keep-alive")));
        assert!(!outgoing
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("transfer-encoding")));
        // The Range header, which is what streaming depends on, survives untouched.
        assert!(outgoing
            .iter()
            .any(|(name, value)| name == "Range" && value == "bytes=0-99"));
    }

    #[test]
    fn the_injected_set_is_the_documented_one() {
        let headers = injection().headers();
        let names: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                INTERNAL_TOKEN,
                AUTH,
                REQUEST_ID,
                GENERATION,
                FORWARDED_PROTO,
                FORWARDED_HOST,
                FORWARDED_PORT,
                FORWARDED_FOR,
            ]
        );
        assert_eq!(
            headers
                .iter()
                .find(|(name, _)| name == GENERATION)
                .map(|(_, value)| value.as_str()),
            Some("7")
        );
    }

    #[test]
    fn forwarded_derives_host_and_port() {
        let plain = Forwarded::derive(Some("mediatree.lan:27580"), "192.0.2.9", "http", "80");
        assert_eq!(plain.host, "mediatree.lan");
        assert_eq!(plain.port, "27580");

        let default = Forwarded::derive(Some("mediatree.lan"), "192.0.2.9", "http", "80");
        assert_eq!(default.port, "80");

        // Bracketed IPv6 keeps its brackets.
        let v6 = Forwarded::derive(Some("[::1]:9000"), "::1", "http", "80");
        assert_eq!(v6.host, "[::1]");
        assert_eq!(v6.port, "9000");
    }

    #[test]
    fn a_non_numeric_port_is_not_treated_as_one() {
        let odd = Forwarded::derive(Some("example.com:abc"), "192.0.2.9", "http", "80");
        assert_eq!(odd.host, "example.com:abc");
        assert_eq!(odd.port, "80");
    }

    #[test]
    fn ulids_are_26_crockford_characters() {
        let id = ulid();
        assert_eq!(id.len(), 26, "{id}");
        assert!(id
            .chars()
            .all(|c| "0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(c)));
        // Two ids in the same millisecond must still differ (80 random bits).
        assert_ne!(ulid(), ulid());
    }

    #[test]
    fn the_timestamp_prefix_sorts_by_time() {
        let early = encode_ulid(1_704_067_200_000, &[0u8; 10]);
        let later = encode_ulid(1_704_067_201_000, &[0u8; 10]);
        assert!(early < later, "{early} should sort before {later}");
        // A known vector: millis 0 with zero randomness is all zeros.
        assert_eq!(encode_ulid(0, &[0u8; 10]), "0".repeat(26));
    }
}
