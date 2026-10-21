//! Password storage: `pbkdf2:<salt16B hex>:<key32B hex>`, sha256 x 100000.
//!
//! Ported from `database.py:728-760` (`_hash_password` / `_verify_password`) and
//! `auth.py:13-35`. 05-data-compat.md section 2 fixes the storage format, so the
//! strings this module writes must be readable by the Python image and vice
//! versa: an existing `config.json` carries a `pbkdf2:...` hash that Rust has to
//! verify without asking the user to log in again, and a hash Rust writes must
//! be accepted if the user rolls back to the Python image.
//!
//! Three behaviours here are load-bearing and look like bugs:
//!
//! 1. **An empty stored hash accepts any password.** `database.py:744-745`
//!    returns `(True, None)` before looking at the password. The guard lives
//!    upstream (`auth_configured`); [`verify_password`] reproduces the primitive
//!    and documents the dependency instead of "fixing" it, because callers that
//!    already check `auth_configured` depend on the value being `true`.
//! 2. **A `pbkdf2:` prefix that does not split into exactly three parts falls
//!    through to the legacy comparison** instead of returning early. So
//!    `pbkdf2:abc` is compared against `sha256(password)` and always fails; it is
//!    not a 500 and not a different error.
//! 3. **Legacy hashes are compared as lowercase hex**, so an uppercase sha256
//!    digest never matches and never upgrades (golden
//!    `auth_gateway.passwords.json` labels this "legacy sha256 wrong").
//!
//! PBKDF2-HMAC-SHA256 is implemented here rather than pulled from a crate
//! because the project's dependency set is fixed by ADR-004 and `rust/deny.toml`
//! allows only a reviewed set. It is ~60 lines, has published test vectors, and
//! keeps the iteration count visible at the call site.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::pyhex::{bytes_fromhex, bytes_to_hex};

/// Iterations, from `database.py:731`. Not configurable: changing it changes the
/// storage format.
pub const PBKDF2_ITERATIONS: u32 = 100_000;
/// Salt length in bytes (`os.urandom(16)`).
pub const SALT_BYTES: usize = 16;
/// Derived key length in bytes (`pbkdf2_hmac` default digest size).
pub const KEY_BYTES: usize = 32;
/// Prefix that marks a PBKDF2 hash.
const PBKDF2_PREFIX: &str = "pbkdf2:";

type HmacSha256 = Hmac<Sha256>;

/// Where a fresh salt comes from.
///
/// Injected so the golden tests can use the fixed `b8*16` salt that
/// `auth_gateway.passwords.json` was generated with, and so production code has
/// one obvious place that touches the OS entropy source.
pub trait SaltSource {
    /// A fresh 16-byte salt.
    fn salt(&mut self) -> [u8; SALT_BYTES];
}

/// Salt from the operating system's CSPRNG (`os.urandom(16)`).
#[derive(Debug, Clone, Copy, Default)]
pub struct OsSalt;

impl SaltSource for OsSalt {
    fn salt(&mut self) -> [u8; SALT_BYTES] {
        let mut salt = [0u8; SALT_BYTES];
        // `getrandom` is the same source `os.urandom` uses. A failure here is an
        // unusable machine, not a recoverable condition, and silently falling
        // back to a fixed salt would turn every hash into a rainbow-table entry.
        getrandom::fill(&mut salt).expect("operating system entropy source is unavailable");
        salt
    }
}

/// A salt source that always returns the same bytes. Tests only.
#[derive(Debug, Clone, Copy)]
pub struct FixedSalt(pub [u8; SALT_BYTES]);

impl SaltSource for FixedSalt {
    fn salt(&mut self) -> [u8; SALT_BYTES] {
        self.0
    }
}

/// `hashlib.pbkdf2_hmac('sha256', password, salt, iterations)` truncated to the
/// digest size.
///
/// Only one PBKDF2 block is ever needed (`KEY_BYTES == 32 == SHA-256 output`), so
/// the outer loop of the standard collapses to `F(P, S, c, 1)`.
#[must_use]
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; KEY_BYTES] {
    debug_assert!(iterations >= 1);
    let mut mac = HmacSha256::new_from_slice(password).expect("HMAC accepts keys of any length");
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut block: [u8; KEY_BYTES] = mac.finalize().into_bytes().into();

    let mut accumulator = block;
    for _ in 1..iterations {
        let mut mac =
            HmacSha256::new_from_slice(password).expect("HMAC accepts keys of any length");
        mac.update(&block);
        block = mac.finalize().into_bytes().into();
        for (acc, byte) in accumulator.iter_mut().zip(block.iter()) {
            *acc ^= byte;
        }
    }
    accumulator
}

