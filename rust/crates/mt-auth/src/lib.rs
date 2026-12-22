//! `mt-auth`: token signing, PBKDF2 storage format, download tokens.
//!
//! 05-data-compat.md section 2 fixes every byte of this crate's output, because
//! tokens issued by the Python image must keep working after the cutover and
//! tokens issued by Rust must keep working if the user rolls back (05 section
//! 8.5). Nothing here talks HTTP and nothing reads configuration: the secret and
//! the DIFF-004 gate are passed in by the caller, which is what keeps the crate
//! free of process globals (06-collaboration.md red line 4).

#![forbid(unsafe_code)]

pub mod internal;
pub mod password;
pub mod pyhex;
pub mod pyint;
pub mod token;

pub use internal::{keyed_mac, process_id, RootKey};
pub use password::{
    hash_password, hash_password_with, legacy_sha256, verify_password, verify_password_with_salt,
    FixedSalt, OsSalt, PasswordCheck, SaltSource, KEY_BYTES, PBKDF2_ITERATIONS, SALT_BYTES,
};
pub use pyhex::{bytes_fromhex, bytes_to_hex};
pub use pyint::{is_python_space, parse_int};
pub use token::{now_unix, token_nonce, verify_at, TokenKind, TokenSigner};

/// Re-exported so callers do not need their own entropy source.
pub use getrandom;
