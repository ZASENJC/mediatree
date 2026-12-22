//! Token signing and verification: `kind:expiry:nonce:hexsig`.
//!
//! Ported from `security.py:62-82` (`_sign_token` / `_verify_signed_token`) and
//! 05-data-compat.md section 2. Tokens issued by the Python image must keep
//! working after the cutover and vice versa (05 section 8.5), so every decision
//! below is fixed by `fixtures/golden/auth_gateway/auth_gateway.tokens.json`
//! rather than by taste. The five places where a natural Rust implementation
//! disagrees with Python, each with the golden row that catches it:
//!
//! | Trap | Golden row |
//! |---|---|
//! | `splitn(4, ':')` accepts a 5-part token | `media.five-parts` = false |
//! | `<=` for expiry | `media.expiry-equal-now` = true |
//! | re-signing the **literal** instead of the parsed integer | `media.expiry-plus-sign` = true, `media.expiry-underscore` = false |
//! | comparing hex case-insensitively | `media.sig-uppercase-hex` = false |
//! | not letting `int()` accept whitespace/underscores/Unicode digits | same two rows |
//!
//! Note the asymmetry in trap 3: Python parses the literal to an `int` and
//! re-signs `f"{kind}:{expiry}:{nonce}"` - the **canonical decimal** form. So
//! `+1704088800` verifies (its signature was computed over `1704088800`) while a
//! signature computed over the literal `+1704088800` does **not**. The comment
//! repeated across review notes ("re-sign with the original literal") is
//! backwards; the measurement is authoritative.

use base64::Engine as _;
use hmac::Mac;
use subtle::ConstantTimeEq;

use crate::internal::keyed_mac;
use crate::pyint::parse_int;

/// One token family. `kind` is the first field of the token and part of the
/// signed payload, so a session token is never accepted where a media token is
/// required (`session.rejected-as-media`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// `auth`, 7 days (`security.py:17`).
    Session,
    /// `media`, 6 hours (`security.py:16`).
    Media,
    /// `download`, 60 seconds and single use (DIFF-003, 03-contracts.md section 3).
    Download,
}

impl TokenKind {
    /// The literal that appears in the token and in the signed payload.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "auth",
            Self::Media => "media",
            Self::Download => "download",
        }
    }

    /// Default lifetime in seconds: 7 days / 6 hours / 60 seconds.
    #[must_use]
    pub fn ttl_seconds(self) -> i64 {
        match self {
            Self::Session => 7 * 24 * 60 * 60,
            Self::Media => 6 * 60 * 60,
            Self::Download => 60,
        }
    }
}

/// Signing material plus the DIFF-004 gate.
///
/// Two independent booleans, because they are genuinely independent in Python:
///
/// * `configured` is `settings.auth_configured`. DIFF-004 makes **signing and
///   verification both fail** when it is false. The Python hole this closes:
///   `_verify_media_token` (`security.py:76-77`) never looked at
///   `auth_configured`, so an uninitialised install fell back to the published
///   default secret and anybody could mint a media token.
/// * `secret` is `auth_secret()`, which already collapses to a constant when the
///   username and password are both empty (`auth.py:8-14`). It is passed in
///   rather than derived here so this crate stays free of config loading.
#[derive(Clone)]
pub struct TokenSigner {
    secret: Vec<u8>,
    configured: bool,
}

impl TokenSigner {
    /// Build a signer from `auth_secret()` output and `auth_configured`.
    #[must_use]
    pub fn new(secret: impl Into<Vec<u8>>, configured: bool) -> Self {
        Self {
            secret: secret.into(),
            configured,
        }
    }

    /// `auth_secret()` from `auth.py:8-14`: `f"{auth_user}:{hash or pass}"`, or
    /// the uninitialised fallback when both parts are empty.
    ///
    /// The fallback is the value in `MEDIATREE_MEDIA_TOKEN_SECRET`, else the
    /// published `mediatree-uninitialized-token-secret`. Reproduced exactly
    /// because it is part of the data format, but note that the resulting signer
    /// is useless on its own: `configured` decides whether it may be used
    /// (DIFF-004).
    #[must_use]
    pub fn secret_from(user: &str, password_material: &str, fallback: Option<&str>) -> String {
        let secret = format!("{user}:{password_material}");
        if secret == ":" {
            fallback
                .unwrap_or("mediatree-uninitialized-token-secret")
                .to_string()
        } else {
            secret
        }
    }