/// `_hash_password(password)` with an injected salt.
#[must_use]
pub fn hash_password_with(password: &str, salt: &[u8; SALT_BYTES]) -> String {
    let key = pbkdf2_hmac_sha256(password.as_bytes(), salt, PBKDF2_ITERATIONS);
    format!(
        "{PBKDF2_PREFIX}{}:{}",
        bytes_to_hex(salt),
        bytes_to_hex(&key)
    )
}

/// `_hash_password(password)` with an OS-random salt (`os.urandom(16)`).
#[must_use]
pub fn hash_password(password: &str) -> String {
    hash_password_with(password, &OsSalt.salt())
}

/// `hashlib.sha256(password.encode()).hexdigest()`, the pre-PBKDF2 format.
#[must_use]
pub fn legacy_sha256(password: &str) -> String {
    bytes_to_hex(&Sha256::digest(password.as_bytes()))
}

/// Outcome of [`verify_password`], mirroring Python's
/// `tuple[bool, str | None]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordCheck {
    /// Whether the password matched.
    pub valid: bool,
    /// A freshly hashed replacement, present only when a legacy hash verified and
    /// the caller must persist it (`auth.py:21-27`).
    pub upgraded: Option<String>,
}

impl PasswordCheck {
    fn rejected() -> Self {
        Self {
            valid: false,
            upgraded: None,
        }
    }
}

/// `_verify_password(password, stored_hash)` with an OS-random salt for the
/// upgrade path.
#[must_use]
pub fn verify_password(password: &str, stored_hash: &str) -> PasswordCheck {
    verify_password_with_salt(password, stored_hash, &mut OsSalt)
}

