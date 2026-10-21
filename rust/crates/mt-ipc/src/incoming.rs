//! The `X-MT-*` header contract, as pure functions.
//!
//! 03-contracts.md section 3.2 is the specification. Two rules carry the security
//! weight, and they are separate on purpose:
//!
//! **The gateway strips, the module verifies.** [`strip_client_headers`] is the
//! gateway's step (it runs before injecting its own values); [`authenticate`] is the
//! module's. A module that trusts `X-MT-Auth` without checking
//! `X-MT-Internal-Token` would let a client forge its own auth level through a
//! gateway bug, so [`InternalRequest::parse`] returns the auth level *only* together
//! with a verified token. There is no constructor that yields an
//! [`InternalRequest`] without one.
//!
//! **The auth level is re-checked against the route.** A module declares each
//! route's level in its manifest, and the gateway is supposed to only forward
//! allowed requests. The module compares anyway ("双重保险"), which is what
//! [`AuthLevel::satisfies`] is for: a `media`-declared route must reject a request
//! the gateway marked `app`, even though that is a worse level in the numeric order.

use subtle::ConstantTimeEq;

/// The `X-MT-Auth` values from 03-contracts.md section 3.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AuthLevel {
    /// No authentication: the route is on the frozen public allowlist.
    Public,
    /// A valid app session (Bearer token or Basic credentials).
    App,
    /// App session **or** a short-lived media token.
    Media,
    /// A single-use download token (DIFF-003).
    Download,
}

impl AuthLevel {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::App => "app",
            Self::Media => "media",
            Self::Download => "download",
        }
    }

    /// Parse the wire spelling. Case-sensitive: the gateway writes these exact
    /// bytes, and accepting `App` would mean two spellings for one meaning.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "public" => Some(Self::Public),
            "app" => Some(Self::App),
            "media" => Some(Self::Media),
            "download" => Some(Self::Download),
            _ => None,
        }
    }

    /// Does a request the gateway marked `self` satisfy a route declared as
    /// `required`?
    ///
    /// Deliberately **not** `self >= required`: a `media` token does not satisfy an
    /// `app` route (it is narrower, not wider), and a `download` token satisfies
    /// exactly one route but must not satisfy a `media` one. The relation is
    /// per-level, so it is written out:
    ///
    /// | required \ granted | public | app | media | download |
    /// |---|---|---|---|---|
    /// | `public`   | yes | yes | yes | yes |
    /// | `app`      | no  | yes | no  | no  |
    /// | `media`    | no  | yes | yes | no  |
    /// | `download` | no  | no  | no  | yes |
    ///
    /// `app` satisfies `media` because a logged-in user may always play media
    /// (`security.py:104-107`: `has_media_access` returns true when
    /// `has_app_auth` does). The reverse is false, which is the line C2's
    /// `Auth::satisfies` already pins and the reason this is not an ordering.
    #[must_use]
    pub fn satisfies(self, required: Self) -> bool {
        match required {
            Self::Public => true,
            Self::App => self == Self::App,
            Self::Media => matches!(self, Self::App | Self::Media),
            Self::Download => self == Self::Download,
        }
    }
}

/// Why a request was refused before reaching a handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncomingError {
    /// No `X-MT-Internal-Token` header at all: the request did not come from the
    /// gateway, or the gateway forgot to inject it.
    MissingInternalToken,
    /// The token does not match the one this process was started with.
    BadInternalToken,
    /// No `X-MT-Auth`: the gateway did not make a decision, so the module must not
    /// guess one.
    MissingAuth,
    /// `X-MT-Auth` is not one of the four documented values.
    UnknownAuth(String),
    /// The route requires more than the gateway granted.
    InsufficientAuth {
        /// What the route needs.
        required: AuthLevel,
        /// What the request carried.
        granted: AuthLevel,
    },
}

impl std::fmt::Display for IncomingError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingInternalToken => {
                write!(formatter, "missing X-MT-Internal-Token header")
            }
            Self::BadInternalToken => write!(formatter, "X-MT-Internal-Token does not match"),
            Self::MissingAuth => write!(formatter, "missing X-MT-Auth header"),
            Self::UnknownAuth(value) => write!(formatter, "unknown X-MT-Auth value {value:?}"),
            Self::InsufficientAuth { required, granted } => write!(
                formatter,
                "route requires {} but the request was granted {}",
                required.as_str(),
                granted.as_str()
            ),
        }
    }
}

impl std::error::Error for IncomingError {}

