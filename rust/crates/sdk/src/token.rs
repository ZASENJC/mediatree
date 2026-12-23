//! The internal token (`MT_INTERNAL_TOKEN`, 03-contracts.md §3.1).
//!
//! The host generates 32 random bytes per start and hands them to the module and
//! to the gateway as hex. Every request the gateway or the host sends carries them
//! back in `X-MT-Internal-Token`; [`crate::middleware`] rejects anything else.
//!
//! # Why a newtype and not a `String`
//!
//! Two reasons the type is worth the ceremony:
//!
//! 1. **Constant-time comparison.** A token check is a secret comparison, so
//!    [`InternalToken::matches`] folds every byte into one accumulator rather than
//!    using `==` on strings, which could leak the length of the common prefix
//!    through timing. It is the only supported comparison; there is no `PartialEq`
//!    against `&str` that would make a careless `==` compile.
//! 2. **Redacted `Debug`.** Tokens end up in error messages and log lines when a
//!    handler is careless; 06-collaboration.md §6 item 4 asks reviewers to check
//!    that logs never leak secrets, so the `Debug` impl cannot leak one to begin
//!    with. [`InternalToken::expose`] is the deliberate, greppable escape hatch.
//!
//! The value is *not* stored in a process global: it lives in the module context
//! and in the router's state, both owned by the module, so a test can run two
//! modules with different tokens in one process (06 red line 4).

use std::fmt;

/// Number of random bytes the host generates per start (03 §3.1).
pub const TOKEN_BYTES: usize = 32;

/// Hex length of a well-formed token (`TOKEN_BYTES * 2`).
pub const TOKEN_HEX_LEN: usize = TOKEN_BYTES * 2;

/// Why a token string was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenError {
    /// The value was empty. An empty token would authenticate every request that
    /// forgot the header, so it is a hard error rather than "no token configured".
    Empty,
    /// Not exactly [`TOKEN_HEX_LEN`] hex characters.
    BadLength {
        /// Length that was supplied.
        length: usize,
    },
    /// The right length but not lower-case hex (or upper-case hex, which is
    /// accepted and normalised).
    NotHex {
        /// Byte offset of the first offending character.
        offset: usize,
    },
}

impl fmt::Display for TokenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenError::Empty => formatter.write_str(
                "MT_INTERNAL_TOKEN is empty; a module refuses to start without an internal token (03 section 3.1)",
            ),
            TokenError::BadLength { length } => write!(
                formatter,
                "MT_INTERNAL_TOKEN must be {TOKEN_HEX_LEN} hex characters ({TOKEN_BYTES} bytes), found {length}"
            ),
            TokenError::NotHex { offset } => write!(
                formatter,
                "MT_INTERNAL_TOKEN has a non-hex character at offset {offset}"
            ),
        }
    }
}

impl std::error::Error for TokenError {}

/// The `X-MT-Internal-Token` value, stored lower-case hex.
///
/// Constructed from the environment by [`crate::ModuleContext::from_env`], or
/// directly by a test that wants two modules in one process.
#[derive(Clone, PartialEq, Eq)]
pub struct InternalToken(String);

impl InternalToken {
    /// Validates a token as supplied in the environment.
    ///
    /// # Errors
    ///
    /// [`TokenError`] when the value is empty, the wrong length or not hex.
    pub fn parse(value: &str) -> Result<Self, TokenError> {
        let value = value.trim();
        if value.is_empty() {
            return Err(TokenError::Empty);
        }
        if value.len() != TOKEN_HEX_LEN {
            return Err(TokenError::BadLength {
                length: value.len(),
            });
        }
        let mut normalised = String::with_capacity(TOKEN_HEX_LEN);
        for (offset, character) in value.char_indices() {
            let lower = character.to_ascii_lowercase();
            if !lower.is_ascii_hexdigit() {
                return Err(TokenError::NotHex { offset });
            }
            normalised.push(lower);
        }
        Ok(InternalToken(normalised))
    }

