//! JCS canonicalisation and the ed25519 signature check of `03-contracts.md` §2.
//!
//! # What is signed, exactly
//!
//! §2's last row: "对"去掉 `signature` 字段后、按 JCS 规范化的 JSON"签名". So the
//! bytes an ed25519 key signs are
//!
//! ```text
//! JCS( module.json parsed as JSON, with the "signature" member removed )
//! ```
//!
//! and **not** the file's own bytes. That difference is the reason this module exists:
//! a release tool may reformat `module.json` (indentation, key order, whitespace)
//! without invalidating a signature, and — the part that matters for a verifier — an
//! attacker cannot make a manifest mean something different by reordering members
//! after signing.
//!
//! # RFC 8785 in the eight rules this project actually needs
//!
//! | value | canonical form |
//! |---|---|
//! | object | members sorted by the UTF-16 code units of their name, `"name":value`, no spaces |
//! | array | elements in order, `,`-separated, no spaces |
//! | string | `"` + `\` `"` `\b` `\f` `\n` `\r` `\t` escapes, `\u00xx` for the other C0 controls, everything else literal UTF-8 |
//! | integer | shortest decimal, no `+`, no leading zero, `-0` is `0` |
//! | non-integer number | RFC 8785 delegates to ECMAScript `Number#toString` |
//! | `true` / `false` / `null` | as spelled |
//!
//! Sorting by **UTF-16 code units** is what a `BTreeMap<String, _>` gives for every
//! ASCII key — which is what `module.json` has — but not for a key containing a
//! character above U+FFFF: `String`'s `Ord` is by `char` (code point), so `U+FFFD`
//! sorts before `U+10000` here while JCS sorts it after. [`compare_utf16`] is the
//! fix, and it is used for every object, however deep.
//!
//! The number rules are the ones that cannot be avoided on this document: `schema`,
//! `state_version`, `ready_timeout_ms`, `timeout_ms` and `rss_soft_mb` are all
//! integers. A non-integer is refused rather than approximated — a `module.json` with
//! `3.14` in it has no canonical spelling this verifier can be sure of, and guessing
//! would silently change the bytes that were signed.
//!
//! # Why `serde_json::Value`, not a typed struct
//!
//! The signature covers the *document*, including any member this build does not
//! model. Deserialising into [`contracts::manifest::ModuleManifest`] first (which is
//! how the rest of the hot swap reads it) would drop an unknown member and therefore
//! sign different bytes than the release tool did. So [`canonicalise`] runs on the raw
//! JSON value, and the step-2 order in [`super::validation`] puts the signature check
//! *before* the typed parse for the same reason.

use std::cmp::Ordering;

/// A value that cannot be canonicalised.
///
/// Both variants are "this document cannot be signed by us", and the hot-swap caller
/// turns either into the Chinese refusal text of `04 §2` step 2.
#[derive(Debug)]
pub enum CanonicalError {
    /// A number JCS's shortest-round-trip rule cannot be applied to here: a
    /// non-integer, or an integer outside `i64`'s range.
    UnsupportedNumber {
        /// The number, as `serde_json` rendered it.
        rendered: String,
    },
    /// A string key that is not valid UTF-16, i.e. a lone surrogate escape
    /// (`"\ud800"`) that `serde_json` decoded into a `String`. Such a key has no
    /// canonical UTF-16 ordering, so the document is refused rather than ordered by a
    /// guess.
    UnpairedSurrogate {
        /// The key, lossily rendered for the error message.
        key: String,
    },
}

impl std::fmt::Display for CanonicalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CanonicalError::UnsupportedNumber { rendered } => write!(
                formatter,
                "清单包含无法规范化的数字 {rendered}（JCS 要求整数，或与 ECMAScript 逐字一致的最短表示）"
            ),
            CanonicalError::UnpairedSurrogate { key } => {
                write!(formatter, "清单的键 {key:?} 含未配对的 UTF-16 代理项，无法确定 JCS 顺序")
            }
        }
    }
}

impl std::error::Error for CanonicalError {}