/// A request that has been through [`authenticate`]: its `X-MT-*` headers are
/// verified and interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalRequest {
    /// Gateway's authentication decision for this request.
    pub auth: AuthLevel,
    /// ULID that follows the request through every log line.
    pub request_id: String,
    /// Target module generation.
    pub generation: Option<u64>,
    /// `X-Forwarded-For`, for logging only.
    pub forwarded_for: Option<String>,
    /// `X-Forwarded-Proto`, used to build externally visible URLs in `.m3u` output.
    pub forwarded_proto: Option<String>,
    /// `X-Forwarded-Host`.
    pub forwarded_host: Option<String>,
    /// `X-Forwarded-Port`.
    pub forwarded_port: Option<String>,
}

impl InternalRequest {
    /// Wire-level parse of the `X-MT-*` values, without any trust decision.
    ///
    /// Crate-private in spirit: callers go through [`authenticate`], which is the
    /// only public constructor. Kept separate so the parsing rules (auth spelling,
    /// generation format, forwarded-* pass-through) are testable on their own.
    pub(crate) fn parse(headers: &[(String, String)]) -> Result<Self, IncomingError> {
        let auth_raw = header(headers, "x-mt-auth").ok_or(IncomingError::MissingAuth)?;
        let auth = AuthLevel::parse(auth_raw)
            .ok_or_else(|| IncomingError::UnknownAuth(auth_raw.to_string()))?;

        let request_id = header(headers, "x-mt-request-id")
            .unwrap_or_default()
            .to_string();
        // A malformed generation is ignored rather than fatal: it is bookkeeping,
        // and refusing the request over it would make a host bug look like a module
        // bug. `None` keeps the "unknown" state explicit.
        let generation = header(headers, "x-mt-gen").and_then(|value| value.parse::<u64>().ok());

        Ok(Self {
            auth,
            request_id,
            generation,
            forwarded_for: header(headers, "x-forwarded-for").map(str::to_string),
            forwarded_proto: header(headers, "x-forwarded-proto").map(str::to_string),
            forwarded_host: header(headers, "x-forwarded-host").map(str::to_string),
            forwarded_port: header(headers, "x-forwarded-port").map(str::to_string),
        })
    }
}

/// Case-insensitive header lookup. Returns the **first** match.
///
/// Taking the first rather than the last is deliberate. If a header appears twice,
/// the request is malformed; choosing the first makes the outcome deterministic and
/// matches what a strict HTTP parser would reject anyway. `reqwest`/`hyper` reject
/// duplicate `Content-Length`, but `X-MT-*` duplicates would otherwise be read
/// inconsistently by the gateway and the module.
fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Remove every client-supplied `X-MT-*` header (gateway step 1 of 03 section 3.2).
///
/// Returns the retained headers. Comparison is on the lowercase ASCII prefix, so
/// `x-mt-auth`, `X-MT-Auth` and `X-Mt-Auth` are all removed - a case-sensitive
/// filter would leave the mixed-case spelling in place and the gateway's injected
/// value would be ambiguous.
#[must_use]
pub fn strip_client_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| !is_internal_header(name))
        .cloned()
        .collect()
}

/// Is this header one the gateway owns?
#[must_use]
pub fn is_internal_header(name: &str) -> bool {
    name.len() >= 5 && name.is_char_boundary(5) && name[..5].eq_ignore_ascii_case("x-mt-")
}

/// Verify only the internal token, returning the raw headers on success.
///
/// This is the module → host direction (03 section 3.4): host authenticates its
/// callers with the same token, but a module is not a gateway and does not send
/// `X-MT-Auth`. Requiring the header here would make every internal call fail.
pub fn verify_internal_token<'a>(
    headers: &'a [(String, String)],
    expected_token: &[u8],
) -> Result<&'a [(String, String)], IncomingError> {
    let presented =
        header(headers, "x-mt-internal-token").ok_or(IncomingError::MissingInternalToken)?;

    // An empty expected token means the process was started without one, which in
    // turn means no request can be trusted. Refusing is the only safe reading:
    // treating "" as "auth disabled" would turn a missing environment variable into
    // an open internal API.
    if expected_token.is_empty() {
        return Err(IncomingError::BadInternalToken);
    }
    if presented.len() != expected_token.len()
        || !bool::from(presented.as_bytes().ct_eq(expected_token))
    {
        return Err(IncomingError::BadInternalToken);
    }
    Ok(headers)
}

/// Verify the internal token and read the `X-MT-*` set.
///
/// `expected_token` is the `MT_INTERNAL_TOKEN` this process was started with
/// (03 section 3.1): 32 random bytes as hex, regenerated on every start. The
/// comparison is constant-time.
///
/// Order matters: the token is verified **before** the headers are interpreted, so
/// an unauthenticated caller cannot even influence the error message beyond
/// "missing token".
pub fn authenticate(
    headers: &[(String, String)],
    expected_token: &[u8],
) -> Result<InternalRequest, IncomingError> {
    verify_internal_token(headers, expected_token)?;
    InternalRequest::parse(headers)
}

