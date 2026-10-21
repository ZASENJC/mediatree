//! The four auth levels, and the DIFF-004 gate that closes F-04.
//!
//! `backend/app/security.py` is the source. The port has to preserve three
//! behaviours that are easy to "improve" into a regression, so each is called out
//! where it is implemented:
//!
//! * **The allowlist runs first** and short-circuits everything (`allowlist.rs`).
//! * **A media route is an `if/else`, not a fallthrough.** A media route is opened
//!   by app auth *or* a media token, and nothing else; there is no third path.
//! * **`auth_configured == false` means no credential is examined at all**, which
//!   is DIFF-004 and the reason F-04 stops working. Python only had this guard on
//!   the session branch (`security.py:92-93`); the media branch consulted a
//!   *public constant* secret instead. See [`AuthState::verify_media`].
//!
//! # The four levels (03-contracts.md section 1)
//!
//! | level | how it is satisfied | Python |
//! |---|---|---|
//! | `public` | a row on the allowlist | `security.py:37-44` |
//! | `app` | `Basic` credentials or a signed `Bearer` session token | `has_app_auth` |
//! | `media` | app auth **or** `?token=` / `X-MediaTree-Media-Token` | `has_media_access` |
//! | `download` | a single-use `?dl=` token bound to method + path (DIFF-003) | new |
//!
//! `download` is new in Rust (DIFF-003): Python's backup links simply failed. The
//! level only ever satisfies a `download` route, so it cannot be used to read
//! anything else (see `contracts::Auth::satisfies`).

use std::sync::Arc;

use mt_auth::{verify_at, verify_password, TokenKind, TokenSigner};

/// `X-MediaTree-Media-Token` (`security.py:130`).
pub const MEDIA_TOKEN_HEADER: &str = "x-media-tree-media-token";

/// The query parameters a request may carry a credential in.
pub const MEDIA_TOKEN_PARAM: &str = "token";
/// The DIFF-003 download token parameter.
pub const DOWNLOAD_TOKEN_PARAM: &str = "dl";

/// Immutable snapshot of everything auth needs from `config.json`.
///
/// Replaced atomically when the configuration changes (04-hot-swap.md section 4
/// makes the same demand of the route table), so a request in flight keeps
/// answering against the credentials it started with. Never constructed from
/// request data: `secret` and `configured` both come from the host.
#[derive(Debug)]
pub struct AuthState {
    /// `settings.auth_user`.
    pub user: String,
    /// `settings.auth_password_hash` - `pbkdf2:…` after setup, empty on an install
    /// that only ever set `AUTH_PASS`.
    pub password_hash: String,
    /// `settings.auth_pass` - the `AUTH_PASS` deployment mode.
    pub password: String,
    /// `settings.auth_configured`, already collapsed to a bool.
    pub configured: bool,
    signer: TokenSigner,
    /// `true` when `auth_password_hash` is empty, i.e. the plaintext comparison
    /// branch of `verify_auth_credentials` (`auth.py:27`) is the live one.
    plaintext_mode: bool,
}

impl AuthState {
    /// Build the state from the five values `config.json` holds.
    ///
    /// `fallback_secret` is `MEDIATREE_MEDIA_TOKEN_SECRET`. It is accepted because
    /// `auth_secret()` reads it (`auth.py:11`) and a deployment that set it must
    /// keep its tokens valid across the cutover; it cannot resurrect F-04, because
    /// `configured == false` disables signing and verification (DIFF-004).
    #[must_use]
    pub fn new(
        user: impl Into<String>,
        password_hash: impl Into<String>,
        password: impl Into<String>,
        fallback_secret: Option<&str>,
    ) -> Self {
        let user = user.into();
        let password_hash = password_hash.into();
        let password = password.into();
        // `config.py:106-107` verbatim: `bool(auth_user and (auth_pass or auth_password_hash))`.
        // Note it is truthiness, not `.strip().is_empty()`, so a username of
        // "   " still counts as configured (spec section 6.5, OPEN-B8-5).
        let configured = !user.is_empty() && (!password.is_empty() || !password_hash.is_empty());
        let material = if password_hash.is_empty() {
            password.as_str()
        } else {
            password_hash.as_str()
        };
        let secret = TokenSigner::secret_from(&user, material, fallback_secret);
        let plaintext_mode = password_hash.is_empty();
        Self {
            signer: TokenSigner::new(secret, configured),
            user,
            password_hash,
            password,
            configured,
            plaintext_mode,
        }
    }

    /// An install with no administrator: nothing signs, nothing verifies.
    #[must_use]
    pub fn uninitialized(fallback_secret: Option<&str>) -> Self {
        Self::new("", "", "", fallback_secret)
    }

