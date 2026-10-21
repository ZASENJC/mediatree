//! ed25519 verification of a `module.json` signature (`03-contracts.md` §2, `04 §2`
//! step 2).
//!
//! # What this module is trusted to decide
//!
//! §2: `signature` is "对"去掉 `signature` 字段后、按 JCS 规范化的 JSON"签名。公钥内置
//! 在镜像中 `/opt/mediatree/keys/`". So there are three pieces of state and one
//! decision:
//!
//! | piece | where it comes from |
//! |---|---|
//! | the signed bytes | [`super::jcs::canonicalise_without`] — never the file's raw bytes |
//! | the signature | `signature.sig`, Base64 |
//! | the public key | [`TrustedKeys`], loaded from the image's key directory by `key_id` |
//!
//! The decision is a **hard** yes/no. There is no "unsigned but trusted" path: an
//! unsigned manifest cannot be hot swapped at all, because the alternative is a
//! hot-swap path that an attacker who can write to `data/modules/` could exercise.
//! A local development build therefore goes through `restart-only`, which is what §2
//! already says an unsigned manifest is.
//!
//! # Why the key id is looked up rather than enumerated
//!
//! An attacker who replaces a manifest can also replace `key_id`. Iterating every
//! trusted key and accepting the first that verifies would make `key_id` advisory and
//! would leave a future key-rotation bug ("the old key still verifies") silent. So the
//! id must name a key in the trust store; an unknown id is a refusal, and a signature
//! that verifies under a *different* key is a refusal too.
//!
//! # Rotation
//!
//! The store is a directory, so shipping `mediatree-release-2` next to
//! `mediatree-release-1` is a file copy. Removing the old file is what retires it.
//! Nothing here caches across calls: a load happens once per hot swap, and a
//! concurrent `rm` of a key file must take effect on the next attempt.

use std::collections::BTreeMap;
use std::path::Path;

use ring::signature::{UnparsedPublicKey, ED25519};

/// The algorithm spelling `03 §2` fixes.
pub const ALGORITHM: &str = "ed25519";

/// The directory the image ships public keys in (`03 §2`).
pub const KEYS_DIR: &str = "/opt/mediatree/keys";

/// A public key's length in bytes (RFC 8032).
pub const PUBLIC_KEY_BYTES: usize = 32;

/// A signature's length in bytes (RFC 8032).
pub const SIGNATURE_BYTES: usize = 64;

/// Why a manifest's signature was refused.
///
/// Every variant carries the `key_id` or path an operator needs, because `04 §2` step
/// 2 requires the update status to show a Chinese reason a user can act on.
#[derive(Debug)]
pub enum SignatureError {
    /// `signature` is absent. §2 allows that only for a local development build,
    /// which is `restart-only`.
    Missing,
    /// `signature.alg` is not [`ALGORITHM`].
    UnsupportedAlgorithm {
        /// The algorithm found.
        alg: String,
    },
    /// `signature.key_id` names no key in the trust store.
    UnknownKey {
        /// The id the manifest asked for.
        key_id: String,
    },
    /// `signature.sig` is not Base64.
    MalformedSignature {
        /// The underlying decoder message.
        detail: String,
    },
    /// The signature is not [`SIGNATURE_BYTES`] long.
    WrongSignatureLength {
        /// Length found.
        found: usize,
    },
    /// The signature does not verify against the canonical document.
    DoesNotVerify {
        /// The key that was tried.
        key_id: String,
    },
    /// The document could not be canonicalised (see [`super::jcs`]).
    NotCanonical(super::jcs::CanonicalError),
    /// The trust store could not be read.
    TrustStore {
        /// What went wrong.
        detail: String,
    },
}

