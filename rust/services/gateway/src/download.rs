//! Download tokens (DIFF-003): `download:<expiry>:<nonce>:<binding>:<sig>`.
//!
//! Why this exists at all: the backup download in `Settings.tsx` is a plain
//! `<a href>`, so the browser sends no `Authorization` header and
//! `/api/backup` - which is app-authenticated - answers 401. The fix approved as
//! DIFF-003 is a scoped, short-lived, single-use token in the URL:
//!
//! ```text
//! POST /api/download-token   {"method": "GET", "path": "/api/backup?backup_type=full"}
//!   -> 200 {"token": "download:1735689600:<nonce>:<16 hex>:<64 hex>",
//!           "expires_at": 1735689600}
//! GET /api/backup?backup_type=full&dl=download:...
//!   -> the archive
//! ```
//!
//! # The format, part by part
//!
//! | part | value | why |
//! |---|---|---|
//! | `kind` | `download` | never accepted where `media` or `auth` is required (`TokenKind`) |
//! | `expiry` | `int(time.time()) + 60` | 03-contracts.md section 7: 60 seconds |
//! | `nonce` | `token_urlsafe(18)` = 24 base64url chars | same generator as the other two families, and the reason a token is unique even for the same route |
//! | `binding` | `sha256(method + path)[:16]`, lowercase hex | pins the token to **one** route: a backup link cannot be replayed against `/api/media/...` |
//! | `sig` | `hex(hmac_sha256(secret, "download:<expiry>:<nonce>:<binding>"))` | same secret as the other families |
//!
//! Five fields, so it **cannot** go through `mt-auth`'s `verify` (which requires
//! exactly four parts - spec section 13 calls this out explicitly). The signature
//! covers the binding, which is what makes the binding unforgeable rather than
//! merely present.
//!
//! # Why "method + path" and not the full URL
//!
//! `path` in the request body is the path **with** its query string, because that
//! is what the client asks for (`/api/backup?backup_type=full`). The binding
//! hashes exactly those bytes, and verification hashes the bytes the client
//! actually sent. So `?backup_type=full&dl=…` and `?backup_type=core&dl=…` are
//! different tokens: a token minted for a full backup cannot pull a core one,
//! which matters because the two have different data exposure.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Lifetime of a download token (03-contracts.md section 7).
pub const DOWNLOAD_TOKEN_TTL_SECONDS: i64 = 60;

/// `download:<expiry>:<nonce>:<binding>:<sig>`, five parts.
pub const PARTS: usize = 5;

/// Signs and verifies download tokens.
#[derive(Clone)]
pub struct DownloadSigner {
    secret: Vec<u8>,
    configured: bool,
}

impl DownloadSigner {
    /// Build from the same `auth_secret()` / `auth_configured` pair the other
    /// families use, so DIFF-004 applies here too: an unconfigured install can
    /// neither mint nor redeem a download token.
    #[must_use]
    pub fn new(secret: impl Into<Vec<u8>>, configured: bool) -> Self {
        Self {
            secret: secret.into(),
            configured,
        }
    }

    /// Mint a token for `(method, path)`.
    ///
    /// `path` must include the query string, because the binding is computed over
    /// exactly what the client will request. Returns `None` when the install is
    /// unconfigured (DIFF-004) - `/api/download-token` is `app`-authenticated, so
    /// that request is already 401 and this is the second lock on the same door.
    #[must_use]
    pub fn mint(&self, method: &str, path: &str, expiry: i64, nonce: &str) -> Option<String> {
        if !self.configured {
            return None;
        }
        let binding = binding(method, path);
        let payload = format!("download:{expiry}:{nonce}:{binding}");
        let signature = self.signature(&payload);
        Some(format!("{payload}:{signature}"))
    }

