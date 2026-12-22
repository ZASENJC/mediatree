//! Byte-for-byte reproduction of Python's `json.dumps(..., ensure_ascii=False)`.
//!
//! `docs/rust-refactor/03-contracts.md` §1.2 makes this a hard requirement: the
//! JSON TEXT columns (`cast`, `crew`, `local_metadata`, `external_audio_tracks`,
//! `review_candidates`, `categories.movie_ids`) must be written exactly the way
//! the frozen Python backend writes them, or a downgrade to the Python image
//! would read subtly different text and the golden comparison would show
//! unexplained differences.
//!
//! The Python call this module reproduces is
//!
//! ```python
//! json.dumps(value, ensure_ascii=False)
//! ```
//!
//! which means, item by item:
//!
//! | aspect | Python | here |
//! |---|---|---|
//! | separators | `", "` and `": "` | [`SEPARATOR`] / `": "` |
//! | non-ASCII | written as UTF-8, never `\uXXXX` | written as-is |
//! | escaping | only `"` `\` and the C0 controls (`\b \f \n \r \t`, else `\u00XX`) | same |
//! | `None` / `True` / `False` | `null` / `true` / `false` | same |
//! | key order | insertion order, never sorted | caller's map order |
//! | float | `repr(float)` — shortest round-trip, `1.0` keeps `.0` | see [`write_float`] |
//! | dict key | only `str` keys; `int`/`bool`/`None` are coerced | [`Value`] only holds `String` keys |
//!
//! The float writer is the part that must not be approximated: Python prints
//! `repr(float)` decimal digits and switches to exponential notation outside
//! `1e-4 <= |x| < 1e16`, whereas Rust's `{}` prints the shortest round-trip
//! digits and *never* uses exponential notation. [`write_float`] therefore splits
//! the shortest round-trip digits out of `{:e}` and re-formats them with
//! Python's thresholds, which is exactly what `float_repr_style` does in CPython.

use std::fmt::Write as _;

/// The separator Python's default `json.dumps` puts between array items and
/// between object members.
///
/// It is `", "` — a comma **and a space**. This is the single most common way a
/// "compatible" writer silently stops being byte-compatible.
pub const SEPARATOR: &str = ", ";

/// A JSON value with the constrains of `json.dumps`' input.
///
/// Object keys are `String` (not arbitrary values) because Python only allows
/// `str` keys in the dictionaries that reach these columns; the coercion rules
/// for `int`/`bool`/`None` keys are documented but not modelled — a caller that
/// needs them should stringify before building the map.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `null`
    Null,
    /// `true` / `false`
    Bool(bool),
    /// An integer. Python serialises `int` without a decimal point.
    Int(i64),
    /// A float. Serialised with Python's `repr`, including the `.0` suffix.
    Float(f64),
    /// A string. Escaped, but never `ensure_ascii`-escaped.
    String(String),
    /// An array.
    Array(Vec<Value>),
    /// An object, in insertion order.
    ///
    /// `Vec` instead of a map because the order is part of the contract:
    /// `docs/rust-refactor/05-data-compat.md` §1 requires `local_metadata`'s key
    /// order to match the Python dict's insertion order, and Python's `dict`
    /// preserves insertion order.
    Object(Vec<(String, Value)>),
}

impl Value {
    /// Builds an object from anything that yields `(&str, Value)` pairs.
    #[must_use]
    pub fn object<I, K>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, Value)>,
        K: Into<String>,
    {
        Value::Object(pairs.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    /// Builds an array from anything that yields [`Value`]s.
    #[must_use]
    pub fn array<I>(items: I) -> Self
    where
        I: IntoIterator<Item = Value>,
    {
        Value::Array(items.into_iter().collect())
    }
}

impl Value {
    /// The integer when this is [`Value::Int`], or the exact integer value of a
    /// [`Value::Float`] with no fractional part (Python's `int(3.0) == 3`).
    ///
    /// Used where Python calls `int(...)` on a value that may arrive as either
    /// storage class, e.g. `int(movie.get("tmdb_episode"))`.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(number) => Some(*number),
            Value::Bool(flag) => Some(i64::from(*flag)),
            Value::Float(number) if number.fract() == 0.0 && number.is_finite() => {
                Some(number.trunc() as i64)
            }
            _ => None,
        }
    }

    /// The float when this is [`Value::Float`] or [`Value::Int`].
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(number) =>
            {
                #[allow(clippy::cast_precision_loss)]
                Some(*number as f64)
            }
            Value::Float(number) => Some(*number),
            _ => None,
        }
    }

    /// The string when this is [`Value::String`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    /// The boolean when this is [`Value::Bool`]; integers follow Python's
    /// `bool(0) is False`.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(flag) => Some(*flag),
            Value::Int(number) => Some(*number != 0),
            _ => None,
        }
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Value::String(value.to_owned())
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Value::String(value)
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Value::Bool(value)
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Value::Int(value)
    }
}

