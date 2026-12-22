//! Who is calling (CCR-009 section 1).
//!
//! `T(P,g) = hex(HMAC-SHA256(R, "P@g"))`. The host hands a process its own token only,
//! so a caller cannot name another module or generation; `R` never leaves the host and
//! the two core services.

use hmac::digest::KeyInit;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use storage_api::{CommandName, ErrorCode, LeaseRequirement, StoragedError, COMMANDS};
use subtle::ConstantTimeEq;

/// The host's per-boot root key.
#[derive(Clone, PartialEq, Eq)]
pub struct RootKey([u8; 32]);

impl std::fmt::Debug for RootKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RootKey(<redacted>)")
    }
}

impl RootKey {
    /// Wraps the raw key.
    #[must_use]
    pub fn new(key: [u8; 32]) -> Self {
        Self(key)
    }

    /// Parses the 64 hex digits of `MT_INTERNAL_ROOT`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.trim().as_bytes();
        if digits.len() != 64 {
            return None;
        }
        let mut key = [0; 32];
        for (byte, [high, low]) in key.iter_mut().zip(digits.as_chunks::<2>().0) {
            let high = char::from(*high).to_digit(16)?;
            let low = char::from(*low).to_digit(16)?;
            *byte = u8::try_from(high << 4 | low).ok()?;
        }
        Some(Self(key))
    }

    fn mac(&self, identity: &str) -> [u8; 32] {
        let mut block = [0; 64];
        block[..32].copy_from_slice(&self.0);
        let mut mac = <Hmac<Sha256> as KeyInit>::new(&block.into());
        mac.update(identity.as_bytes());
        mac.finalize().into_bytes().into()
    }

    /// The token of generation `generation` of `module`.
    #[must_use]
    pub fn token(&self, module: &str, generation: u64) -> String {
        hex(&self.mac(&format!("{module}@{generation}")))
    }

    /// Checks the two identity headers.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::Unauthenticated`], without saying which header was wrong.
    pub fn verify(&self, identity: &str, token: &str) -> Result<Caller, StoragedError> {
        let expected = hex(&self.mac(identity));
        let genuine: bool = expected.as_bytes().ct_eq(token.as_bytes()).into();
        Caller::parse(identity).filter(|_| genuine).ok_or_else(|| {
            StoragedError::new(
                ErrorCode::Unauthenticated,
                "missing or invalid internal identity",
            )
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A process, as `module@generation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The module id from its manifest.
    pub module: String,
    /// The generation the host started.
    pub generation: u64,
}

impl std::fmt::Display for Caller {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}@{}", self.module, self.generation)
    }
}

impl Caller {
    /// Builds an identity.
    #[must_use]
    pub fn new(module: impl Into<String>, generation: u64) -> Self {
        Self {
            module: module.into(),
            generation,
        }
    }

    /// Parses `module@generation`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (module, generation) = text.rsplit_once('@')?;
        let plain = |character: char| character.is_ascii_graphic() && character != '@';
        if module.is_empty() || !module.chars().all(plain) {
            return None;
        }
        Some(Self::new(module, generation.parse().ok()?))
    }

    /// Checks that this process may run `command`.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::OwnerMismatch`].
    pub fn authorize(&self, command: CommandName) -> Result<(), StoragedError> {
        let allowed = match command {
            CommandName::LeaseAcquire | CommandName::LeaseRenew | CommandName::LeaseRelease => {
                COMMANDS.iter().any(|scoped| {
                    scoped.spec().lease == LeaseRequirement::Scope && scoped.owner() == self.module
                })
            }
            _ => command.owner() == self.module,
        };
        if allowed {
            return Ok(());
        }
        Err(StoragedError::new(
            ErrorCode::OwnerMismatch,
            format!("`{}` may not call `{}`", self.module, command.as_str()),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> RootKey {
        let hex: String = (0..32).map(|byte| format!("{byte:02x}")).collect();
        RootKey::parse(&hex).unwrap()
    }

    #[test]
    fn the_token_matches_python_and_binds_module_and_generation() {
        // hmac.new(bytes(range(32)), b"catalog@3", "sha256").hexdigest()
        let token = "7ba4a10f39ea265c06e8d619e7181c92bd825a4b18545aaa31255b6277f4ae23";
        assert_eq!(root().token("catalog", 3), token);
        assert_eq!(
            root().verify("catalog@3", token),
            Ok(Caller::new("catalog", 3))
        );
        for other in ["catalog@4", "scan@3", "catalog", "", "catalog@3 "] {
            let error = root().verify(other, token).unwrap_err();
            assert_eq!(error.code, ErrorCode::Unauthenticated, "{other}");
        }
        assert!(root().verify("catalog@3", "").is_err());
    }

    #[test]
    fn a_malformed_root_is_refused_and_never_printed() {
        assert!(RootKey::parse("").is_none());
        assert!(RootKey::parse(&"g".repeat(64)).is_none());
        assert!(!format!("{:?}", RootKey::new([0xab; 32])).contains("ab"));
    }

    #[test]
    fn a_process_may_run_only_its_own_commands() {
        let allowed = |module: &str, command| Caller::new(module, 1).authorize(command).is_ok();
        assert!(allowed("scan", CommandName::ScanUpsertMovies));
        assert!(!allowed("metadata", CommandName::ScanUpsertMovies));
        assert!(allowed("host", CommandName::AdminMigrate));
        assert!(!allowed("host", CommandName::AdminRestore));
        assert!(allowed("backup", CommandName::AdminRestore));
        assert!(!allowed("catalog", CommandName::AdminMigrate));
        for module in ["scan", "metadata", "catalog"] {
            assert!(allowed(module, CommandName::LeaseAcquire), "{module}");
        }
        for module in ["artwork", "playback", "backup", "host", "storaged"] {
            assert!(!allowed(module, CommandName::LeaseAcquire), "{module}");
        }
    }
}
