//! `Authorization` header parsing, byte-compatible with `security.py:105-118`.
//!
//! Only two schemes are recognised and both are **case sensitive**, because
//! Python uses `str.startswith`: `basic `, `BASIC ` and `bearer ` all fail there
//! and must fail here (spec section 3.4).
//!
//! # Why the base64 decoder is hand-written
//!
//! Python calls `base64.b64decode(payload)` with the default `validate=False`.
//! That is not "lenient RFC 4648": it is `binascii.a2b_base64(strict_mode=0)`,
//! whose exact state machine decides which of `YQ=`, `YQ==YQ==`, `AB=C`, `A=A`
//! decode and which raise. `base64`'s standard engine disagrees on several of
//! them, and the shape where it matters is not hypothetical: an interop client
//! (IINA / VLC / mpv - OPEN-5 keeps Basic for exactly these) that emits
//! `Basic YQ= ` or pads twice keeps working today because CPython is forgiving.
//!
//! So the decoder below is a port of `Modules/binascii.c:binascii_a2b_base64_impl`
//! (CPython 3.11) rather than of the RFC, and
//! `tests/fixtures/b64decode_vectors.json` holds 380 measured inputs across the
//! whole short-string space of `{A,B,=,*}` so the port cannot drift silently.

/// What an `Authorization` header turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credentials {
    /// `Authorization: Bearer <token>`. The token is returned verbatim, including
    /// any further spaces (`auth[7:]`, spec section 3.4).
    Bearer(String),
    /// `Authorization: Basic <payload>` whose payload decoded to UTF-8 text.
    Basic {
        /// Everything before the first `:` (`decoded.partition(":")[0]`).
        username: String,
        /// Everything after the first `:`, colons included. Empty when the payload
        /// had no colon at all (`partition` returns an empty remainder).
        password: String,
    },
    /// A `Basic` header whose payload is not valid base64 or not valid UTF-8.
    /// Python swallows the exception and returns `False` (never a 500).
    Malformed,
    /// No `Authorization` header, or a scheme Python does not recognise.
    Absent,
}

/// Parse an `Authorization` header value.
#[must_use]
pub fn parse_authorization(value: Option<&str>) -> Credentials {
    let Some(value) = value else {
        return Credentials::Absent;
    };
    if let Some(payload) = value.strip_prefix("Bearer ") {
        // `auth[7:]` keeps everything after the single space, spaces included.
        return Credentials::Bearer(payload.to_string());
    }
    if let Some(payload) = value.strip_prefix("Basic ") {
        let Some(bytes) = python_b64decode(payload) else {
            return Credentials::Malformed;
        };
        let Ok(decoded) = String::from_utf8(bytes) else {
            // `bytes.decode()` raises UnicodeDecodeError; `security.py:116-117`
            // catches it and returns False.
            return Credentials::Malformed;
        };
        return match decoded.split_once(':') {
            Some((username, password)) => Credentials::Basic {
                username: username.to_string(),
                password: password.to_string(),
            },
            // `partition` on a missing separator yields `(whole, "", "")`.
            None => Credentials::Basic {
                username: decoded,
                password: String::new(),
            },
        };
    }
    Credentials::Absent
}

