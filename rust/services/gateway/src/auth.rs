//! Credentials and tokens: who may use which route.
//!
//! | level | how it is satisfied | Python |
//! |---|---|---|
//! | `public` | a row on the allowlist | `security.py:37-44` |
//! | `app` | `Basic` credentials or a signed `Bearer` session token | `has_app_auth` |
//! | `media` | app auth **or** `?token=` / `X-MediaTree-Media-Token` | `has_media_access` |
//! | `download` | a single-use `?dl=` token bound to method + path | DIFF-003 |

use mt_auth::{verify_at, verify_password, TokenKind, TokenSigner};

/// The media token header.
pub const MEDIA_TOKEN_HEADER: &str = "x-mediatree-media-token";
/// The media token query parameter.
pub const MEDIA_TOKEN_PARAM: &str = "token";
/// The download token query parameter.
pub const DOWNLOAD_TOKEN_PARAM: &str = "dl";

/// The administrator's credentials and the token signer derived from them.
pub struct AuthState {
    user: String,
    password_hash: String,
    password: String,
    configured: bool,
    signer: TokenSigner,
}

impl AuthState {
    /// `password_hash` wins over the plaintext `AUTH_PASS`, like `auth_secret()`.
    #[must_use]
    pub fn new(
        user: impl Into<String>,
        password_hash: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        let user = user.into();
        let password_hash = password_hash.into();
        let password = password.into();
        // Truthiness, not `strip()`: a username of "   " counts as configured.
        let configured = !user.is_empty() && (!password.is_empty() || !password_hash.is_empty());
        let mut state = Self {
            signer: TokenSigner::new(Vec::new(), false),
            user,
            password_hash,
            password,
            configured,
        };
        state.signer = TokenSigner::new(state.secret(), configured);
        state
    }

    /// An install with no administrator: nothing signs, nothing verifies.
    #[must_use]
    pub fn uninitialized() -> Self {
        Self::new("", "", "")
    }

    /// Is there an administrator?
    #[must_use]
    pub fn configured(&self) -> bool {
        self.configured
    }

    /// The administrator's username.
    #[must_use]
    pub fn user(&self) -> &str {
        &self.user
    }

    /// The hash, or the plaintext on an `AUTH_PASS` install.
    pub(crate) fn stored(&self) -> &str {
        if self.password_hash.is_empty() {
            &self.password
        } else {
            &self.password_hash
        }
    }

    /// `auth_secret()`: every token family is signed with it.
    pub(crate) fn secret(&self) -> String {
        format!("{}:{}", self.user, self.stored())
    }

    /// Same administrator, same stored credentials.
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        self.user == other.user
            && self.password_hash == other.password_hash
            && self.password == other.password
    }

    /// Sign a session token.
    #[must_use]
    pub fn sign_session(&self, expiry: i64, nonce: &str) -> Option<String> {
        self.signer.sign(TokenKind::Session, expiry, nonce)
    }

    /// Sign a media token.
    #[must_use]
    pub fn sign_media(&self, expiry: i64, nonce: &str) -> Option<String> {
        self.signer.sign(TokenKind::Media, expiry, nonce)
    }

    /// Verify a session token.
    #[must_use]
    pub fn verify_session(&self, token: &str, now: i64) -> bool {
        verify_at(&self.signer, token, TokenKind::Session, now)
    }

    /// Verify a media token.
    #[must_use]
    pub fn verify_media(&self, token: &str, now: i64) -> bool {
        verify_at(&self.signer, token, TokenKind::Media, now)
    }

    /// `verify_auth_credentials`. Runs PBKDF2, so async callers move it off the runtime.
    /// The upgraded hash is returned for the caller to persist.
    #[must_use]
    pub fn verify_credentials(&self, username: &str, password: &str) -> CredentialCheck {
        if !self.configured || !constant_time_eq(username.as_bytes(), self.user.as_bytes()) {
            return CredentialCheck::Rejected;
        }
        if self.password_hash.is_empty() {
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
}

impl std::fmt::Debug for AuthState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AuthState")
            .field("configured", &self.configured)
            .finish_non_exhaustive()
    }
}