impl std::fmt::Display for SignatureError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SignatureError::Missing => write!(
                formatter,
                "清单没有 signature 字段；未签名的模块不能热替换（只能停服切换）"
            ),
            SignatureError::UnsupportedAlgorithm { alg } => {
                write!(formatter, "签名算法 {alg:?} 不受支持（只接受 {ALGORITHM}）")
            }
            SignatureError::UnknownKey { key_id } => write!(
                formatter,
                "签名使用的公钥 {key_id:?} 不在受信任的公钥目录中"
            ),
            SignatureError::MalformedSignature { detail } => {
                write!(formatter, "签名不是合法的 Base64：{detail}")
            }
            SignatureError::WrongSignatureLength { found } => write!(
                formatter,
                "签名长度是 {found} 字节，ed25519 要求 {SIGNATURE_BYTES} 字节"
            ),
            SignatureError::DoesNotVerify { key_id } => write!(
                formatter,
                "签名校验失败：清单内容与公钥 {key_id:?} 的签名不匹配（清单可能被篡改）"
            ),
            SignatureError::NotCanonical(error) => write!(formatter, "{error}"),
            SignatureError::TrustStore { detail } => {
                write!(formatter, "无法读取公钥目录：{detail}")
            }
        }
    }
}

impl std::error::Error for SignatureError {}

/// A validated signature: which key signed it, over which canonical bytes.
///
/// Returned rather than `()` so the caller can log the key id and so a test can
/// assert *which* key was used (the difference between "verified" and "verified
/// under the key we expected").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// `signature.key_id`.
    pub key_id: String,
    /// The canonical bytes that were signed. Kept so a caller can prove two runs
    /// canonicalise identically without recomputing.
    pub canonical: String,
}

/// The public keys the image trusts, by `key_id`.
///
/// An empty store trusts nothing, which is the correct default: a build that forgot to
/// ship keys refuses every hot swap instead of accepting every one.
#[derive(Debug, Clone, Default)]
pub struct TrustedKeys {
    keys: BTreeMap<String, Vec<u8>>,
}

impl TrustedKeys {
    /// An empty store (refuses every signature).
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Builds a store from `(key_id, public_key)` pairs.
    ///
    /// # Errors
    ///
    /// [`SignatureError::TrustStore`] when a key is not [`PUBLIC_KEY_BYTES`] long or
    /// an id is empty. A malformed key must fail loudly at load time: silently
    /// skipping it would make a rotation look like "the new build does not support
    /// hot swap".
    pub fn from_pairs<I, K, V>(pairs: I) -> Result<Self, SignatureError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<Vec<u8>>,
    {
        let mut keys = BTreeMap::new();
        for (id, key) in pairs {
            let id = id.into();
            let key = key.into();
            if id.is_empty() {
                return Err(SignatureError::TrustStore {
                    detail: "公钥 id 不能为空".to_string(),
                });
            }
            if key.len() != PUBLIC_KEY_BYTES {
                return Err(SignatureError::TrustStore {
                    detail: format!(
                        "公钥 {id:?} 是 {} 字节，ed25519 要求 {PUBLIC_KEY_BYTES} 字节",
                        key.len()
                    ),
                });
            }
            keys.insert(id, key);
        }
        Ok(Self { keys })
    }