    /// `settings.auth_configured`.
    #[must_use]
    pub fn configured(&self) -> bool {
        self.configured
    }

    /// Sign a session token (7 days) - DIFF-004 returns `None` when unconfigured.
    #[must_use]
    pub fn sign_session(&self, expiry: i64, nonce: &str) -> Option<String> {
        self.signer.sign(TokenKind::Session, expiry, nonce)
    }

    /// Sign a media token (6 hours) - DIFF-004 returns `None` when unconfigured.
    #[must_use]
    pub fn sign_media(&self, expiry: i64, nonce: &str) -> Option<String> {
        self.signer.sign(TokenKind::Media, expiry, nonce)
    }

    /// Verify a session token.
    ///
    /// Python had the `auth_configured` guard here already
    /// (`security.py:92-93`), which is why F-04-5 (a forged `auth:` token used as
    /// a Bearer) was never exploitable. The guard now lives inside
    /// [`TokenSigner::verify`], so both token families share it.
    #[must_use]
    pub fn verify_session(&self, token: &str, now: i64) -> bool {
        verify_at(&self.signer, token, TokenKind::Session, now)
    }

    /// Verify a media token.
    ///
    /// **This is DIFF-004.** Python's `_verify_media_token` (`security.py:101-102`)
    /// went straight to `_verify_signed_token`, which used the published default
    /// secret when the install was uninitialised - so anybody could mint a media
    /// token for an unconfigured server and read every media route (F-04-1/2/3/4).
    /// Here the signer refuses to verify while `configured` is false, and the
    /// explicit check below makes the intent readable at the call site instead of
    /// hidden in another crate.
    #[must_use]
    pub fn verify_media(&self, token: &str, now: i64) -> bool {
        if !self.configured {
            return false;
        }
        verify_at(&self.signer, token, TokenKind::Media, now)
    }

    /// `verify_auth_credentials` (`auth.py:16-28`), with the transparent upgrade
    /// reported instead of written.
    ///
    /// The caller decides whether to persist `upgrade`, because this crate has no
    /// access to `config.json` (red line 4: no process globals) and because a
    /// failed write must not turn a successful login into a failed one
    /// (`config.py:191-192` swallows the same error).
    #[must_use]
    pub fn verify_credentials(&self, username: &str, password: &str) -> CredentialCheck {
        if !self.configured {
            return CredentialCheck::Rejected;
        }
        // `hmac.compare_digest` in Python, constant time here too: a timing oracle
        // on the username would leak it one byte at a time.
        if !constant_time_eq(username.as_bytes(), self.user.as_bytes()) {
            return CredentialCheck::Rejected;
        }
        if self.plaintext_mode {
            // `hmac.compare_digest(password or "", auth_pass or "")`.
            return if constant_time_eq(password.as_bytes(), self.password.as_bytes()) {
                CredentialCheck::Accepted { upgrade: None }
            } else {
                CredentialCheck::Rejected
            };
        }
        let check = verify_password(password, &self.password_hash);
        if check.valid {
            CredentialCheck::Accepted {
                upgrade: check.upgraded,
            }
        } else {
            CredentialCheck::Rejected
        }
    }

    /// Does the install use the plaintext `AUTH_PASS` comparison?
    #[must_use]
    pub fn plaintext_mode(&self) -> bool {
        self.plaintext_mode
    }

    /// The password hash, for the caller that persists an upgrade.
    #[must_use]
    pub fn password_hash(&self) -> &str {
        &self.password_hash
    }
}

/// Result of [`AuthState::verify_credentials`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialCheck {
    /// The credentials are right.
    Accepted {
        /// `Some(new_hash)` when a legacy `sha256` hash was just upgraded; the
        /// caller persists it and clears `auth_pass`, like `auth.py:21-27`.
        upgrade: Option<String>,
    },
    /// Wrong username, wrong password, or no administrator configured.
    Rejected,
}

impl CredentialCheck {
    /// Shorthand for `matches!(self, Self::Accepted { .. })`.
    #[must_use]
    pub fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }
}

/// Everything one request offers as a credential.
///
/// Collected once, before the decision, so the decision function stays pure and a
/// test can hand-build any combination without an HTTP request.
#[derive(Debug, Clone, Copy, Default)]
pub struct Presented<'a> {
    /// The raw `Authorization` header, if any.
    pub authorization: Option<&'a str>,
    /// `?token=` - Python's `request.query_params.get("token") or ""`.
    pub media_token_query: Option<&'a str>,
    /// `X-MediaTree-Media-Token`.
    pub media_token_header: Option<&'a str>,
    /// `?dl=` (DIFF-003).
    pub download_token: Option<&'a str>,
}

