//! Internal process tokens: `T(P, g) = hex(HMAC-SHA256(R, "P@g"))`.

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::pyhex::bytes_to_hex;

/// The per-boot root key the host shares with the gateway and storaged only.
#[derive(Clone, PartialEq, Eq)]
pub struct RootKey([u8; 32]);

impl RootKey {
    /// Wrap the raw key.
    #[must_use]
    pub fn new(key: [u8; 32]) -> Self {
        Self(key)
    }

    /// Parse the 64 hex digits of `MT_INTERNAL_ROOT`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.trim().as_bytes();
        if digits.len() != 64 {
            return None;
        }
        let mut key = [0; 32];
        for (byte, pair) in key.iter_mut().zip(digits.as_chunks::<2>().0) {
            let high = char::from(pair[0]).to_digit(16)?;
            let low = char::from(pair[1]).to_digit(16)?;
            *byte = u8::try_from(high << 4 | low).ok()?;
        }
        Some(Self(key))
    }

    /// The token of generation `generation` of `process`.
    #[must_use]
    pub fn token(&self, process: &str, generation: u64) -> String {
        let mut mac = keyed_mac(&self.0);
        mac.update(process_id(process, generation).as_bytes());
        bytes_to_hex(&mac.finalize().into_bytes())
    }
}

impl std::fmt::Debug for RootKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RootKey(<redacted>)")
    }
}

/// `P@g`, the value of `X-MT-Module`.
#[must_use]
pub fn process_id(process: &str, generation: u64) -> String {
    format!("{process}@{generation}")
}

/// HMAC-SHA256 with any key length, without a fallible constructor: keys longer than
/// one block are hashed first, which is what HMAC defines anyway.
#[must_use]
pub fn keyed_mac(key: &[u8]) -> Hmac<Sha256> {
    use hmac::digest::KeyInit;
    use sha2::Digest;
    let mut block = [0u8; 64];
    if key.len() > block.len() {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    <Hmac<Sha256> as KeyInit>::new(&block.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_hmac_of_process_at_generation_under_the_raw_key() {
        // python3: hmac.new(bytes(range(32)), b"catalog@3", "sha256").hexdigest()
        let hex: String = (0..32).map(|byte| format!("{byte:02x}")).collect();
        let root = RootKey::parse(&hex).unwrap();
        assert_eq!(root.token("catalog", 3), EXPECTED);
        assert_ne!(root.token("catalog", 4), EXPECTED);
        assert_ne!(root.token("scan", 3), EXPECTED);
    }

    #[test]
    fn a_malformed_root_is_refused_and_never_printed() {
        assert!(RootKey::parse("").is_none());
        assert!(RootKey::parse(&"g".repeat(64)).is_none());
        assert!(RootKey::parse(&"0".repeat(63)).is_none());
        let shown = format!("{:?}", RootKey::new([0xab; 32]));
        assert!(!shown.contains("ab"), "{shown}");
    }

    #[test]
    fn a_long_key_is_hashed_like_every_hmac_implementation() {
        // python3: hmac.new(b"k" * 100, b"m", "sha256").hexdigest()
        let mut mac = keyed_mac(&[b'k'; 100]);
        mac.update(b"m");
        assert_eq!(bytes_to_hex(&mac.finalize().into_bytes()), LONG);
    }

    const EXPECTED: &str = "7ba4a10f39ea265c06e8d619e7181c92bd825a4b18545aaa31255b6277f4ae23";
    const LONG: &str = "0482265a92ce176b0374f2192380b21e2d40126432c52f865cc0957053ae7a14";
}