    /// Loads every key in `directory`.
    ///
    /// File layout: one file per key, `<key_id>` or `<key_id>.pub`, whose contents are
    /// either the 32 raw bytes or 64 hex characters. Both spellings are accepted
    /// because a release tool that prints a key has hex in hand, while an image build
    /// that `dd`s the DER payload has raw bytes.
    ///
    /// A **missing** directory is not an error: an image built without keys cannot
    /// hot swap, which is `restart-only`, and `04 §2` already has a档 for that.
    ///
    /// # Errors
    ///
    /// [`SignatureError::TrustStore`] when the directory exists but a file cannot be
    /// read, has an unusable name, or does not hold a 32-byte key.
    pub fn load(directory: impl AsRef<Path>) -> Result<Self, SignatureError> {
        let directory = directory.as_ref();
        if !directory.exists() {
            return Ok(Self::empty());
        }
        let entries = std::fs::read_dir(directory).map_err(|error| SignatureError::TrustStore {
            detail: format!("{}: {error}", directory.display()),
        })?;
        let mut pairs: Vec<(String, Vec<u8>)> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| SignatureError::TrustStore {
                detail: format!("{}: {error}", directory.display()),
            })?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return Err(SignatureError::TrustStore {
                    detail: format!("公钥文件名不是 UTF-8：{}", path.display()),
                });
            };
            // A dotfile is not a key: `.gitkeep` and an editor's swap file both live
            // in a checked-out directory.
            if name.starts_with('.') {
                continue;
            }
            let key_id = name.strip_suffix(".pub").unwrap_or(name).to_string();
            let bytes = std::fs::read(&path).map_err(|error| SignatureError::TrustStore {
                detail: format!("{}: {error}", path.display()),
            })?;
            pairs.push((key_id, decode_public_key(&bytes, &path)?));
        }
        Self::from_pairs(pairs)
    }

    /// How many keys are trusted.
    #[must_use]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether the store is empty (and therefore refuses everything).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The ids in the store, sorted — for a log line after a refusal.
    pub fn key_ids(&self) -> impl Iterator<Item = &str> {
        self.keys.keys().map(String::as_str)
    }

    fn key(&self, key_id: &str) -> Option<&[u8]> {
        self.keys.get(key_id).map(Vec::as_slice)
    }
}

/// Verifies `document`'s signature against `keys`.
///
/// `document` is the `module.json` **text**, and `signature` its parsed
/// `signature` member (the typed parse is what the caller already has). The canonical
/// bytes are recomputed here from the text, so a caller cannot accidentally verify a
/// re-serialised document.
///
/// # Errors
///
/// [`SignatureError`] for every reason a manifest is not provably signed by a trusted
/// key. The caller turns this into the `04 §2` step-2 refusal, which deletes the
/// staging directory.
pub fn verify(
    document: &str,
    signature: Option<&contracts::manifest::Signature>,
    keys: &TrustedKeys,
) -> Result<Verified, SignatureError> {
    let Some(signature) = signature else {
        return Err(SignatureError::Missing);
    };
    if !signature.is_ed25519() {
        return Err(SignatureError::UnsupportedAlgorithm {
            alg: signature.alg.clone(),
        });
    }
    let Some(key) = keys.key(&signature.key_id) else {
        return Err(SignatureError::UnknownKey {
            key_id: signature.key_id.clone(),
        });
    };
    let signature_bytes = decode_base64(&signature.sig)?;
    if signature_bytes.len() != SIGNATURE_BYTES {
        return Err(SignatureError::WrongSignatureLength {
            found: signature_bytes.len(),
        });
    }
    let canonical = super::jcs::canonicalise_without(document, "signature")
        .map_err(SignatureError::NotCanonical)?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(canonical.as_bytes(), &signature_bytes)
        .map_err(|_| SignatureError::DoesNotVerify {
            key_id: signature.key_id.clone(),
        })?;
    Ok(Verified {
        key_id: signature.key_id.clone(),
        canonical,
    })
}

/// Standard Base64 with padding, as a release tool emits it. Unpadded input is
/// accepted too: it is the same bytes and refusing it would turn a cosmetic tooling
/// difference into "the package is not signed".
fn decode_base64(text: &str) -> Result<Vec<u8>, SignatureError> {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    if let Ok(bytes) = engine.decode(text) {
        return Ok(bytes);
    }
    base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(text)
        .map_err(|error| SignatureError::MalformedSignature {
            detail: error.to_string(),
        })
}

