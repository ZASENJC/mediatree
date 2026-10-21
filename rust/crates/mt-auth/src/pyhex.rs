//! `bytes.fromhex()` with CPython's exact acceptance rules.
//!
//! `_verify_password` (`database.py:736-760`) decodes the salt and key with
//! `bytes.fromhex`, and its `except (ValueError, IndexError)` decides between
//! "wrong password" and "not a PBKDF2 hash at all". Two details matter:
//!
//! * **ASCII whitespace between byte pairs is skipped** (`b8b8 b8b8` decodes to
//!   four bytes), but non-ASCII spaces are not (`b8\xa0b8` raises ValueError).
//!   Using `hex::decode` here would reject every hash that Python accepts and
//!   log the user out.
//! * **Case is irrelevant** (`B8B8` decodes fine). This is the *opposite* of the
//!   token signature comparison, which is a plain lowercase-hex string compare
//!   and therefore rejects uppercase (`media.sig-uppercase-hex` = false). The two
//!   rules look similar and are not, which is exactly why both are pinned by
//!   tests against the same golden file.

/// Decode a hex string the way `bytes.fromhex()` does.
///
/// ASCII whitespace (space, `\t`, `\n`, `\r`, `\v`, `\f`) is allowed anywhere and
/// ignored; any other non-hex character rejects the whole string.
#[must_use]
pub fn bytes_fromhex(value: &str) -> Option<Vec<u8>> {
    let mut digits: Vec<u8> = Vec::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => continue,
            b'0'..=b'9' => digits.push(byte - b'0'),
            b'a'..=b'f' => digits.push(byte - b'a' + 10),
            b'A'..=b'F' => digits.push(byte - b'A' + 10),
            _ => return None,
        }
    }
    if digits.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(digits.len() / 2);
    for pair in digits.chunks_exact(2) {
        out.push((pair[0] << 4) | pair[1]);
    }
    Some(out)
}

/// Lowercase hex, as `bytes.hex()` renders it.
///
/// Deliberately not `hex::encode`: the PBKDF2 storage format has to be produced
/// byte-for-byte as Python writes it (`database.py:729-733`), and one function
/// owning both directions of that conversion is easier to audit than a call into
/// a general-purpose crate.
#[must_use]
pub fn bytes_to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Measured on CPython 3.11.
    #[test]
    fn fromhex_matches_cpython() {
        assert_eq!(bytes_fromhex("b8b8").as_deref(), Some(&[0xb8, 0xb8][..]));
        assert_eq!(bytes_fromhex("B8B8").as_deref(), Some(&[0xb8, 0xb8][..]));
        assert_eq!(
            bytes_fromhex("b8b8 b8b8").as_deref(),
            Some(&[0xb8, 0xb8, 0xb8, 0xb8][..])
        );
        assert_eq!(
            bytes_fromhex("b8\nb8b8").as_deref(),
            Some(&[0xb8, 0xb8, 0xb8][..])
        );
        assert_eq!(bytes_fromhex("  ").as_deref(), Some(&[][..]));
        assert_eq!(bytes_fromhex("").as_deref(), Some(&[][..]));
        // Odd digit count, non-hex, and non-ASCII whitespace all raise in Python.
        assert_eq!(bytes_fromhex("b8b"), None);
        assert_eq!(bytes_fromhex("b8 b"), None);
        assert_eq!(bytes_fromhex("zz"), None);
        assert_eq!(bytes_fromhex("b8\u{a0}b8"), None);
        assert_eq!(bytes_fromhex("b8\u{2003}b8"), None);
    }

    #[test]
    fn to_hex_is_lowercase() {
        assert_eq!(bytes_to_hex(&[0x00, 0x0f, 0xb8, 0xff]), "000fb8ff");
        assert_eq!(bytes_to_hex(&[]), "");
    }

    #[test]
    fn fromhex_and_to_hex_round_trip() {
        let bytes: Vec<u8> = (0..=255u8).collect();
        assert_eq!(
            bytes_fromhex(&bytes_to_hex(&bytes)).as_deref(),
            Some(&bytes[..])
        );
    }
}
