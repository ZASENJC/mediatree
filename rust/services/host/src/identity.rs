//! Per-process internal tokens derived from one in-memory root key (CCR-009 §1).

use std::sync::Arc;

use ring::hmac;

/// The generation the host itself uses in `source` and in its own token.
pub const HOST_GENERATION: u64 = 1;

/// The root key `R`. Regenerated on every start and never written anywhere.
#[derive(Clone)]
pub struct RootKey {
    key: hmac::Key,
    hex: Arc<str>,
}

impl RootKey {
    /// Reads 32 bytes from the OS.
    ///
    /// # Errors
    ///
    /// The OS random source failing; the host must not start with a guessable key.
    pub fn generate() -> Result<Self, String> {
        let mut bytes = [0u8; 32];
        mt_auth::getrandom::fill(&mut bytes)
            .map_err(|error| format!("无法从系统读取随机数：{error}"))?;
        Ok(Self::from_bytes(bytes))
    }

    /// Builds a key from known bytes (tests).
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, &bytes),
            hex: hex(&bytes).into(),
        }
    }

    /// `MT_INTERNAL_ROOT`, handed to `storaged` and `gateway` only.
    #[must_use]
    pub fn to_hex(&self) -> &str {
        &self.hex
    }

    /// `T(module, generation)`.
    #[must_use]
    pub fn token(&self, module: &str, generation: u64) -> String {
        hex(hmac::sign(&self.key, identity(module, generation).as_bytes()).as_ref())
    }

    /// Whether `presented` is `T(module, generation)`. Constant time.
    #[must_use]
    pub fn verify(&self, module: &str, generation: u64, presented: &str) -> bool {
        let Some(tag) = unhex(presented) else {
            return false;
        };
        hmac::verify(&self.key, identity(module, generation).as_bytes(), &tag).is_ok()
    }
}

impl std::fmt::Debug for RootKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RootKey(..)")
    }
}

/// Parses `X-MT-Module: <module>@<generation>`.
#[must_use]
pub fn parse_identity(text: &str) -> Option<(&str, u64)> {
    let (module, generation) = text.rsplit_once('@')?;
    if module.is_empty() || !generation.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((module, generation.parse().ok()?))
}

fn identity(module: &str, generation: u64) -> String {
    format!("{module}@{generation}")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_belongs_to_one_module_and_one_generation() {
        let root = RootKey::from_bytes([7; 32]);
        let token = root.token("catalog", 3);
        assert_eq!(token.len(), 64);
        assert!(root.verify("catalog", 3, &token));
        assert!(!root.verify("catalog", 4, &token));
        assert!(!root.verify("scan", 3, &token));
        assert!(!root.verify("catalog", 3, ""));
        assert!(!root.verify("catalog", 3, &token[..63]));
        assert!(!RootKey::from_bytes([8; 32]).verify("catalog", 3, &token));
    }

    /// Other processes derive the same value from `MT_INTERNAL_ROOT`; this pins the formula.
    #[test]
    fn the_token_is_hmac_sha256_of_the_identity() {
        let root = RootKey::from_bytes([0; 32]);
        assert_eq!(root.to_hex(), "0".repeat(64));
        assert_eq!(
            root.token("gateway", 1),
            "7cc8aaef8e221bd11aa44b0bb8fdd99063cad8100798a17b659f0c477685610a"
        );
    }

    #[test]
    fn the_root_key_never_reaches_debug_output() {
        let root = RootKey::from_bytes([0xab; 32]);
        assert!(!format!("{root:?}").contains("ab"));
    }

    #[test]
    fn identities_need_a_module_and_a_number() {
        assert_eq!(parse_identity("media-probe@12"), Some(("media-probe", 12)));
        for bad in ["", "catalog", "@1", "catalog@", "catalog@-1", "catalog@x"] {
            assert_eq!(parse_identity(bad), None, "{bad}");
        }
    }
}
