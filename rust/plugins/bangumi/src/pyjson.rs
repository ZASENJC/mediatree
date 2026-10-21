//! `json.dumps(value, ensure_ascii=False)` - the byte format of every JSON TEXT
//! column and, for this plugin, of `apply-fields.scraper-raw`.
//!
//! # Why the plugin carries its own writer
//!
//! `03-contracts.md` §1.2 makes `mt-store::py_json_dumps` the single writer of
//! that format, and this plugin uses it **when it is available**. A Wasm component
//! cannot link `rusqlite`, though: `mt-store` compiles SQLite (allocation, file
//! I/O, C FFI) and refuses to build for `wasm32-wasip1`, so a plugin that depended
//! on it unconditionally could not be compiled to the target ADR-008 requires.
//!
//! This module therefore reproduces the same algorithm with no dependencies at
//! all: shortest round-trip float digits, Python's fixed-vs-exponential
//! thresholds, `", "` / `": "` separators, and Python's string escaping
//! (control characters as `\uXXXX`, everything else literal because
//! `ensure_ascii=False`). `tests/pyjson_parity.rs` pins it against recorded
//! CPython 3.11 output *and* against `mt_store::py_json_dumps` on the real
//! recorded payloads, so the two agree where both can run. When E6/C7 ships a
//! `mt-*` crate that is Wasm-clean, this module becomes a thin wrapper around it;
//! until then it is the only implementation a Wasm plugin can reach.
//!
//! # Value model
//!
//! ```rust
//! # use plugin_bangumi::pyjson::{py_json_dumps, Json};
//! let value = Json::object([("b", Json::Int(1)), ("a", Json::Array(vec![Json::Null]))]);
//! assert_eq!(py_json_dumps(&value), r#"{"b": 1, "a": [null]}"#);
//! ```

use std::fmt::Write as _;

/// A JSON value with the value model of `json.dumps`' input.
///
/// Objects keep **insertion order** because Python's `dict` does and
/// `05-data-compat.md` §1 requires the column to reproduce it.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    /// `null`
    Null,
    /// `true` / `false`
    Bool(bool),
    /// An integer; Python serialises `int` without a decimal point.
    Int(i64),
    /// A float; serialised with `float.__repr__` digits (including a `.0` suffix).
    Float(f64),
    /// A string; escaped like Python's `json.dumps` with `ensure_ascii=False`.
    String(String),
    /// An array.
    Array(Vec<Json>),
    /// An object in insertion order (a `Vec`, not a map: order is the contract).
    Object(Vec<(String, Json)>),
}

impl Json {
    /// Builds an object from `(key, value)` pairs, keeping their order.
    pub fn object<I, K>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, Json)>,
        K: Into<String>,
    {
        Json::Object(
            pairs
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        )
    }

    /// The string value, if this is a [`Json::String`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(text) => Some(text),
            _ => None,
        }
    }

    /// The object member `key`, if this is a [`Json::Object`].
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(pairs) => pairs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// The integer value of a [`Json::Int`], or of an integral [`Json::Float`]
    /// (`json.loads("1.0")` is a float in Python, but `int(1.0) == 1`).
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(number) => Some(*number),
            Json::Bool(flag) => Some(i64::from(*flag)),
            Json::Float(number) if number.is_finite() && number.fract() == 0.0 => {
                Some(*number as i64)
            }
            _ => None,
        }
    }

    /// The value as `f64` when it is a number.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Int(number) => Some(*number as f64),
            Json::Float(number) => Some(*number),
            _ => None,
        }
    }

    /// The array items, if this is a [`Json::Array`].
    #[must_use]
    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }
}

/// Appends one value without the surrounding call, so a caller that needs a
/// different container shape (the tests' `sort_keys` canonical form) can reuse the
/// scalar and string writers instead of duplicating CPython's rules.
pub fn py_json_dumps_into(out: &mut String, value: &Json) {
    write_value(out, value);
}

/// `json.dumps(value, ensure_ascii=False)`.
#[must_use]
pub fn py_json_dumps(value: &Json) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
}

const SEPARATOR: &str = ", ";

fn write_value(out: &mut String, value: &Json) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Int(number) => {
            let _ = write!(out, "{number}");
        }
        Json::Float(number) => write_float(out, *number),
        Json::String(text) => write_string(out, text),
        Json::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(SEPARATOR);
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Json::Object(pairs) => {
            out.push('{');
            for (index, (key, item)) in pairs.iter().enumerate() {
                if index > 0 {
                    out.push_str(SEPARATOR);
                }
                write_string(out, key);
                out.push_str(": ");
                write_value(out, item);
            }
            out.push('}');
        }
    }
}