impl From<i32> for Value {
    fn from(value: i32) -> Self {
        Value::Int(i64::from(value))
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Value::Float(value)
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Self {
        match value {
            Some(inner) => inner.into(),
            None => Value::Null,
        }
    }
}

/// Serialises `value` exactly like `json.dumps(value, ensure_ascii=False)`.
///
/// Key order is the [`Value::Object`] order; nothing is sorted. Non-ASCII
/// characters are written as UTF-8.
///
/// # Example
///
/// ```
/// use mt_store::pyjson::{py_json_dumps, Value};
///
/// let value = Value::object([
///     ("b", Value::Int(1)),
///     ("a", Value::array([Value::Int(1), Value::Int(2)])),
///     ("c", Value::object([("z", Value::Null), ("y", Value::Bool(true))])),
/// ]);
/// assert_eq!(
///     py_json_dumps(&value),
///     r#"{"b": 1, "a": [1, 2], "c": {"z": null, "y": true}}"#
/// );
/// ```
#[must_use]
pub fn py_json_dumps(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
}

/// Serialises exactly like `json.dumps(value)`, which escapes everything outside
/// printable ASCII (`categories.movie_ids`, `scraper_plugins.supported_media_types`).
#[must_use]
pub fn py_json_dumps_ascii(value: &Value) -> String {
    let mut out = String::new();
    for character in py_json_dumps(value).chars() {
        if character < '\u{7f}' {
            out.push(character);
        } else {
            for unit in character.encode_utf16(&mut [0; 2]) {
                let _ = write!(out, "\\u{unit:04x}");
            }
        }
    }
    out
}

/// Serialises like `json.dumps(value, ensure_ascii=False, indent=2)`.
///
/// That is the form the B6 golden files use (`tools/golden/catalog_queries.py:
/// _canonical_json`), so tests comparing against them need it too. Python's
/// `indent` implies the separators `","` and `": "` — **without** the space
/// after the comma — which is why this is a separate writer and not a flag on
/// [`py_json_dumps`].
#[must_use]
pub fn py_json_dumps_indent2(value: &Value) -> String {
    let mut out = String::new();
    write_indented(&mut out, value, 0);
    out
}

fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Int(number) => {
            let _ = write!(out, "{number}");
        }
        Value::Float(number) => write_float(out, *number),
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(SEPARATOR);
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Value::Object(pairs) => {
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

fn write_indented(out: &mut String, value: &Value, depth: usize) {
    let pad = |out: &mut String, depth: usize| {
        out.push('\n');
        for _ in 0..depth {
            out.push_str("  ");
        }
    };
    match value {
        Value::Array(items) if !items.is_empty() => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                pad(out, depth + 1);
                write_indented(out, item, depth + 1);
            }
            pad(out, depth);
            out.push(']');
        }
        Value::Object(pairs) if !pairs.is_empty() => {
            out.push('{');
            for (index, (key, item)) in pairs.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                pad(out, depth + 1);
                write_string(out, key);
                out.push_str(": ");
                write_indented(out, item, depth + 1);
            }
            pad(out, depth);
            out.push('}');
        }
        other => write_value(out, other),
    }
}

/// Writes a Python string literal body with `ensure_ascii=False`.
///
/// The escape set is CPython's `ESCAPE` regex (`json/encoder.py`) —
/// `re.compile(r'[\x00-\x1f\\"\b\f\n\r\t]')` — plus the short forms:
///
/// - `"` → `\"` and `\` → `\\`,
/// - `\b \f \n \r \t` use their two-character short forms,
/// - every other C0 control (`0x00`-`0x1f`) → `\uXXXX` with lower-case hex.
///
/// Deliberately **not** escaped:
///
/// - `/` (Python leaves it alone),
/// - `DEL` (`0x7f`): `ESCAPE` stops at `0x1f`, so `ensure_ascii=False` emits a
///   raw DEL byte. `ensure_ascii=True` *would* escape it, but the contract is
///   the `False` variant. Verified against CPython 3.11:
///   `json.dumps("a\x7fb", ensure_ascii=False) == '"a\x7fb"'`.
/// - any non-ASCII character, which is what `ensure_ascii=False` means.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if (character as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", character as u32);
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