/// `base64.b64decode(data)`, i.e. CPython's `binascii.a2b_base64(strict_mode=0)`.
///
/// The state machine, transcribed from `Modules/binascii.c` (3.11):
///
/// * `quad_pos` counts the valid alphabet characters in the current quad.
/// * `pads` counts consecutive `=` seen since the last alphabet character, and is
///   reset by one.
/// * A `=` can only **end** the stream, and only when `quad_pos >= 2` and
///   `quad_pos + pads >= 4`. Otherwise it is skipped ("ignore the invalid ones"),
///   which is why `AB=C` decodes as `CD` while `AB=CD` is a padded `C`.
/// * Any byte outside the alphabet is skipped (`validate=False`), and a skipped
///   byte does **not** reset `pads`.
/// * `=` after the stream has ended is never seen: the function returns.
/// * At EOF, `quad_pos != 0` is an error - `1` is the "one more than a multiple
///   of 4" message, `2` and `3` are "Incorrect padding".
///
/// Only "did it decode" is observable here (both error shapes become a 401), so
/// the two messages collapse into `None`.
#[must_use]
pub fn python_b64decode(input: &str) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::with_capacity(input.len() * 3 / 4 + 3);
    let mut quad_pos: usize = 0;
    let mut left: u8 = 0;
    let mut pads: usize = 0;

    for byte in input.bytes() {
        if byte == b'=' {
            // "Check for pad sequences and ignore the invalid ones."
            if quad_pos >= 2 {
                pads += 1;
                if quad_pos + pads >= 4 {
                    // A valid pad sequence ends the stream; the rest is ignored.
                    return Some(out);
                }
            }
            continue;
        }
        let Some(value) = base64_value(byte) else {
            // Not in the alphabet: skipped, and `pads` is deliberately untouched.
            continue;
        };
        pads = 0;
        match quad_pos {
            0 => {
                quad_pos = 1;
                left = value;
            }
            1 => {
                quad_pos = 2;
                out.push(left << 2 | value >> 4);
                left = value & 0x0f;
            }
            2 => {
                quad_pos = 3;
                out.push(left << 4 | value >> 2);
                left = value & 0x03;
            }
            _ => {
                quad_pos = 0;
                out.push(left << 6 | value);
                left = 0;
            }
        }
    }

    if quad_pos == 0 {
        Some(out)
    } else {
        // quad_pos 1 -> "1 more than a multiple of 4"; 2 and 3 -> "Incorrect
        // padding". Both are a rejected header, not a 500.
        None
    }
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod vectors {
    //! Replay of `tests/fixtures/b64decode_vectors.json`: 380 inputs measured
    //! against CPython 3.11, covering every string of length 0-4 over `{A,B,=,*}`
    //! plus the structured shapes the spec calls out. A regenerated fixture makes
    //! this fail loudly instead of silently testing stale expectations.

    use super::python_b64decode;
    use serde_json::Value;

    fn fixture() -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/b64decode_vectors.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        serde_json::from_str(&text).expect("vector file is valid JSON")
    }

    #[test]
    fn every_measured_python_input_agrees() {
        let fixture = fixture();
        let cases = fixture["cases"].as_array().expect("cases array");
        assert!(
            cases.len() >= 300,
            "the fixture should hold the measured space, got {}",
            cases.len()
        );
        let mut mismatches = Vec::new();
        for case in cases {
            let input = case["input"].as_str().expect("input");
            let ok = case["ok"].as_bool().expect("ok");
            // `null` means CPython raised, which is carried by `ok` alone.
            let expected: Vec<u8> = match case["bytes"].as_array() {
                Some(bytes) => bytes
                    .iter()
                    .map(|value| u8::try_from(value.as_u64().expect("byte")).expect("fits in u8"))
                    .collect(),
                None => Vec::new(),
            };
            match python_b64decode(input) {
                Some(actual) if ok && actual == expected => {}
                Some(actual) if !ok => mismatches.push(format!(
                    "b64decode({input:?}) -> {} but CPython raised",
                    hex(&actual)
                )),
                Some(actual) => mismatches.push(format!(
                    "b64decode({input:?}) -> {} but CPython produced {}",
                    hex(&actual),
                    hex(&expected)
                )),
                None if !ok => {}
                None => mismatches.push(format!(
                    "b64decode({input:?}) -> error but CPython produced {}",
                    hex(&expected)
                )),
            }
        }
        assert!(
            mismatches.is_empty(),
            "{} of {} vectors disagree with CPython:\n{}",
            mismatches.len(),
            cases.len(),
            mismatches.join("\n")
        );
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheme_is_case_sensitive_and_needs_the_space() {
        for header in [
            Some("basic YTpi"),
            Some("BASIC YTpi"),
            Some("bearer abc"),
            Some("Basic"),
            Some("BasicYTpi"),
            None,
        ] {
            assert_eq!(
                parse_authorization(header),
                Credentials::Absent,
                "header {header:?} must not be recognised"
            );
        }
    }

    #[test]
    fn basic_splits_on_the_first_colon_only() {
        // `YTpiOmM=` is "a:b:c".
        assert_eq!(
            parse_authorization(Some("Basic YTpiOmM=")),
            Credentials::Basic {
                username: "a".to_string(),
                password: "b:c".to_string()
            }
        );
        // No colon at all: partition gives (whole, "", "").
        assert_eq!(
            parse_authorization(Some("Basic YWJj")),
            Credentials::Basic {
                username: "abc".to_string(),
                password: String::new()
            }
        );
    }

    #[test]
    fn bearer_keeps_every_byte_after_the_space() {
        assert_eq!(
            parse_authorization(Some("Bearer a b c")),
            Credentials::Bearer("a b c".to_string())
        );
        assert_eq!(
            parse_authorization(Some("Bearer  two-spaces")),
            Credentials::Bearer(" two-spaces".to_string())
        );
    }

    #[test]
    fn malformed_payloads_are_rejected_without_panicking() {
        // `Basic **notbase64**` decodes to non-UTF-8 in Python -> False.
        assert_eq!(
            parse_authorization(Some("Basic **notbase64**")),
            Credentials::Malformed
        );
        // Valid base64 of bytes that are not UTF-8.
        assert_eq!(
            parse_authorization(Some("Basic /-_YQ==")),
            Credentials::Malformed
        );
    }

    #[test]
    fn python_b64decode_matches_the_measured_table() {
        let cases: &[(&str, Option<&[u8]>)] = &[
            ("YQ==", Some(b"a")),
            // 2 trailing characters without a pad is "Incorrect padding".
            ("YQ", None),
            ("YWJjZA", None),
            ("a", None),
            ("AAAAA", None),
            // A pad that cannot be part of the quad is skipped, not honoured...
            ("AB=C", None),
            // ...and `CD` then forms an unpadded 2-character tail, which fails;
            // `AB=CD` is the padded form and succeeds.
            ("AB=CD", Some(&[0x00, 0x10, 0x83])),
            ("A=A", None),
            ("AA=A", None),
            // A pad ends the stream: the rest of the string is ignored.
            ("YQ===", Some(b"a")),
            ("YQ==YQ==", Some(b"a")),
            ("YQ==extra", Some(b"a")),
            ("AAA=", Some(&[0x00, 0x00])),
            ("AA==", Some(&[0x00])),
            // Non-alphabet bytes are skipped, whitespace included.
            ("****YQ==", Some(b"a")),
            (" Y Q = = ", Some(b"a")),
            ("/-_YQ==", Some(&[0xfd, 0x84])),
            ("", Some(b"")),
            ("=", Some(b"")),
            ("====", Some(b"")),
            ("=YQ==", Some(b"a")),
            ("YWJjZA==", Some(b"abcd")),
        ];
        for (input, expected) in cases {
            assert_eq!(
                python_b64decode(input).as_deref(),
                *expected,
                "b64decode({input:?})"
            );
        }
    }

    #[test]
    fn round_trips_a_real_credential() {
        // base64("alice:s3cret")
        assert_eq!(
            parse_authorization(Some("Basic YWxpY2U6czNjcmV0")),
            Credentials::Basic {
                username: "alice".to_string(),
                password: "s3cret".to_string()
            }
        );
    }
}