/// CPython's `float.__repr__`.
///
/// The rule (`Python/pystrtod.c:format_float_short`, `float_repr_style = short`):
/// take the **shortest** decimal string that round-trips, then choose the layout
/// from the decimal exponent `decpt` (the number of digits before the point):
///
/// * `-4 < decpt <= 16` → fixed notation, keeping a `.0` when integral;
/// * otherwise → exponential with a mandatory sign and at least two exponent
///   digits (`1e+16`, `1e-05`, `1.5e+300`).
///
/// Rust's `{}` never uses exponential notation and drops `.0`, so the digits are
/// taken from `{:e}` (also shortest round-trip in Rust) and re-assembled here.
/// This is the same algorithm as `mt_store::pyjson::write_float`; keeping them
/// equal is what `tests/pyjson_parity.rs` pins against the real payloads.
pub fn write_float(out: &mut String, number: f64) {
    if number.is_nan() {
        out.push_str("NaN");
        return;
    }
    if number.is_infinite() {
        out.push_str(if number > 0.0 {
            "Infinity"
        } else {
            "-Infinity"
        });
        return;
    }
    if number == 0.0 {
        out.push_str(if number.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        });
        return;
    }

    let negative = number < 0.0;
    let scientific = format!("{:e}", number.abs());
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("`{:e}` always contains an exponent marker");
    let exponent: i32 = exponent.parse().expect("`{:e}` exponent is an integer");
    let digits: String = mantissa.chars().filter(|ch| *ch != '.').collect();
    let digit_count = i32::try_from(digits.len()).expect("digit count fits in i32");
    let decpt = exponent + 1;

    let mut body = String::new();
    if decpt <= -4 || decpt > 16 {
        body.push_str(&digits[..1]);
        if digits.len() > 1 {
            body.push('.');
            body.push_str(&digits[1..]);
        }
        body.push('e');
        let sign = if decpt - 1 < 0 { '-' } else { '+' };
        let magnitude = (decpt - 1).unsigned_abs();
        body.push(sign);
        if magnitude < 10 {
            body.push('0');
        }
        let _ = write!(body, "{magnitude}");
    } else if decpt <= 0 {
        body.push_str("0.");
        for _ in 0..(-decpt) {
            body.push('0');
        }
        body.push_str(&digits);
    } else {
        let decpt = usize::try_from(decpt).expect("decpt is positive here");
        if decpt >= digits.len() {
            body.push_str(&digits);
            for _ in digits.len()..decpt {
                body.push('0');
            }
            body.push_str(".0");
        } else {
            body.push_str(&digits[..decpt]);
            body.push('.');
            body.push_str(&digits[decpt..]);
        }
    }
    let _ = digit_count; // documented invariant; the value is not needed further
    if negative {
        out.push('-');
    }
    out.push_str(&body);
}

/// CPython's `json.dumps` string escaping with `ensure_ascii=False`.
///
/// Only the characters Python escapes are escaped: the seven short forms
/// (`\"`, `\\`, `\b`, `\f`, `\n`, `\r`, `\t`) and every other code point below
/// U+0020 as `\u00XX`. `\u007f`, `U+0080` and above are written literally, which
/// is what `ensure_ascii=False` means - a detail that a "safe" writer which also
/// escapes DEL would get wrong.
pub fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded CPython 3.11.15 `repr(float)`, including both thresholds.
    #[test]
    fn floats_match_cpython_repr() {
        for (value, expected) in [
            (0.0_f64, "0.0"),
            (-0.0_f64, "-0.0"),
            (1.0, "1.0"),
            (100.0, "100.0"),
            (8.3, "8.3"),
            (2.5, "2.5"),
            (std::f64::consts::PI, "3.141592653589793"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1e-4, "0.0001"),
            (1e-5, "1e-05"),
            (1.5e300, "1.5e+300"),
            (1234567890123456.0, "1234567890123456.0"),
            (12345678901234567.0, "1.2345678901234568e+16"),
            (1.0 / 3.0, "0.3333333333333333"),
        ] {
            let mut out = String::new();
            write_float(&mut out, value);
            assert_eq!(out, expected, "write_float({value:?})");
        }
    }

    #[test]
    fn strings_use_pythons_escape_set() {
        let mut out = String::new();
        write_string(&mut out, "a/b\"c\\d\u{7f}\u{80}é\u{2028}");
        // Recorded CPython: `json.dumps(..., ensure_ascii=False)`.
        assert_eq!(out, "\"a/b\\\"c\\\\d\u{7f}\u{80}é\u{2028}\"");
    }

    #[test]
    fn control_characters_use_lowercase_hex_escapes() {
        let mut out = String::new();
        write_string(&mut out, "\u{0}\u{b}\u{1f}");
        assert_eq!(out, "\"\\u0000\\u000b\\u001f\"");
    }

    #[test]
    fn object_keeps_insertion_order_and_uses_python_separators() {
        let value = Json::object([
            ("b", Json::Int(1)),
            ("a", Json::Array(vec![Json::Int(1), Json::Int(2)])),
            (
                "c",
                Json::object([("z", Json::Null), ("y", Json::Bool(true))]),
            ),
        ]);
        assert_eq!(
            py_json_dumps(&value),
            r#"{"b": 1, "a": [1, 2], "c": {"z": null, "y": true}}"#
        );
    }
}