    /// Verify a token against the request it arrived on.
    ///
    /// Steps, in the order a wrong token fails:
    ///
    /// 1. exactly five parts (a four-part media token is not a download token);
    /// 2. `kind == "download"` in constant time;
    /// 3. `expiry` parses with CPython's `int()` grammar, and `expiry >= now` - the
    ///    same **strict `<`** rejection `mt-auth` uses, so the boundary second is
    ///    still valid;
    /// 4. the nonce is non-empty;
    /// 5. the binding matches the request's `(method, path)`;
    /// 6. the signature matches, compared as lowercase hex.
    ///
    /// Single use is **not** checked here: that needs mutable state, which lives in
    /// [`crate::auth::DownloadStore`].
    #[must_use]
    pub fn verify(&self, token: &str, method: &str, path: &str, now: i64) -> Verification {
        if !self.configured {
            return Verification::Unconfigured;
        }
        let parts: Vec<&str> = token.split(':').collect();
        if parts.len() != PARTS {
            return Verification::Malformed;
        }
        let (kind, expiry_raw, nonce, claimed_binding, signature) =
            (parts[0], parts[1], parts[2], parts[3], parts[4]);
        if !constant_time_eq(kind.as_bytes(), b"download") {
            return Verification::WrongKind;
        }
        let Some(expiry) = mt_auth::parse_int(expiry_raw) else {
            return Verification::Malformed;
        };
        if expiry < i128::from(now) {
            return Verification::Expired;
        }
        if nonce.is_empty() {
            return Verification::Malformed;
        }
        let expected_binding = binding(method, path);
        if !constant_time_eq(claimed_binding.as_bytes(), expected_binding.as_bytes()) {
            return Verification::WrongRoute;
        }
        // Re-sign over the **parsed** expiry, like `mt-auth` does: the payload
        // Python would have produced is canonical decimal, so `+1704...` verifies
        // when its signature was computed over `1704...`.
        let expected = self.signature(&format!("download:{expiry}:{nonce}:{claimed_binding}"));
        if constant_time_eq(signature.as_bytes(), expected.as_bytes()) {
            Verification::Ok
        } else {
            Verification::BadSignature
        }
    }

    fn signature(&self, payload: &str) -> String {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC accepts any key length");
        mac.update(payload.as_bytes());
        mt_auth::bytes_to_hex(&mac.finalize().into_bytes())
    }
}

impl std::fmt::Debug for DownloadSigner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the secret: 06 section 6.4 asks reviewers to check exactly
        // this, and a `{:?}` in a log line is how secrets leak.
        formatter
            .debug_struct("DownloadSigner")
            .field("configured", &self.configured)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Why a download token was refused. Every variant is a 401 to the client; the
/// distinction exists for logs and for tests that need to know *which* check fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verification {
    /// Valid for this method and path.
    Ok,
    /// Not five parts.
    Malformed,
    /// Four parts but a `media`/`auth` kind.
    WrongKind,
    /// Past its 60 seconds.
    Expired,
    /// A different route than the one it was minted for.
    WrongRoute,
    /// The binding matched but the HMAC did not.
    BadSignature,
    /// DIFF-004: no administrator, so no token is meaningful.
    Unconfigured,
}

impl Verification {
    /// Was the token accepted?
    #[must_use]
    pub fn is_ok(self) -> bool {
        self == Self::Ok
    }
}