    /// Is the install initialised? Both operations return `None`/`false` when not.
    #[must_use]
    pub fn configured(&self) -> bool {
        self.configured
    }

    /// `_sign_token`: `kind:expiry:nonce:hex(hmac_sha256(secret, "kind:expiry:nonce"))`.
    ///
    /// Returns `None` when the install is not initialised (DIFF-004).
    #[must_use]
    pub fn sign(&self, kind: TokenKind, expiry: i64, nonce: &str) -> Option<String> {
        if !self.configured {
            return None;
        }
        Some(self.sign_unchecked(kind, expiry, nonce))
    }

    /// Signing without the DIFF-004 gate. Crate-private so no caller can bypass
    /// it by accident; [`TokenSigner::sign`] is the only public entry point.
    fn sign_unchecked(&self, kind: TokenKind, expiry: i64, nonce: &str) -> String {
        let payload = format!("{}:{expiry}:{nonce}", kind.as_str());
        let signature = self.signature(&payload);
        format!("{payload}:{signature}")
    }

    /// Lowercase hex HMAC-SHA256 of `payload`.
    fn signature(&self, payload: &str) -> String {
        let mut mac = keyed_mac(&self.secret);
        mac.update(payload.as_bytes());
        crate::pyhex::bytes_to_hex(&mac.finalize().into_bytes())
    }

    /// `_verify_signed_token`, in Python's exact order.
    ///
    /// Step order is observable, so it is preserved: splitting happens before the
    /// kind check (a 3-part token is rejected without ever comparing kinds),
    /// `int()` before the expiry check, and the nonce emptiness check is folded
    /// into the same `if` as the expiry (`security.py:79-80`).
    #[must_use]
    pub fn verify(&self, token: &str, kind: TokenKind) -> bool {
        if !self.configured {
            return false;
        }
        // 1 + 2: split on every colon and require exactly four parts. NOT
        // `splitn(4, ':')`, which would let `...:sig:extra` through.
        let parts: Vec<&str> = token.split(':').collect();
        if parts.len() != 4 {
            return false;
        }
        let (token_kind, expiry_raw, nonce, signature) = (parts[0], parts[1], parts[2], parts[3]);

        // 3: constant-time kind comparison. Python raises TypeError for a
        // non-ASCII operand, which aborts the request (a 500); a plain `false` is
        // both safer and what the caller wants. Golden row
        // `media.kind-non-ascii` only asserts "not accepted", so the difference
        // between 401 and 500 is registered in the lane file, not here.
        if !constant_time_eq(token_kind.as_bytes(), kind.as_str().as_bytes()) {
            return false;
        }

        // 4: `int(expiry_raw)` with CPython's grammar. A literal Rust rejects but
        // Python accepts would invalidate a live token, so this uses the parsed
        // grammar rather than `i64::from_str`.
        let Some(expiry) = parse_int(expiry_raw) else {
            return false;
        };

        // 5: strict `<`. `expiry == now` still passes (`media.expiry-equal-now`).
        if expiry < i128::from(kind_now()) {
            return false;
        }
        // 6: an empty nonce is rejected even when the signature matches.
        if nonce.is_empty() {
            return false;
        }

        // 7: re-sign over the PARSED integer (canonical decimal), then compare
        // the hex digests case-sensitively: uppercase is rejected.
        let expected = self.signature(&format!("{}:{expiry}:{nonce}", kind.as_str()));
        constant_time_eq(signature.as_bytes(), expected.as_bytes())
    }
}