/// One key file's contents: 32 raw bytes, or 64 hex characters (with optional
/// trailing whitespace, because a file written by `echo` has a newline).
fn decode_public_key(bytes: &[u8], path: &Path) -> Result<Vec<u8>, SignatureError> {
    let trimmed: Vec<u8> = {
        let mut copy = bytes.to_vec();
        while copy.last().is_some_and(u8::is_ascii_whitespace) {
            copy.pop();
        }
        copy
    };
    if trimmed.len() == PUBLIC_KEY_BYTES {
        return Ok(trimmed);
    }
    let text = std::str::from_utf8(&trimmed).map_err(|_| SignatureError::TrustStore {
        detail: format!(
            "{} 既不是 {PUBLIC_KEY_BYTES} 字节原始公钥，也不是十六进制文本",
            path.display()
        ),
    })?;
    let decoded = mt_auth::bytes_fromhex(text).ok_or_else(|| SignatureError::TrustStore {
        detail: format!("{} 不是合法的十六进制公钥", path.display()),
    })?;
    if decoded.len() != PUBLIC_KEY_BYTES {
        return Err(SignatureError::TrustStore {
            detail: format!(
                "{} 解码后是 {} 字节，ed25519 要求 {PUBLIC_KEY_BYTES} 字节",
                path.display(),
                decoded.len()
            ),
        });
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::manifest::Signature;

    /// A deterministic ed25519 key pair, so the tests have no secret material on disk
    /// and no dependency on a random draw.
    fn key_pair() -> (Vec<u8>, Vec<u8>) {
        // RFC 8032 §7.1's first test vector: the seed for the empty-message key.
        let seed: [u8; 32] = [
            0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec,
            0x2c, 0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03,
            0x1c, 0xae, 0x7f, 0x60,
        ];
        let pair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&seed)
            .expect("a valid RFC 8032 seed");
        (
            ring::signature::KeyPair::public_key(&pair)
                .as_ref()
                .to_vec(),
            pair.sign(b"unused").as_ref().to_vec(),
        )
    }

    fn sign(seed: &[u8; 32], message: &[u8]) -> Vec<u8> {
        let pair = ring::signature::Ed25519KeyPair::from_seed_unchecked(seed).expect("seed");
        pair.sign(message).as_ref().to_vec()
    }

    const SEED: [u8; 32] = [
        0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c,
        0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae,
        0x7f, 0x60,
    ];

    fn signature(sig: &[u8]) -> Signature {
        use base64::Engine as _;
        Signature {
            alg: ALGORITHM.to_string(),
            key_id: "mediatree-release-1".to_string(),
            sig: base64::engine::general_purpose::STANDARD.encode(sig),
        }
    }

    fn store() -> TrustedKeys {
        let (public, _) = key_pair();
        TrustedKeys::from_pairs([("mediatree-release-1", public)]).expect("store")
    }

    fn document(id: &str, version: &str) -> String {
        format!(r#"{{"schema":1,"id":"{id}","version":"{version}"}}"#)
    }

    #[test]
    fn a_correctly_signed_document_verifies() {
        let text = document("catalog", "1.2.00");
        let canonical = super::super::jcs::canonicalise_without(&text, "signature").expect("jcs");
        let sig = sign(&SEED, canonical.as_bytes());
        let verified = verify(&text, Some(&signature(&sig)), &store()).expect("verifies");
        assert_eq!(verified.key_id, "mediatree-release-1");
        assert_eq!(verified.canonical, canonical);
    }

    /// The signature covers the canonical bytes, not the file's own bytes: reformatting
    /// the document must not break it.
    #[test]
    fn reformatting_the_document_does_not_break_the_signature() {
        let compact = document("catalog", "1.2.00");
        let pretty = "{\n  \"version\": \"1.2.00\",\n\n  \"id\": \"catalog\",\n  \"schema\": 1\n}";
        let canonical =
            super::super::jcs::canonicalise_without(&compact, "signature").expect("jcs");
        assert_eq!(
            canonical,
            super::super::jcs::canonicalise_without(pretty, "signature").expect("jcs")
        );
        let sig = sign(&SEED, canonical.as_bytes());
        assert!(verify(pretty, Some(&signature(&sig)), &store()).is_ok());
    }

    /// The acceptance case: a tampered document is refused, and the reason says so.
    #[test]
    fn a_tampered_document_is_refused() {
        let text = document("catalog", "1.2.00");
        let canonical = super::super::jcs::canonicalise_without(&text, "signature").expect("jcs");
        let sig = sign(&SEED, canonical.as_bytes());

        let tampered = document("catalog", "9.9.99");
        let error =
            verify(&tampered, Some(&signature(&sig)), &store()).expect_err("tampered is refused");
        assert!(matches!(error, SignatureError::DoesNotVerify { .. }));
        assert!(error.to_string().contains("篡改"), "{error}");
    }

    #[test]
    fn an_unsigned_manifest_is_refused() {
        let text = document("catalog", "1.2.00");
        let error = verify(&text, None, &store()).expect_err("unsigned is refused");
        assert!(matches!(error, SignatureError::Missing));
        assert!(error.to_string().contains("未签名"), "{error}");
    }

    #[test]
    fn an_unknown_key_id_is_refused_even_when_the_key_would_verify() {
        let text = document("catalog", "1.2.00");
        let canonical = super::super::jcs::canonicalise_without(&text, "signature").expect("jcs");
        let sig = sign(&SEED, canonical.as_bytes());

        let mut claimed = signature(&sig);
        claimed.key_id = "mediatree-release-2".to_string();
        let error = verify(&text, Some(&claimed), &store()).expect_err("unknown key");
        assert!(matches!(error, SignatureError::UnknownKey { .. }));
        assert!(error.to_string().contains("公钥"), "{error}");

        // An empty trust store refuses everything, which is the safe default.
        let error =
            verify(&text, Some(&signature(&sig)), &TrustedKeys::empty()).expect_err("empty store");
        assert!(matches!(error, SignatureError::UnknownKey { .. }));
    }

    #[test]
    fn the_algorithm_must_be_ed25519() {
        let text = document("catalog", "1.2.00");
        let mut claimed = signature(&[0u8; SIGNATURE_BYTES]);
        claimed.alg = "rsa".to_string();
        let error = verify(&text, Some(&claimed), &store()).expect_err("rsa refused");
        assert!(matches!(error, SignatureError::UnsupportedAlgorithm { .. }));
    }

    #[test]
    fn malformed_and_wrong_length_signatures_are_refused() {
        let text = document("catalog", "1.2.00");
        let mut claimed = signature(&[0u8; SIGNATURE_BYTES]);
        claimed.sig = "not base64!!".to_string();
        assert!(matches!(
            verify(&text, Some(&claimed), &store()).expect_err("bad base64"),
            SignatureError::MalformedSignature { .. }
        ));

        let mut short = signature(&[]);
        short.sig = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0u8; 3]);
        assert!(matches!(
            verify(&text, Some(&short), &store()).expect_err("short"),
            SignatureError::WrongSignatureLength { found: 3 }
        ));
    }

    #[test]
    fn a_malformed_trust_store_is_an_error_not_a_skip() {
        let error = TrustedKeys::from_pairs([("k", vec![0u8; 31])]).expect_err("31 bytes");
        assert!(matches!(error, SignatureError::TrustStore { .. }));
        let error = TrustedKeys::from_pairs([("", vec![0u8; 32])]).expect_err("empty id");
        assert!(matches!(error, SignatureError::TrustStore { .. }));
    }

    #[test]
    fn keys_load_from_raw_bytes_hex_and_skip_dotfiles() {
        let directory = tempfile::tempdir().expect("tempdir");
        let (public, _) = key_pair();
        std::fs::write(directory.path().join("release-1.pub"), &public).expect("raw");
        std::fs::write(
            directory.path().join("release-2"),
            format!("{}\n", mt_auth::bytes_to_hex(&public)),
        )
        .expect("hex");
        std::fs::write(directory.path().join(".gitkeep"), b"").expect("dotfile");

        let keys = TrustedKeys::load(directory.path()).expect("load");
        assert_eq!(keys.len(), 2);
        assert_eq!(
            keys.key_ids().collect::<Vec<_>>(),
            ["release-1", "release-2"]
        );

        // A missing directory is "no keys", not a failure.
        assert!(TrustedKeys::load(directory.path().join("absent"))
            .expect("missing dir")
            .is_empty());

        // A short key file is a loud error.
        std::fs::write(directory.path().join("bad"), b"short").expect("bad");
        assert!(TrustedKeys::load(directory.path()).is_err());
    }
}