/// The outcome of the auth decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The request may be forwarded, with this `X-MT-Auth` value.
    Allow(Level),
    /// `401 {"detail": "Unauthorized"}`.
    Deny,
}

/// The value written into `X-MT-Auth` (03-contracts.md section 3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// `public`
    Public,
    /// `app`
    App,
    /// `media`
    Media,
    /// `download`
    Download,
}

impl Level {
    /// The wire spelling, identical to `contracts::Auth::as_str`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::App => "app",
            Self::Media => "media",
            Self::Download => "download",
        }
    }
}

/// How a media token was obtained, for the log line and for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaSource {
    /// `?token=` - always wins when non-empty (`security.py:130`).
    Query,
    /// `X-MediaTree-Media-Token` - only consulted when the query parameter is
    /// absent or empty.
    Header,
}

/// The request's app-level credential, if any.
#[must_use]
pub fn app_credential(state: &AuthState, presented: &Presented<'_>, now: i64) -> bool {
    if !state.configured() {
        // `security.py:106-107`: not one header is even read.
        return false;
    }
    match crate::basic::parse_authorization(presented.authorization) {
        // Bearer is tried first and a failure does **not** fall back to Basic:
        // Python's two `if`s are on the same header, so only one of them can
        // match (`security.py:109-117`).
        crate::basic::Credentials::Bearer(token) => state.verify_session(&token, now),
        crate::basic::Credentials::Basic { username, password } => {
            state.verify_credentials(&username, &password).is_accepted()
        }
        // A malformed Basic payload and an absent header are both "no credential"
        // (Python catches the decode error and returns False).
        crate::basic::Credentials::Malformed | crate::basic::Credentials::Absent => false,
    }
}

/// `has_media_access` (`security.py:127-133`): app auth first, then the token.
///
/// The precedence inside the token branch is Python's `or`, which is *truthiness*
/// short-circuit: a non-empty but invalid `?token=` wins over a valid header and
/// the request is rejected. Golden variant `media-query-shadow` pins that, and it
/// is why the header is only read when the query value is missing or empty.
#[must_use]
pub fn media_access(state: &AuthState, presented: &Presented<'_>, now: i64) -> Option<MediaSource> {
    if app_credential(state, presented, now) {
        // App auth satisfies a media route; `has_app_auth` returns true first.
        return Some(MediaSource::Query);
    }
    let token = match presented.media_token_query {
        Some(value) if !value.is_empty() => value,
        _ => presented.media_token_header.unwrap_or(""),
    };
    if token.is_empty() {
        return None;
    }
    if state.verify_media(token, now) {
        // Report which carrier was actually used.
        Some(
            if presented
                .media_token_query
                .is_some_and(|value| !value.is_empty())
            {
                MediaSource::Query
            } else {
                MediaSource::Header
            },
        )
    } else {
        None
    }
}

/// The download-token store, shared by `/api/download-token` and the routes it
/// unlocks.
///
/// Single use is tracked here rather than inside the token, because a token that
/// recorded its own consumption would still be replayable within its 60-second
/// window on a second gateway and would need a mutable field the format does not
/// have. The store is bounded: an expired entry is dropped on sight and the map is
/// swept whenever it grows past [`DownloadStore::SWEEP_THRESHOLD`], so a client
/// minting tokens in a loop cannot grow it without bound.
#[derive(Debug, Default)]
pub struct DownloadStore {
    issued: Vec<IssuedDownload>,
}

/// One minted token.
#[derive(Debug, Clone)]
pub struct IssuedDownload {
    /// The token as sent to the client.
    pub token: String,
    /// Absolute expiry (unix seconds).
    pub expires_at: i64,
    /// Method the token is bound to, upper-case.
    pub method: String,
    /// Path the token is bound to, **without** the query string.
    pub path: String,
    /// Set when the token has been redeemed.
    pub used: bool,
}

impl DownloadStore {
    /// How many entries may accumulate before the sweep runs.
    pub const SWEEP_THRESHOLD: usize = 256;

    /// Register a freshly minted token.
    pub fn insert(&mut self, issued: IssuedDownload, now: i64) {
        if self.issued.len() >= Self::SWEEP_THRESHOLD {
            self.issued.retain(|entry| entry.expires_at >= now);
        }
        self.issued.push(issued);
    }