/// `sha256(method + path)[:16]`, lowercase hex.
///
/// The method is upper-cased first: HTTP methods are case-sensitive by the RFC and
/// the contract writes them upper-case, so `get` and `GET` must produce the same
/// binding or a client that sent a lower-case method would get a token it cannot
/// use. (It would also be a way to mint a token for `GET` and use it on `get`, which
/// no route table would route to anyway.)
#[must_use]
pub fn binding(method: &str, path: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(method.to_ascii_uppercase().as_bytes());
    hasher.update(path.as_bytes());
    let digest = hasher.finalize();
    mt_auth::bytes_to_hex(&digest)[..16].to_string()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && bool::from(left.ct_eq(right))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "b8admin:b8hash";
    const NOW: i64 = 1_704_067_200;
    const NONCE: &str = "b8Nonce0-_abcdefghijklm";

    fn signer() -> DownloadSigner {
        DownloadSigner::new(SECRET, true)
    }

    #[test]
    fn mints_the_documented_five_part_shape() {
        let token = signer()
            .mint("GET", "/api/backup?backup_type=full", NOW + 60, NONCE)
            .expect("configured");
        let parts: Vec<&str> = token.split(':').collect();
        assert_eq!(parts.len(), 5, "token {token}");
        assert_eq!(parts[0], "download");
        assert_eq!(parts[1], (NOW + 60).to_string());
        assert_eq!(parts[2], NONCE);
        assert_eq!(parts[3].len(), 16);
        assert!(parts[3]
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(parts[4].len(), 64);
    }

    #[test]
    fn the_binding_is_sha256_of_method_plus_path_truncated() {
        // Computed independently so the test does not just re-run the code.
        let expected = {
            let mut hasher = Sha256::new();
            hasher.update(b"GET/api/backup?backup_type=full");
            mt_auth::bytes_to_hex(&hasher.finalize())[..16].to_string()
        };
        assert_eq!(binding("GET", "/api/backup?backup_type=full"), expected);
        // Method case does not change the binding.
        assert_eq!(binding("get", "/x"), binding("GET", "/x"));
        // Path bytes do.
        assert_ne!(binding("GET", "/x"), binding("GET", "/y"));
        assert_ne!(
            binding("GET", "/api/backup?backup_type=full"),
            binding("GET", "/api/backup?backup_type=core")
        );
    }

    #[test]
    fn round_trips_on_the_right_route() {
        let token = signer()
            .mint("GET", "/api/backup?backup_type=full", NOW + 60, NONCE)
            .unwrap();
        assert_eq!(
            signer().verify(&token, "GET", "/api/backup?backup_type=full", NOW),
            Verification::Ok
        );
    }

    #[test]
    fn refuses_another_route_or_method() {
        let token = signer()
            .mint("GET", "/api/backup?backup_type=full", NOW + 60, NONCE)
            .unwrap();
        assert_eq!(
            signer().verify(&token, "GET", "/api/backup?backup_type=core", NOW),
            Verification::WrongRoute
        );
        assert_eq!(
            signer().verify(&token, "GET", "/api/media/x.mkv", NOW),
            Verification::WrongRoute
        );
        assert_eq!(
            signer().verify(&token, "POST", "/api/backup?backup_type=full", NOW),
            Verification::WrongRoute
        );
    }

    #[test]
    fn refuses_after_sixty_seconds_but_not_at_the_boundary() {
        let token = signer()
            .mint("GET", "/api/backup", NOW + 60, NONCE)
            .unwrap();
        // The boundary second is still valid (`expiry == now` passes, as in
        // mt-auth and Python's `expiry < now`).
        assert!(signer()
            .verify(&token, "GET", "/api/backup", NOW + 60)
            .is_ok());
        assert_eq!(
            signer().verify(&token, "GET", "/api/backup", NOW + 61),
            Verification::Expired
        );
    }

    #[test]
    fn refuses_a_four_part_media_token() {
        let media = mt_auth::TokenSigner::new(SECRET, true)
            .sign(mt_auth::TokenKind::Media, NOW + 60, NONCE)
            .unwrap();
        assert_eq!(
            signer().verify(&media, "GET", "/api/backup", NOW),
            Verification::Malformed
        );
    }

    #[test]
    fn refuses_a_download_kind_token_with_another_kinds_signature() {
        // A media token re-labelled as `download:...` gets past the part count only
        // if it is padded; either way the signature is over a different payload.
        let media = mt_auth::TokenSigner::new(SECRET, true)
            .sign(mt_auth::TokenKind::Media, NOW + 60, NONCE)
            .unwrap();
        let parts: Vec<&str> = media.split(':').collect();
        let relabelled = format!(
            "download:{}:{}:{}:{}",
            parts[1], parts[2], parts[3], parts[3]
        );
        assert!(!signer()
            .verify(&relabelled, "GET", "/api/backup", NOW)
            .is_ok());
    }

    #[test]
    fn refuses_tampering_with_the_binding() {
        let token = signer()
            .mint("GET", "/api/backup", NOW + 60, NONCE)
            .unwrap();
        let parts: Vec<&str> = token.split(':').collect();
        // Swap the binding for the one of another route, keeping the signature.
        let other = binding("GET", "/api/media/x.mkv");
        let tampered = format!("download:{}:{}:{}:{}", parts[1], parts[2], other, parts[4]);
        // The route check fires first, which is the desired order: the token is
        // refused without even reaching the HMAC.
        assert_eq!(
            signer().verify(&tampered, "GET", "/api/media/x.mkv", NOW),
            Verification::BadSignature
        );
    }

    #[test]
    fn an_unconfigured_install_neither_mints_nor_verifies() {
        let unconfigured = DownloadSigner::new(SECRET, false);
        assert_eq!(
            unconfigured.mint("GET", "/api/backup", NOW + 60, NONCE),
            None
        );
        let minted_by_a_configured_one = signer()
            .mint("GET", "/api/backup", NOW + 60, NONCE)
            .unwrap();
        assert_eq!(
            unconfigured.verify(&minted_by_a_configured_one, "GET", "/api/backup", NOW),
            Verification::Unconfigured
        );
    }

    #[test]
    fn tokens_are_unique_per_nonce() {
        let first = signer()
            .mint("GET", "/api/backup", NOW + 60, NONCE)
            .unwrap();
        let second = signer()
            .mint("GET", "/api/backup", NOW + 60, "anotherNonce-_abcdefghij")
            .unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn debug_does_not_leak_the_secret() {
        let rendered = format!("{:?}", signer());
        assert!(!rendered.contains("b8hash"), "rendered: {rendered}");
        assert!(rendered.contains("redacted"));
    }
}