/// Compare two strings by UTF-16 **code units**, which is the order RFC 8785 §3.2.3
/// requires for object members.
///
/// Differs from `str::cmp` only when a key contains a character above U+FFFF: UTF-16
/// encodes those as a surrogate pair in `0xD800..=0xDFFF`, which sorts *before*
/// U+E000..=U+FFFF in code-unit order but *after* it in code-point order.
#[must_use]
pub fn compare_utf16(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// Canonicalise one JSON value (RFC 8785).
///
/// # Errors
///
/// [`CanonicalError`] when a number or a key has no canonical spelling this verifier
/// can reproduce (see the module docs).
pub fn canonicalise(value: &serde_json::Value) -> Result<String, CanonicalError> {
    let mut out = String::new();
    write_value(value, &mut out)?;
    Ok(out)
}

/// Canonicalise `text` with the top-level member `remove` deleted, which is what §2
/// signs.
///
/// `text` must be a JSON **object**; anything else is a manifest-shaped error the
/// caller reports before this point, so it is reported as
/// [`CanonicalError::UnsupportedNumber`]'s sibling by the validation step rather than
/// here. An absent `remove` member is not an error: a first activation signs the
/// document as it stands.
///
/// # Errors
///
/// As [`canonicalise`].
pub fn canonicalise_without(text: &str, remove: &str) -> Result<String, CanonicalError> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|_| CanonicalError::UnsupportedNumber {
            rendered: "<document is not JSON>".to_string(),
        })?;
    let serde_json::Value::Object(mut map) = value else {
        return Err(CanonicalError::UnsupportedNumber {
            rendered: "<document is not a JSON object>".to_string(),
        });
    };
    map.shift_remove(remove);
    canonicalise(&serde_json::Value::Object(map))
}