    /// Redeem a token for `(method, path)` at `now`.
    ///
    /// Returns `true` at most once per token: the entry is marked `used` before the
    /// function returns, so two concurrent requests for the same link cannot both
    /// succeed. A token whose binding does not match is *not* consumed (a wrong
    /// method is a client bug, not an attack, and burning it would be unhelpful).
    pub fn redeem(&mut self, token: &str, method: &str, path: &str, now: i64) -> bool {
        let Some(entry) = self
            .issued
            .iter_mut()
            .find(|entry| entry.token == token && !entry.used)
        else {
            return false;
        };
        if entry.expires_at < now {
            return false;
        }
        if !constant_time_eq(entry.method.as_bytes(), method.as_bytes()) || entry.path != path {
            return false;
        }
        entry.used = true;
        true
    }

    /// Number of live entries, for tests and metrics.
    #[must_use]
    pub fn len(&self) -> usize {
        self.issued.len()
    }

    /// Is the store empty?
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.issued.is_empty()
    }
}

/// `true` when two byte strings are equal without an early exit.
///
/// The length check is not constant time, which is fine for every use here: the
/// username, the password and the token signature all have lengths that are either
/// public or fixed.
#[must_use]
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    left.len() == right.len() && bool::from(left.ct_eq(right))
}

/// An [`Arc`] of the auth state, which is how the router holds it.
pub type SharedAuth = Arc<AuthState>;

#[cfg(test)]
mod tests {
    use super::*;
    use mt_auth::{hash_password, PBKDF2_ITERATIONS};

    const NOW: i64 = 1_704_067_200;
    const PASSWORD: &str = "B8MatrixPass1";
    const NONCE: &str = "b8Nonce0-_abcdefghijklm";

    fn configured_state() -> AuthState {
        AuthState::new("b8admin", hash_password(PASSWORD), "", None)
    }

    #[test]
    fn auth_configured_is_truthiness_not_trimming() {
        // The six rows of spec section 6.5, in order.
        assert!(!AuthState::new("", "", "", None).configured());
        assert!(!AuthState::new("admin", "", "", None).configured());
        assert!(!AuthState::new("", "x", "", None).configured());
        assert!(AuthState::new("admin", "", "x", None).configured());
        assert!(AuthState::new("admin", "pbkdf2:aa:bb", "", None).configured());
        // A whitespace-only username still counts (OPEN-B8-5, unchanged).
        assert!(AuthState::new("   ", "", "x", None).configured());
    }

    #[test]
    fn credentials_compare_username_constant_time_and_then_the_password() {
        let state = configured_state();
        assert!(state.verify_credentials("b8admin", PASSWORD).is_accepted());
        assert!(!state.verify_credentials("B8Admin", PASSWORD).is_accepted());
        assert!(!state
            .verify_credentials("b8admin", "B8MatrixPass9")
            .is_accepted());
        // An empty password never matches a real hash.
        assert!(!state.verify_credentials("b8admin", "").is_accepted());
    }

    #[test]
    fn an_unconfigured_install_rejects_every_credential() {
        // DIFF-004's first half: no administrator, no way in.
        let state = AuthState::uninitialized(None);
        assert!(!state.verify_credentials("", "").is_accepted());
        assert!(!state.verify_credentials("admin", "x").is_accepted());
    }

    #[test]
    fn media_tokens_are_refused_while_unconfigured_even_with_the_published_secret() {
        // THE F-04 ATTACK. An attacker knows `mediatree-uninitialized-token-secret`
        // (it is in the source) and can mint a perfectly valid media token with it.
        let published = TokenSigner::new("mediatree-uninitialized-token-secret", true);
        let forged = published
            .sign(TokenKind::Media, NOW + 86_400, NONCE)
            .expect("the attacker's own signer mints it");
        assert!(verify_at(&published, &forged, TokenKind::Media, NOW));

        // Our state is unconfigured, so it refuses - which Python did not do.
        let state = AuthState::uninitialized(None);
        assert!(!state.verify_media(&forged, NOW));

        // And it will not mint one either, so the client never receives one.
        assert_eq!(state.sign_media(NOW + 86_400, NONCE), None);
    }

    #[test]
    fn a_configured_install_accepts_a_media_token_it_signed() {
        let state = configured_state();
        let token = state.sign_media(NOW + 86_400, NONCE).expect("signs");
        assert!(state.verify_media(&token, NOW));
        // Kind confusion stays rejected in both directions.
        let session = state.sign_session(NOW + 86_400, NONCE).expect("signs");
        assert!(!state.verify_media(&session, NOW));
        assert!(state.verify_session(&session, NOW));
        assert!(!state.verify_session(&token, NOW));
    }