/// Writes CPython's `float.__repr__`.
///
/// The algorithm (`Python/pystrtod.c:format_float_short`, `float_repr_style`
/// `short`) is:
///
/// 1. take the **shortest** decimal string that round-trips (`repr` precision),
/// 2. decide the format from the decimal exponent `decpt` (position of the
///    decimal point):
///    - `-4 < decpt <= 16` → fixed notation (`0.0001` stays fixed, `1e-05` does
///      not; `1e15` stays fixed as `1000000000000000.0`, `1e16` becomes `1e+16`),
///    - otherwise → exponential with a **mandatory** sign on the exponent and at
///      least two exponent digits (`1e-05`, `1.5e+300`),
/// 3. keep the `.0` when the value is integral in fixed notation,
/// 4. write `inf`/`nan` as `Infinity`/`NaN` (and `-Infinity`/`NaN`).
///
/// Rust's `{}` differs on steps 2 and 3 (it never uses exponential notation and
/// drops the `.0`), so the digits are taken from `{:e}` — which is also
/// shortest-round-trip in Rust — and re-assembled here.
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
        // Covers -0.0 too: Python prints `-0.0`.
        out.push_str(if number.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        });
        return;
    }

    let negative = number < 0.0;
    // `{:e}` gives `d[.ddd]e<exp>` with the shortest round-trip digits.
    let scientific = format!("{:e}", number.abs());
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("`{:e}` always contains an exponent marker");
    let exponent: i32 = exponent.parse().expect("`{:e}` exponent is an integer");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let digit_count = i32::try_from(digits.len()).expect("digit count fits in i32");
    // `decpt` is Python's name for "how many digits are before the point":
    // value = 0.<digits> * 10^decpt.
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
    debug_assert!(digit_count > 0);
    if negative {
        out.push('-');
    }
    out.push_str(&body);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dumps(value: Value) -> String {
        py_json_dumps(&value)
    }

    #[test]
    fn separators_match_python_defaults() {
        assert_eq!(
            dumps(Value::array([Value::Int(1), Value::Int(2)])),
            "[1, 2]"
        );
        assert_eq!(
            dumps(Value::object([("a", Value::Int(1)), ("b", Value::Int(2))])),
            r#"{"a": 1, "b": 2}"#
        );
        assert_eq!(dumps(Value::Array(Vec::new())), "[]");
        assert_eq!(dumps(Value::Object(Vec::new())), "{}");
    }

    #[test]
    fn key_order_is_insertion_order_not_sorted() {
        let value = Value::object([
            ("b", Value::Int(1)),
            ("a", Value::array([Value::Int(1), Value::Int(2)])),
            (
                "c",
                Value::object([("z", Value::Null), ("y", Value::Bool(true))]),
            ),
        ]);
        assert_eq!(
            dumps(value),
            r#"{"b": 1, "a": [1, 2], "c": {"z": null, "y": true}}"#
        );
    }

    #[test]
    fn the_ascii_writer_escapes_like_python() {
        // json.dumps(["中", "\x7f", "😀", "a"])
        let value = Value::array(["中", "\u{7f}", "😀", "a"].map(Value::from));
        assert_eq!(
            py_json_dumps_ascii(&value),
            r#"["\u4e2d", "\u007f", "\ud83d\ude00", "a"]"#
        );
    }

    #[test]
    fn non_ascii_is_written_as_utf8() {
        assert_eq!(dumps(Value::from("中文")), "\"中文\"");
        assert_eq!(
            dumps(Value::object([("名字", Value::from("张三"))])),
            r#"{"名字": "张三"}"#
        );
    }

    #[test]
    fn escaping_matches_python() {
        // C0 controls use `\uXXXX`; DEL and `/` are emitted raw, because
        // CPython's ESCAPE regex is `[\x00-\x1f\\\\"\b\f\n\r\t]`.
        assert_eq!(
            dumps(Value::from("a\"b\\c\nd\te\u{1}f\u{7f}g")),
            "\"a\\\"b\\\\c\\nd\\te\\u0001f\u{7f}g\""
        );
        assert_eq!(dumps(Value::from("a/b")), "\"a/b\"");
        assert_eq!(dumps(Value::from("\u{0}")), r#""\u0000""#);
        assert_eq!(dumps(Value::from("\u{1f}")), r#""\u001f""#);
    }

    #[test]
    fn floats_match_python_repr() {
        let cases: &[(f64, &str)] = &[
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (4.5, "4.5"),
            (100.0, "100.0"),
            (0.1, "0.1"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1e17, "1e+17"),
            (0.0001, "0.0001"),
            (1e-5, "1e-05"),
            (1.5e300, "1.5e+300"),
            (2.5e-308, "2.5e-308"),
            (1.0 / 3.0, "0.3333333333333333"),
            (88.0, "88.0"),
            (855.0, "855.0"),
            (15.0, "15.0"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
            (f64::NAN, "NaN"),
        ];
        for (number, expected) in cases {
            let mut out = String::new();
            write_float(&mut out, *number);
            assert_eq!(&out, expected, "float {number:?}");
        }
    }
}