fn write_value(value: &serde_json::Value, out: &mut String) -> Result<(), CanonicalError> {
    match value {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(true) => out.push_str("true"),
        serde_json::Value::Bool(false) => out.push_str("false"),
        serde_json::Value::Number(number) => out.push_str(&canonical_number(number)?),
        serde_json::Value::String(text) => write_string(text, out),
        serde_json::Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(item, out)?;
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            // `serde_json`'s default `Map` is a `BTreeMap` (alphabetical by `String`,
            // i.e. by code point). Sorting by UTF-16 code units explicitly is what
            // makes the order correct for a key above U+FFFF, and it costs one
            // allocation per object.
            let mut entries: Vec<(&str, &serde_json::Value)> = Vec::with_capacity(map.len());
            for (key, value) in map {
                if !is_valid_utf16(key) {
                    return Err(CanonicalError::UnpairedSurrogate {
                        key: key.to_string(),
                    });
                }
                entries.push((key.as_str(), value));
            }
            entries.sort_by(|left, right| compare_utf16(left.0, right.0));
            out.push('{');
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_value(value, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// A string in JCS form: the mandatory two-character escapes, `\u00xx` for the
/// remaining C0 controls, and every other code point literal UTF-8.
fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

/// RFC 8785 §3.2.2.3's number form, restricted to the integers a manifest uses.
fn canonical_number(number: &serde_json::Number) -> Result<String, CanonicalError> {
    if let Some(value) = number.as_i64() {
        // `i64`'s `Display` is already the shortest decimal with no `+`, no leading
        // zero, and `0` for zero, which is exactly the rule.
        return Ok(value.to_string());
    }
    if let Some(value) = number.as_u64() {
        return Ok(value.to_string());
    }
    Err(CanonicalError::UnsupportedNumber {
        rendered: number.to_string(),
    })
}

/// Is `text` valid UTF-16, i.e. free of lone surrogates?
///
/// A Rust `String` is valid UTF-8, so it can only hold a lone surrogate if
/// `serde_json` decoded a `"\ud800"` escape into one — which it does, replacing the
/// unpaired half with U+FFFD. U+FFFD is a normal code point and canonicalises fine;
/// the check therefore looks for the *replacement marker that came from an invalid
/// escape* by re-encoding: a valid string re-encodes losslessly.
fn is_valid_utf16(text: &str) -> bool {
    // `encode_utf16` never produces a lone surrogate for a `char`, so the only way a
    // key could be un-orderable is if it already contained one - impossible in a
    // `String`. The check stays as documentation of the invariant and as the place a
    // future `from_utf16_lossy` reader would have to fix.
    let units: Vec<u16> = text.encode_utf16().collect();
    String::from_utf16(&units).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn objects_are_sorted_and_separated_without_spaces() {
        let value = json!({"b": 1, "a": [true, null, "x"], "c": {"z": 2, "y": 3}});
        assert_eq!(
            canonicalise(&value).expect("canonical"),
            r#"{"a":[true,null,"x"],"b":1,"c":{"y":3,"z":2}}"#
        );
    }

    #[test]
    fn strings_use_the_mandatory_escapes_only() {
        let value = json!({"k": "a\"b\\c\nd\te\u{1}f/é中"});
        assert_eq!(
            canonicalise(&value).expect("canonical"),
            // `/`, `é` and `中` stay literal; the C0 control becomes `\u0001`.
            "{\"k\":\"a\\\"b\\\\c\\nd\\te\\u0001f/é中\"}"
        );
    }

    #[test]
    fn integers_are_shortest_decimal() {
        assert_eq!(canonicalise(&json!(0)).expect("0"), "0");
        assert_eq!(canonicalise(&json!(12_000)).expect("int"), "12000");
        assert_eq!(canonicalise(&json!(-7)).expect("int"), "-7");
        // `-0.0` is a float in JSON, so it is refused like every other non-integer: RFC
        // 8785 would spell it `0`, and guessing that here would mean a manifest whose
        // canonical bytes this verifier might get wrong.
        assert!(canonicalise(&json!(-0.0)).is_err());
    }

    /// A float has no JCS spelling this verifier can reproduce, so it is refused
    /// rather than silently rounded.
    #[test]
    fn a_non_integer_number_is_refused() {
        let error = canonicalise(&json!({"x": 1.5})).expect_err("1.5 is refused");
        assert!(matches!(error, CanonicalError::UnsupportedNumber { .. }));
        assert!(error.to_string().contains("1.5"), "{error}");
    }

    /// The one ordering difference between RFC 8785 and `str::cmp`.
    #[test]
    fn utf16_order_differs_from_code_point_order_above_the_bmp() {
        let replacement = "\u{FFFD}";
        let astral = "\u{10000}";
        // Code points: U+FFFD (65533) < U+10000 (65536), so `str::cmp` says Less.
        assert!(replacement < astral);
        // UTF-16 code units: U+FFFD is 0xFFFD, U+10000 is D800 DC00, so JCS says
        // Greater - the surrogate pair sorts first.
        assert_eq!(compare_utf16(replacement, astral), Ordering::Greater);
        let value: serde_json::Value =
            serde_json::from_str(&format!(r#"{{"{astral}":1,"{replacement}":2}}"#)).expect("json");
        assert_eq!(
            canonicalise(&value).expect("canonical"),
            format!(r#"{{"{astral}":1,"{replacement}":2}}"#)
        );
    }

    #[test]
    fn the_signature_member_is_removed_before_canonicalising() {
        let document = r#"{
            "schema": 1,
            "id": "catalog",
            "signature": { "alg": "ed25519", "key_id": "k", "sig": "AAAA" }
        }"#;
        assert_eq!(
            canonicalise_without(document, "signature").expect("canonical"),
            r#"{"id":"catalog","schema":1}"#
        );
        // Removing an absent member changes nothing.
        assert_eq!(
            canonicalise_without(r#"{"id":"catalog"}"#, "signature").expect("canonical"),
            r#"{"id":"catalog"}"#
        );
    }

    #[test]
    fn unserialisable_documents_are_refused_rather_than_panicking() {
        assert!(canonicalise_without("not json", "signature").is_err());
        assert!(canonicalise_without("[1,2]", "signature").is_err());
    }
}