    #[test]
    fn media_token_precedence_is_python_or_truthiness() {
        let state = configured_state();
        let good = state.sign_media(NOW + 100, NONCE).expect("signs");

        // A valid header opens the route.
        assert_eq!(
            media_access(
                &state,
                &Presented {
                    media_token_header: Some(&good),
                    ..Presented::default()
                },
                NOW
            ),
            Some(MediaSource::Header)
        );

        // A *non-empty* garbage query wins over the valid header -> rejected.
        assert_eq!(
            media_access(
                &state,
                &Presented {
                    media_token_query: Some("garbage"),
                    media_token_header: Some(&good),
                    ..Presented::default()
                },
                NOW
            ),
            None
        );

        // An *empty* query falls through to the header.
        assert_eq!(
            media_access(
                &state,
                &Presented {
                    media_token_query: Some(""),
                    media_token_header: Some(&good),
                    ..Presented::default()
                },
                NOW
            ),
            Some(MediaSource::Header)
        );
    }

    #[test]
    fn app_auth_satisfies_a_media_route() {
        let state = configured_state();
        let session = state.sign_session(NOW + 100, NONCE).expect("signs");
        let header = format!("Bearer {session}");
        assert_eq!(
            media_access(
                &state,
                &Presented {
                    authorization: Some(&header),
                    ..Presented::default()
                },
                NOW
            ),
            Some(MediaSource::Query)
        );
    }

    #[test]
    fn download_tokens_are_single_use_and_path_bound() {
        let mut store = DownloadStore::default();
        store.insert(
            IssuedDownload {
                token: "download:1:a:b:c".to_string(),
                expires_at: NOW + 60,
                method: "GET".to_string(),
                path: "/api/backup".to_string(),
                used: false,
            },
            NOW,
        );
        // First use on the right route succeeds...
        assert!(store.redeem("download:1:a:b:c", "GET", "/api/backup", NOW));
        // ...and the second does not, even one second later.
        assert!(!store.redeem("download:1:a:b:c", "GET", "/api/backup", NOW + 1));
        // A token bound to another path never opens this one.
        store.insert(
            IssuedDownload {
                token: "download:1:a:b:d".to_string(),
                expires_at: NOW + 60,
                method: "GET".to_string(),
                path: "/api/backup".to_string(),
                used: false,
            },
            NOW,
        );
        assert!(!store.redeem("download:1:a:b:d", "GET", "/api/other", NOW));
        assert!(!store.redeem("download:1:a:b:d", "POST", "/api/backup", NOW));
        // Expiry is enforced.
        assert!(!store.redeem("download:1:a:b:d", "GET", "/api/backup", NOW + 61));
    }

    #[test]
    fn the_download_store_sweeps_expired_entries() {
        let mut store = DownloadStore::default();
        for index in 0..DownloadStore::SWEEP_THRESHOLD {
            store.insert(
                IssuedDownload {
                    token: format!("t{index}"),
                    expires_at: NOW - 1,
                    method: "GET".to_string(),
                    path: "/api/backup".to_string(),
                    used: false,
                },
                NOW,
            );
        }
        assert_eq!(store.len(), DownloadStore::SWEEP_THRESHOLD);
        // The next insert triggers the sweep and the expired rows disappear.
        store.insert(
            IssuedDownload {
                token: "live".to_string(),
                expires_at: NOW + 60,
                method: "GET".to_string(),
                path: "/api/backup".to_string(),
                used: false,
            },
            NOW,
        );
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn plaintext_mode_compares_auth_pass() {
        let state = AuthState::new("admin", "", "pw", None);
        assert!(state.plaintext_mode());
        assert!(state.verify_credentials("admin", "pw").is_accepted());
        assert!(!state.verify_credentials("admin", "pW").is_accepted());
        assert!(!state.verify_credentials("", "pw").is_accepted());
    }

    #[test]
    fn unconfigured_never_reads_the_authorization_header() {
        let state = AuthState::uninitialized(None);
        // Even a Bearer token signed with the published secret is not looked at.
        let forged = TokenSigner::new("mediatree-uninitialized-token-secret", true)
            .sign(TokenKind::Session, NOW + 100, NONCE)
            .unwrap();
        let header = format!("Bearer {forged}");
        assert!(!app_credential(
            &state,
            &Presented {
                authorization: Some(&header),
                ..Presented::default()
            },
            NOW
        ));
    }

    #[test]
    fn the_pbkdf2_iteration_count_is_the_documented_one() {
        // Guards against a "faster" hash slipping in: the storage format is part of
        // the data contract (05-data-compat.md section 2).
        assert_eq!(PBKDF2_ITERATIONS, 100_000);
    }
}