/// Result of [`AuthState::verify_credentials`].
#[derive(Clone, PartialEq, Eq)]
pub enum CredentialCheck {
    /// The credentials are right.
    Accepted {
        /// The PBKDF2 replacement for a legacy `sha256` hash.
        upgrade: Option<String>,
    },
    /// Wrong username, wrong password, or no administrator.
    Rejected,
}

impl std::fmt::Debug for CredentialCheck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Accepted { .. } => "Accepted",
            Self::Rejected => "Rejected",
        })
    }
}

impl CredentialCheck {
    /// Shorthand for `matches!(self, Self::Accepted { .. })`.
    #[must_use]
    pub fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }
}

/// The media token a request presents. Python's `or` is truthiness: a non-empty query value
/// wins over the header even when it is invalid.
#[must_use]
pub fn presented_media_token<'a>(query: Option<&'a str>, header: Option<&'a str>) -> &'a str {
    query
        .filter(|value| !value.is_empty())
        .or(header)
        .unwrap_or("")
}

/// Compare without an early exit. The length is not secret here.
#[must_use]
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    left.len() == right.len() && bool::from(left.ct_eq(right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_auth::hash_password;

    const NOW: i64 = 1_704_067_200;
    const PASSWORD: &str = "B8MatrixPass1";
    const NONCE: &str = "b8Nonce0-_abcdefghijklm";

    fn configured_state() -> AuthState {
        AuthState::new("b8admin", hash_password(PASSWORD), "")
    }

    #[test]
    fn auth_configured_is_truthiness_not_trimming() {
        assert!(!AuthState::new("", "", "").configured());
        assert!(!AuthState::new("admin", "", "").configured());
        assert!(!AuthState::new("", "x", "").configured());
        assert!(AuthState::new("admin", "", "x").configured());
        assert!(AuthState::new("admin", "pbkdf2:aa:bb", "").configured());
        assert!(AuthState::new("   ", "", "x").configured());
    }

    #[test]
    fn credentials_need_the_exact_username_and_password() {
        let hashed = configured_state();
        let plain = AuthState::new("b8admin", "", PASSWORD);
        for state in [&hashed, &plain] {
            assert!(state.verify_credentials("b8admin", PASSWORD).is_accepted());
            assert!(!state.verify_credentials("B8Admin", PASSWORD).is_accepted());
            assert!(!state
                .verify_credentials("b8admin", "B8MatrixPass9")
                .is_accepted());
            assert!(!state.verify_credentials("b8admin", "").is_accepted());
        }
    }

    #[test]
    fn an_unconfigured_install_accepts_no_credential_and_no_published_secret() {
        let state = AuthState::uninitialized();
        assert!(!state.verify_credentials("", "").is_accepted());
        assert!(!state.verify_credentials("admin", "x").is_accepted());
        let forged = TokenSigner::new("mediatree-uninitialized-token-secret", true);
        let media = forged.sign(TokenKind::Media, NOW + 100, NONCE).unwrap();
        let session = forged.sign(TokenKind::Session, NOW + 100, NONCE).unwrap();
        assert!(!state.verify_media(&media, NOW));
        assert!(!state.verify_session(&session, NOW));
        assert_eq!(state.sign_media(NOW + 100, NONCE), None);
    }

    #[test]
    fn the_two_token_kinds_are_not_interchangeable() {
        let state = configured_state();
        let media = state.sign_media(NOW + 100, NONCE).unwrap();
        let session = state.sign_session(NOW + 100, NONCE).unwrap();
        assert!(state.verify_media(&media, NOW));
        assert!(state.verify_session(&session, NOW));
        assert!(!state.verify_media(&session, NOW));
        assert!(!state.verify_session(&media, NOW));
    }

    #[test]
    fn a_non_empty_query_token_wins_over_the_header() {
        assert_eq!(presented_media_token(None, Some("header")), "header");
        assert_eq!(presented_media_token(Some(""), Some("header")), "header");
        assert_eq!(
            presented_media_token(Some("garbage"), Some("header")),
            "garbage"
        );
        assert_eq!(presented_media_token(None, None), "");
    }

    #[test]
    fn debug_output_names_no_credential() {
        let shown = format!("{:?}", AuthState::new("someone", "", "plaintext"));
        assert!(!shown.contains("plaintext") && !shown.contains("someone"));
    }
}