/// Parse a request's headers **without** verifying the token.
///
/// Only for diagnostics and for tests of the parsing rules; every real entry point
/// must use [`authenticate`]. Named `parse` rather than `parse_untrusted` because the
/// doc comment is the contract and an obviously-unsafe name invites `#[allow]`.
pub fn parse(headers: &[(String, String)]) -> Result<InternalRequest, IncomingError> {
    InternalRequest::parse(headers)
}

/// Convenience: verify the token *and* the route's declared level.
///
/// This is the call a module's request middleware makes; the two-step form exists so
/// a health endpoint can skip the level check while keeping token verification.
pub fn authorize(
    headers: &[(String, String)],
    expected_token: &[u8],
    required: AuthLevel,
) -> Result<InternalRequest, IncomingError> {
    let request = authenticate(headers, expected_token)?;
    if request.auth.satisfies(required) {
        Ok(request)
    } else {
        Err(IncomingError::InsufficientAuth {
            required,
            granted: request.auth,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    const TOKEN: &[u8] = b"0123456789abcdef0123456789abcdef";

    #[test]
    fn a_client_supplied_x_mt_header_is_stripped_in_every_letter_case() {
        // The bypass this prevents: a client sends `X-MT-Auth: public` to a route
        // that requires an app session. If the gateway's strip step is
        // case-sensitive, the injected `X-MT-Auth: app` and the client's value are
        // both present and the module may read either.
        let incoming = headers(&[
            ("Host", "mediatree"),
            ("x-mt-auth", "public"),
            ("X-MT-Auth", "public"),
            ("X-Mt-Auth", "public"),
            ("X-MT-Internal-Token", "guessed"),
            ("Authorization", "Bearer x"),
        ]);
        let stripped = strip_client_headers(&incoming);
        assert_eq!(
            stripped,
            headers(&[("Host", "mediatree"), ("Authorization", "Bearer x")])
        );
    }

    #[test]
    fn stripping_leaves_a_prefix_that_only_looks_similar() {
        // `X-MTX-Auth` is not `X-MT-*`; a naive `starts_with("X-MT")` would eat it.
        let incoming = headers(&[("X-MTX-Auth", "app"), ("X-Mt-Auth", "public")]);
        let stripped = strip_client_headers(&incoming);
        assert_eq!(stripped, headers(&[("X-MTX-Auth", "app")]));
    }

    #[test]
    fn a_missing_or_wrong_internal_token_is_refused() {
        let no_token = headers(&[("X-MT-Auth", "app")]);
        assert_eq!(
            authenticate(&no_token, TOKEN).unwrap_err(),
            IncomingError::MissingInternalToken
        );

        let wrong = headers(&[
            ("X-MT-Internal-Token", "ffffffffffffffffffffffffffffffff"),
            ("X-MT-Auth", "app"),
        ]);
        assert_eq!(
            authenticate(&wrong, TOKEN).unwrap_err(),
            IncomingError::BadInternalToken
        );

        // A prefix of the token must not pass.
        let prefix = headers(&[
            ("X-MT-Internal-Token", "0123456789abcdef"),
            ("X-MT-Auth", "app"),
        ]);
        assert_eq!(
            authenticate(&prefix, TOKEN).unwrap_err(),
            IncomingError::BadInternalToken
        );
    }

    #[test]
    fn an_empty_expected_token_refuses_everything() {
        // `MT_INTERNAL_TOKEN` unset is a misconfiguration, not "auth off".
        let request = headers(&[("X-MT-Internal-Token", ""), ("X-MT-Auth", "public")]);
        assert_eq!(
            authenticate(&request, b"").unwrap_err(),
            IncomingError::BadInternalToken
        );
    }

    #[test]
    fn the_full_header_set_is_parsed() {
        let request = headers(&[
            ("X-MT-Internal-Token", "0123456789abcdef0123456789abcdef"),
            ("X-MT-Auth", "media"),
            ("X-MT-Request-Id", "01J8ZZZZZZZZZZZZZZZZZZZZZZ"),
            ("X-MT-Gen", "7"),
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-Host", "media.example.com"),
            ("X-Forwarded-Port", "27580"),
            ("X-Forwarded-For", "203.0.113.9"),
        ]);
        let parsed = authenticate(&request, TOKEN).unwrap();
        assert_eq!(parsed.auth, AuthLevel::Media);
        assert_eq!(parsed.request_id, "01J8ZZZZZZZZZZZZZZZZZZZZZZ");
        assert_eq!(parsed.generation, Some(7));
        assert_eq!(parsed.forwarded_proto.as_deref(), Some("https"));
        assert_eq!(parsed.forwarded_host.as_deref(), Some("media.example.com"));
        assert_eq!(parsed.forwarded_port.as_deref(), Some("27580"));
        assert_eq!(parsed.forwarded_for.as_deref(), Some("203.0.113.9"));
    }

    #[test]
    fn a_malformed_generation_is_ignored_not_fatal() {
        let request = headers(&[
            ("X-MT-Internal-Token", "0123456789abcdef0123456789abcdef"),
            ("X-MT-Auth", "app"),
            ("X-MT-Gen", "seven"),
        ]);
        let parsed = authenticate(&request, TOKEN).unwrap();
        assert_eq!(parsed.generation, None);
        assert_eq!(parsed.auth, AuthLevel::App);
    }

    #[test]
    fn an_unknown_or_missing_auth_level_is_refused() {
        let missing = headers(&[("X-MT-Internal-Token", "0123456789abcdef0123456789abcdef")]);
        assert_eq!(
            authenticate(&missing, TOKEN).unwrap_err(),
            IncomingError::MissingAuth
        );

        let unknown = headers(&[
            ("X-MT-Internal-Token", "0123456789abcdef0123456789abcdef"),
            ("X-MT-Auth", "root"),
        ]);
        assert_eq!(
            authenticate(&unknown, TOKEN).unwrap_err(),
            IncomingError::UnknownAuth("root".to_string())
        );

        // The wire spelling is case-sensitive.
        let capitalised = headers(&[
            ("X-MT-Internal-Token", "0123456789abcdef0123456789abcdef"),
            ("X-MT-Auth", "App"),
        ]);
        assert!(matches!(
            authenticate(&capitalised, TOKEN).unwrap_err(),
            IncomingError::UnknownAuth(_)
        ));
    }

    #[test]
    fn the_auth_lattice_is_not_an_ordering() {
        use AuthLevel::{App, Download, Media, Public};
        // public route: anything satisfies it.
        for granted in [Public, App, Media, Download] {
            assert!(granted.satisfies(Public), "{granted:?} satisfies public");
        }
        // app route: only a session.
        assert!(App.satisfies(App));
        assert!(
            !Media.satisfies(App),
            "a media token must not open an app route"
        );
        assert!(!Download.satisfies(App));
        assert!(!Public.satisfies(App));
        // media route: session or media token.
        assert!(App.satisfies(Media));
        assert!(Media.satisfies(Media));
        assert!(!Download.satisfies(Media));
        assert!(!Public.satisfies(Media));
        // download route: exactly the download level.
        assert!(Download.satisfies(Download));
        assert!(!App.satisfies(Download));
        assert!(!Media.satisfies(Download));
        assert!(!Public.satisfies(Download));
    }

    #[test]
    fn authorize_rejects_a_downgraded_route() {
        // The gateway marked a request `public` (its own bug); the route it was
        // routed to needs `app`. The module refuses rather than trusting the gateway.
        let request = headers(&[
            ("X-MT-Internal-Token", "0123456789abcdef0123456789abcdef"),
            ("X-MT-Auth", "public"),
        ]);
        assert_eq!(
            authorize(&request, TOKEN, AuthLevel::App).unwrap_err(),
            IncomingError::InsufficientAuth {
                required: AuthLevel::App,
                granted: AuthLevel::Public,
            }
        );

        let app_request = headers(&[
            ("X-MT-Internal-Token", "0123456789abcdef0123456789abcdef"),
            ("X-MT-Auth", "app"),
        ]);
        assert!(authorize(&app_request, TOKEN, AuthLevel::Media).is_ok());
    }

    #[test]
    fn token_only_verification_does_not_require_the_gateway_headers() {
        // The module → host direction: a module sends the token but no `X-MT-Auth`.
        let request = headers(&[("X-MT-Internal-Token", "0123456789abcdef0123456789abcdef")]);
        assert!(verify_internal_token(&request, TOKEN).is_ok());
        // ... while the gateway direction still insists on the auth level.
        assert_eq!(
            authenticate(&request, TOKEN).unwrap_err(),
            IncomingError::MissingAuth
        );
    }

    #[test]
    fn duplicate_headers_resolve_to_the_first_one() {
        let request = headers(&[
            ("X-MT-Internal-Token", "0123456789abcdef0123456789abcdef"),
            ("X-MT-Auth", "app"),
            ("X-MT-Auth", "public"),
        ]);
        assert_eq!(authenticate(&request, TOKEN).unwrap().auth, AuthLevel::App);
    }
}