    /// Builds a token from raw bytes (what the host does after generating 32
    /// random bytes). Hex-encoded and lower-cased, matching the wire format.
    #[must_use]
    pub fn from_bytes(bytes: &[u8; TOKEN_BYTES]) -> Self {
        let mut text = String::with_capacity(TOKEN_HEX_LEN);
        for byte in bytes {
            // Lower-case hex by hand: `format!` per byte would allocate 32 times.
            text.push(HEX[(byte >> 4) as usize] as char);
            text.push(HEX[(byte & 0x0f) as usize] as char);
        }
        InternalToken(text)
    }

    /// The wire value. Deliberately explicit: every call site that reads the
    /// secret is greppable, which is what keeps it out of logs by accident.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether a header value carries this token.
    ///
    /// Compares in constant time: the loop length depends on the token length
    /// only, and every byte is visited.
    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        let candidate = candidate.trim();
        if candidate.len() != self.0.len() {
            // Length is not secret (03 §3.1 fixes it at 64 hex characters), so an
            // early return here leaks nothing a reader of the spec does not know.
            return false;
        }
        let mut difference: u8 = 0;
        for (expected, actual) in self.0.as_bytes().iter().zip(candidate.as_bytes()) {
            let actual = actual.to_ascii_lowercase();
            difference |= expected ^ actual;
        }
        difference == 0
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

impl fmt::Debug for InternalToken {
    /// Never prints the secret. Include `expose()` only where a reviewer has
    /// explicitly agreed that the value belongs in the log.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InternalToken")
            .field("value", &"<redacted>")
            .finish()
    }
}

impl fmt::Display for InternalToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<redacted>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn parses_the_documented_shape() {
        let token = InternalToken::parse(TOKEN).expect("64 hex characters are valid");
        assert_eq!(token.expose(), TOKEN);
    }

    #[test]
    fn normalises_upper_case() {
        let upper = TOKEN.to_ascii_uppercase();
        let token = InternalToken::parse(&upper).expect("upper-case hex is accepted");
        assert_eq!(token.expose(), TOKEN, "stored lower-case on purpose");
        assert!(token.matches(&upper), "a mixed-case header still matches");
    }

    #[test]
    fn rejects_empty_short_and_non_hex() {
        assert_eq!(InternalToken::parse(""), Err(TokenError::Empty));
        assert_eq!(InternalToken::parse("   "), Err(TokenError::Empty));
        assert_eq!(
            InternalToken::parse("abcd"),
            Err(TokenError::BadLength { length: 4 })
        );
        // 64 characters, but `z` at offset 3.
        let with_z = format!("abc{}", "z".repeat(61));
        assert_eq!(
            InternalToken::parse(&with_z),
            Err(TokenError::NotHex { offset: 3 })
        );
    }

    #[test]
    fn comparison_is_exact() {
        let token = InternalToken::parse(TOKEN).expect("valid");
        assert!(token.matches(TOKEN));
        assert!(
            token.matches(&format!("  {TOKEN}  ")),
            "header padding is trimmed"
        );
        // One byte different, same length.
        let mut wrong = TOKEN.to_string();
        wrong.replace_range(63..64, "0");
        assert!(!token.matches(&wrong));
        // Right prefix, wrong length: must not match.
        assert!(!token.matches(&TOKEN[..63]));
        assert!(!token.matches(&format!("{TOKEN}0")));
        assert!(!token.matches(""));
    }

    #[test]
    fn debug_and_display_never_leak_the_secret() {
        let token = InternalToken::parse(TOKEN).expect("valid");
        let debug = format!("{token:?}");
        let display = format!("{token}");
        assert!(!debug.contains(TOKEN), "Debug leaked the token: {debug}");
        assert!(
            !display.contains(TOKEN),
            "Display leaked the token: {display}"
        );
        assert!(debug.contains("redacted"));
    }

    #[test]
    fn round_trips_raw_bytes() {
        let mut bytes = [0u8; TOKEN_BYTES];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = index as u8;
        }
        let token = InternalToken::from_bytes(&bytes);
        assert_eq!(token.expose().len(), TOKEN_HEX_LEN);
        assert_eq!(
            token.expose(),
            InternalToken::parse(token.expose())
                .expect("valid")
                .expose()
        );
        assert_eq!(&token.expose()[..4], "0001");
        assert_eq!(&token.expose()[TOKEN_HEX_LEN - 2..], "1f");
    }
}