impl std::fmt::Debug for TokenSigner {
    /// Never print the secret. `{:?}` on a signer otherwise ends up in a log line
    /// and 06 section 6.4 asks reviewers to check exactly this.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TokenSigner")
            .field("configured", &self.configured)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// `secrets.token_urlsafe(18)`: 24 base64url characters, never a `:`.
///
/// # Errors
///
/// When the operating system cannot supply entropy. Callers must refuse to sign: a
/// predictable nonce would make two tokens of the same second identical.
pub fn token_nonce() -> Result<String, getrandom::Error> {
    let mut bytes = [0; 18];
    getrandom::fill(&mut bytes)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// Current unix time in seconds, truncated like `int(time.time())`.
///
/// Injected in tests through [`verify_at`] so the golden clock (`B8_CLOCK`) can
/// be replayed; nothing here reads the system clock twice.
#[must_use]
pub fn now_unix() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        // A clock before 1970 makes every expiry look like the future. Reporting
        // "now" as 0 would silently accept expired tokens, so clamp to the
        // smallest value that fails closed only when the real time is negative.
        Err(_) => 0,
    }
}

fn kind_now() -> i64 {
    now_unix()
}

/// [`TokenSigner::verify`] against an injected clock.
///
/// Kept separate from the struct so production code has exactly one time source
/// (`now_unix`) and the tests can replay the golden timestamps without patching.
#[must_use]
pub fn verify_at(signer: &TokenSigner, token: &str, kind: TokenKind, now: i64) -> bool {
    if !signer.configured {
        return false;
    }
    let parts: Vec<&str> = token.split(':').collect();
    if parts.len() != 4 {
        return false;
    }
    let (token_kind, expiry_raw, nonce, signature) = (parts[0], parts[1], parts[2], parts[3]);
    if !constant_time_eq(token_kind.as_bytes(), kind.as_str().as_bytes()) {
        return false;
    }
    let Some(expiry) = parse_int(expiry_raw) else {
        return false;
    };
    if expiry < i128::from(now) || nonce.is_empty() {
        return false;
    }
    let expected = signer.signature(&format!("{}:{expiry}:{nonce}", kind.as_str()));
    constant_time_eq(signature.as_bytes(), expected.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLDEN_SECRET: &str = "b8admin:b8hash";
    const GOLDEN_NONCE: &str = "b8Nonce0-_abcdefghijklm";
    const GOLDEN_NOW: i64 = 1_704_067_200;

    fn golden_signer() -> TokenSigner {
        TokenSigner::new(GOLDEN_SECRET, true)
    }

    #[test]
    fn signs_the_exact_golden_session_token() {
        // `session_token` in fixtures/golden/auth_gateway/auth_gateway.tokens.json
        assert_eq!(
            golden_signer().sign(TokenKind::Session, 1_704_672_000, GOLDEN_NONCE),
            Some(
                "auth:1704672000:b8Nonce0-_abcdefghijklm:\
                 16be36f8b2ff14d2daa5ee743ac1602a871512a8964d6129f5f0ff9d182b032b"
                    .to_string()
            )
        );
        assert_eq!(
            golden_signer().sign(TokenKind::Media, 1_704_088_800, GOLDEN_NONCE),
            Some(
                "media:1704088800:b8Nonce0-_abcdefghijklm:\
                 cd1ba356da86063b97011531d95fdaae51131b5b5f9fa9b47315ce4b729252bd"
                    .to_string()
            )
        );
    }

    #[test]
    fn five_part_tokens_are_rejected() {
        // Split on every colon, not `splitn(4, ...)`.
        let token = format!(
            "media:1704088800:{GOLDEN_NONCE}:\
             cd1ba356da86063b97011531d95fdaae51131b5b5f9fa9b47315ce4b729252bd:extra"
        );
        assert!(!verify_at(
            &golden_signer(),
            &token,
            TokenKind::Media,
            GOLDEN_NOW
        ));
    }

    #[test]
    fn expiry_boundary_is_strictly_less_than() {
        let signer = golden_signer();
        // expiry == now passes.
        let token = signer
            .sign(TokenKind::Media, GOLDEN_NOW, GOLDEN_NONCE)
            .unwrap();
        assert!(verify_at(&signer, &token, TokenKind::Media, GOLDEN_NOW));
        // One second later it is past.
        assert!(!verify_at(
            &signer,
            &token,
            TokenKind::Media,
            GOLDEN_NOW + 1
        ));
    }

    #[test]
    fn non_canonical_literals_re_sign_from_the_parsed_integer() {
        let signer = golden_signer();
        // A token whose signature was computed over the canonical integer but
        // whose literal is `+1704088800` verifies - this is what Python does.
        let signature = signer.signature(&format!("media:1704088800:{GOLDEN_NONCE}"));
        let token = format!("media:+1704088800:{GOLDEN_NONCE}:{signature}");
        assert!(verify_at(&signer, &token, TokenKind::Media, GOLDEN_NOW));

        // A signature computed over the literal does NOT verify.
        let literal_signature = signer.signature(&format!("media:+1704088800:{GOLDEN_NONCE}"));
        let literal_token = format!("media:+1704088800:{GOLDEN_NONCE}:{literal_signature}");
        assert!(!verify_at(
            &signer,
            &literal_token,
            TokenKind::Media,
            GOLDEN_NOW
        ));

        // Underscores parse too, so the same rule applies.
        let underscored = format!("media:1_704_088_800:{GOLDEN_NONCE}:{signature}");
        assert!(verify_at(
            &signer,
            &underscored,
            TokenKind::Media,
            GOLDEN_NOW
        ));
    }

    #[test]
    fn uppercase_signature_is_rejected() {
        let signer = golden_signer();
        let token = signer
            .sign(TokenKind::Media, 1_704_088_800, GOLDEN_NONCE)
            .unwrap();
        let uppercase = token.to_uppercase();
        assert!(!verify_at(
            &signer,
            &uppercase,
            TokenKind::Media,
            GOLDEN_NOW
        ));
    }

    #[test]
    fn uninitialised_signs_and_verifies_nothing() {
        // DIFF-004: the whole point is that neither direction works.
        let signer = TokenSigner::new("mediatree-uninitialized-token-secret", false);
        assert_eq!(
            signer.sign(TokenKind::Media, 1_704_088_800, GOLDEN_NONCE),
            None
        );

        // Even a token signed with the published default secret is refused while
        // `auth_configured` is false.
        let published = TokenSigner::new("mediatree-uninitialized-token-secret", true);
        let forged = published
            .sign(TokenKind::Media, 1_704_088_800, GOLDEN_NONCE)
            .unwrap();
        assert!(!signer.verify(&forged, TokenKind::Media));
        assert!(!verify_at(&signer, &forged, TokenKind::Media, GOLDEN_NOW));
    }

    #[test]
    fn empty_nonce_is_rejected_even_with_a_valid_signature() {
        let signer = golden_signer();
        let signature = signer.signature("media:1704088800:");
        let token = format!("media:1704088800::{signature}");
        assert!(!verify_at(&signer, &token, TokenKind::Media, GOLDEN_NOW));
    }

    #[test]
    fn secret_falls_back_only_when_both_parts_are_empty() {
        assert_eq!(
            TokenSigner::secret_from("", "", None),
            "mediatree-uninitialized-token-secret"
        );
        assert_eq!(
            TokenSigner::secret_from("", "", Some("from-env")),
            "from-env"
        );
        // "only the username was written" is NOT the fallback: `auth.py:12` compares
        // the whole string against ":".
        assert_eq!(TokenSigner::secret_from("admin", "", None), "admin:");
    }

    #[test]
    fn debug_impl_does_not_leak_the_secret() {
        let rendered = format!("{:?}", golden_signer());
        assert!(!rendered.contains("b8admin"), "{rendered}");
        assert!(rendered.contains("redacted"));
    }

    #[test]
    fn a_nonce_is_18_random_bytes_as_base64url() {
        let nonce = token_nonce().unwrap();
        assert_eq!(nonce.len(), 24);
        assert!(nonce
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
        assert_ne!(nonce, token_nonce().unwrap());
    }
}