/// `_verify_password` with an injected salt source, for reproducible tests.
///
/// The control flow deliberately mirrors `database.py:736-760` line by line,
/// including the fall-through at step 2's `len(parts) == 3` check.
#[must_use]
pub fn verify_password_with_salt(
    password: &str,
    stored_hash: &str,
    salt_source: &mut dyn SaltSource,
) -> PasswordCheck {
    // 1. `if not stored_hash: return (True, None)` - any password matches an
    //    account with no hash at all. The caller must have already established
    //    that an administrator is configured (DIFF-004), exactly as Python's
    //    `verify_auth_credentials` does at `auth.py:15-16`.
    if stored_hash.is_empty() {
        return PasswordCheck {
            valid: true,
            upgraded: None,
        };
    }

    // 2. PBKDF2 branch. A malformed hash does NOT return here; Python falls
    //    through to the legacy comparison below.
    if let Some(rest) = stored_hash.strip_prefix(PBKDF2_PREFIX) {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() == 2 {
            let salt = bytes_fromhex(parts[0]);
            let key = bytes_fromhex(parts[1]);
            if let (Some(salt), Some(key)) = (salt, key) {
                let derived = pbkdf2_hmac_sha256(password.as_bytes(), &salt, PBKDF2_ITERATIONS);
                // `database.py:754` uses `==`; behaviour is identical for every
                // input, and a constant-time compare removes the timing signal
                // without changing a single result.
                let matches = derived.len() == key.len() && bool::from(derived.ct_eq(&key));
                return PasswordCheck {
                    valid: matches,
                    upgraded: None,
                };
            }
            return PasswordCheck::rejected();
        }
        // Fall through, exactly like Python.
    }

    // 3. Legacy sha256, lowercase hex, no upgrade on mismatch.
    if legacy_sha256(password) == stored_hash {
        let salt = salt_source.salt();
        return PasswordCheck {
            valid: true,
            upgraded: Some(hash_password_with(password, &salt)),
        };
    }
    PasswordCheck::rejected()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Published PBKDF2-HMAC-SHA256 vectors (RFC 7914 / the classic
    /// `password`/`salt` pair used by every PBKDF2 test suite). Iteration counts
    /// below the production value keep the test cheap; they exercise the same
    /// loop.
    #[test]
    fn pbkdf2_matches_published_vectors() {
        assert_eq!(
            bytes_to_hex(&pbkdf2_hmac_sha256(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            bytes_to_hex(&pbkdf2_hmac_sha256(b"password", b"salt", 2)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        assert_eq!(
            bytes_to_hex(&pbkdf2_hmac_sha256(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
        // Empty salt and empty password are both legal in CPython. Measured with
        // `hashlib.pbkdf2_hmac('sha256', b'', b'', 1).hex()`.
        assert_eq!(
            bytes_to_hex(&pbkdf2_hmac_sha256(b"", b"", 1)),
            "f7ce0b653d2d72a4108cf5abe912ffdd777616dbbb27a70e8204f3ae2d0f6fad"
        );
        assert_eq!(
            bytes_to_hex(&pbkdf2_hmac_sha256(b"", b"", 2)),
            "97398411d6aea43a77acef92226ab8278d4db0668bd1d7a76a725f7680ac45c5"
        );
    }

    /// A function, not a `const`: taking `&mut` of a `const` creates a fresh
    /// temporary each time, so every call would use a *different* salt source and the
    /// upgrade assertions would compare against the wrong value.
    fn fixed() -> FixedSalt {
        FixedSalt([0xb8; SALT_BYTES])
    }

    #[test]
    fn hash_layout_is_pbkdf2_salt_key() {
        let hash = hash_password_with("B8MatrixPass1", &[0xb8; SALT_BYTES]);
        assert_eq!(
            hash,
            "pbkdf2:b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8:\
             d412f0d61bcdaf0eac99dc3d050b879f69c8b175ba5ab2c798007ff40485b19c"
        );
        let parts: Vec<&str> = hash.split(':').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[1].len(), SALT_BYTES * 2);
        assert_eq!(parts[2].len(), KEY_BYTES * 2);
    }

    #[test]
    fn verifies_a_python_generated_hash() {
        // Value produced by
        //   hashlib.pbkdf2_hmac('sha256', b'B8MatrixPass1', bytes.fromhex('b8'*16), 100000)
        let stored = "pbkdf2:b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8b8:\
                      d412f0d61bcdaf0eac99dc3d050b879f69c8b175ba5ab2c798007ff40485b19c";
        assert!(verify_password("B8MatrixPass1", stored).valid);
        assert!(!verify_password("B8MatrixPass9", stored).valid);
        // Empty password never matches a real hash, even though the hash of the
        // empty password is well defined.
        assert!(!verify_password("", stored).valid);
    }

    #[test]
    fn empty_stored_hash_accepts_anything() {
        // `database.py:744-745`. Pinned because "fixing" it would change the
        // first-run flow: `auth_configured` is the guard, not this function.
        let check = verify_password("anything", "");
        assert!(check.valid);
        assert_eq!(check.upgraded, None);
    }

    #[test]
    fn legacy_sha256_upgrades_on_success_only() {
        let legacy = legacy_sha256("legacypass");
        assert_eq!(
            legacy,
            "5f5ed10fd0b1d8c2d425c0739cebefd7114191f8791b7b0aec77b9205a89501b"
        );

        let check = verify_password_with_salt("legacypass", &legacy, &mut fixed());
        assert!(check.valid);
        let upgraded = check.upgraded.expect("legacy success yields an upgrade");
        assert!(upgraded.starts_with("pbkdf2:"));
        assert_eq!(
            upgraded,
            hash_password_with("legacypass", &[0xb8; SALT_BYTES])
        );

        let wrong = verify_password_with_salt("wrong", &legacy, &mut fixed());
        assert!(!wrong.valid);
        assert_eq!(wrong.upgraded, None);
    }

    #[test]
    fn uppercase_legacy_sha256_never_matches() {
        // `hexdigest()` is lowercase, so an uppercase stored hash is simply a
        // different string. This is the "legacy sha256 wrong" golden row.
        let upper = legacy_sha256("legacypass").to_uppercase();
        let check = verify_password_with_salt("legacypass", &upper, &mut fixed());
        assert!(!check.valid);
        assert_eq!(check.upgraded, None);
    }

    #[test]
    fn malformed_pbkdf2_hashes_are_rejected_not_panicked() {
        for stored in [
            "pbkdf2:deadbeef",       // two parts -> falls through to legacy
            "pbkdf2::",              // empty salt and key
            "pbkdf2:zz:zz",          // not hex
            "pbkdf2:b8b8:b8b8:b8b8", // four parts -> falls through
            "pbkdf2:b8:b8",          // short key, no crash
            "PBKDF2:b8b8:b8b8",      // prefix is case sensitive
        ] {
            let check = verify_password_with_salt("anything", stored, &mut fixed());
            assert!(!check.valid, "{stored:?} must not verify");
            assert_eq!(check.upgraded, None, "{stored:?} must not upgrade");
        }
    }

    #[test]
    fn hash_is_salted_so_equal_passwords_differ() {
        let first = hash_password("same-password");
        let second = hash_password("same-password");
        assert_ne!(first, second);
        assert!(verify_password("same-password", &first).valid);
        assert!(verify_password("same-password", &second).valid);
    }
}
