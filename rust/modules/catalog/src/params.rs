//! FastAPI/pydantic-compatible parsing of `query` and `path` parameters.
//!
//! # Why this is not `str::parse`
//!
//! The A6 corpus (`fixtures/http-corpus/`) recorded the frozen Python backend, so
//! a coercion the Rust side refuses but pydantic accepts is a **415→422 change in
//! the opposite direction**: the corpus would catch it as a body difference. The
//! rules below were derived by probing `pydantic 2.13.4` / `fastapi 0.136.1`
//! directly (`TypeAdapter(int)` and `TypeAdapter(bool)`), one input class at a
//! time, and the cases that matter are pinned in this module's tests.
//!
//! ## `int`
//!
//! Accepted, in this order:
//!
//! 1. leading/trailing **Python** whitespace (that is `str.strip()`: `\t \n \v \f
//!    \r`, `\x20`, `\x85`, `\xa0`, `\u1680`, `\u2000..\u200a`, `\u2028`,
//!    `\u2029`, `\u202f`, `\u205f`, `\u3000` — **not** `\x1c..\x1f`, which
//!    `str.isspace()` says are whitespace but `str.strip()` leaves alone);
//! 2. `+` or `-`, once;
//! 3. a run of ASCII digits, where a single `_` may appear **between** two digits
//!    (`1_0` → 10, `_10` / `1__0` / `10_` rejected);
//! 4. optionally `.` followed by a run of `0` digits only (`5.0`, `5.00`, `10.000`
//!    accepted; `5.5`, `5.10`, `5.0e0`, `1.` rejected).
//!
//! Arbitrary precision is accepted (`9999999999999999999999999` is a valid
//! `int`), so the result cannot be an `i64`. The caller decides what an
//! out-of-range integer means; what matters here is that the *syntax* check
//! matches, because that is what decides 200-vs-422.
//!
//! ## `bool`
//!
//! A case-insensitive exact match against `true/t/yes/y/on/1` and
//! `false/f/no/n/off/0`. No whitespace, no abbreviations (`tr`), no `01`.
//!
//! # What the caller still has to do
//!
//! A missing parameter is *not* an error: FastAPI substitutes the default. An
//! **empty** value (`?limit=`) *is* an error, because the parameter is present
//! with the empty string. [`parse_int`] and [`parse_bool`] are given the raw
//! string either way, so their `""` branch is the "present but empty" branch and
//! it fails, which is what the corpus records.
//!
//! A repeated parameter takes the **last** value (Starlette's `QueryParams.get`);
//! [`crate::query::QueryParams::get`] implements that.

use contracts::error::ValidationError;
use serde_json::Value as JsonValue;

/// Pydantic's error kind for a failed `int` coercion.
pub const INT_PARSING: &str = "int_parsing";
/// Pydantic's message for a failed `int` coercion.
pub const INT_PARSING_MESSAGE: &str =
    "Input should be a valid integer, unable to parse string as an integer";
/// Pydantic's error kind for a failed `bool` coercion.
pub const BOOL_PARSING: &str = "bool_parsing";
/// Pydantic's message for a failed `bool` coercion.
pub const BOOL_PARSING_MESSAGE: &str = "Input should be a valid boolean, unable to interpret input";

/// Whether `character` is stripped by Python's `str.strip()`.
///
/// `str.isspace()` is **wider** than `str.strip()`: the four separators
/// `U+001C..U+001F` report as space but are not stripped, which is exactly why
/// this is a hand-written table instead of `char::is_whitespace`.
#[must_use]
pub fn is_python_strip_space(character: char) -> bool {
    matches!(
        character,
        '\u{9}'
            | '\u{a}'
            | '\u{b}'
            | '\u{c}'
            | '\u{d}'
            | '\u{20}'
            | '\u{85}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

fn trim(text: &str) -> &str {
    text.trim_matches(is_python_strip_space)
}

/// The integer value of a pydantic-style `int` parameter.
///
/// Returned as a decimal string so arbitrary precision survives; every call site
/// in this module either feeds SQLite a value that fits in `i64` or clamps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Integer {
    /// The literal digits after normalisation, e.g. `-12` from `" -1_2.00 "`.
    Exact(String),
    /// Too large for `i128`; the digit string is kept verbatim.
    Huge(String),
}

impl Integer {
    /// The value as an `i64`, saturating at the type's bounds.
    ///
    /// Python would pass the huge integer to SQLite, which raises
    /// `OverflowError: Python int too large to convert to SQLite INTEGER` and
    /// turns the request into a 500. Saturating is the closest behaviour that
    /// does not invent a new error shape; the corpus has no such case, and the
    /// `Huge` variant keeps the original text so a future card can decide
    /// deliberately. Recorded in `docs/rust-refactor/lanes/E/E1a.md`.
    #[must_use]
    pub fn to_i64_saturating(&self) -> i64 {
        match self {
            Integer::Exact(text) => text.parse::<i64>().unwrap_or({
                if text.starts_with('-') {
                    i64::MIN
                } else {
                    i64::MAX
                }
            }),
            Integer::Huge(text) => {
                if text.starts_with('-') {
                    i64::MIN
                } else {
                    i64::MAX
                }
            }
        }
    }

    /// The normalised decimal text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Integer::Exact(text) | Integer::Huge(text) => text,
        }
    }
}

/// `TypeAdapter(int).validate_python(raw)` for the string inputs a query can carry.
///
/// `None` means pydantic would raise `int_parsing`; the caller builds the
/// [`ValidationError`] because only it knows the parameter's `loc`.
#[must_use]
pub fn parse_int(raw: &str) -> Option<Integer> {
    let text = trim(raw);
    let mut characters = text.chars().peekable();

    let negative = match characters.peek() {
        Some('+') => {
            characters.next();
            false
        }
        Some('-') => {
            characters.next();
            true
        }
        _ => false,
    };

    let mut digits = String::new();
    let mut pending_underscore = false;
    while let Some(character) = characters.peek().copied() {
        if character.is_ascii_digit() {
            if pending_underscore {
                // A trailing `_` before `.` is illegal; a `_` between digits is not.
                pending_underscore = false;
            }
            digits.push(character);
            characters.next();
        } else if character == '_' {
            // `_` is only legal between two digits, so it must be followed by one
            // and must not be the first character of the digit run.
            if digits.is_empty() || pending_underscore {
                return None;
            }
            pending_underscore = true;
            characters.next();
        } else {
            break;
        }
    }
    if digits.is_empty() || pending_underscore {
        return None;
    }

    // Optional `.` + a run of zeros (pydantic accepts `5.0`, `5.00`, `+5.000`).
    if characters.peek() == Some(&'.') {
        characters.next();
        let mut zeros = 0_usize;
        while let Some('0') = characters.peek().copied() {
            zeros += 1;
            characters.next();
        }
        if zeros == 0 {
            return None;
        }
    }

    if characters.next().is_some() {
        return None;
    }

    // `int("-0") == 0`, and pydantic reports `0`; keeping the sign would only make
    // the normalised text confusing for a value SQLite treats as zero anyway.
    let all_zero = digits.bytes().all(|byte| byte == b'0');
    let sign = if negative && !all_zero { "-" } else { "" };
    let text = format!("{sign}{digits}");
    if text.parse::<i128>().is_ok() {
        Some(Integer::Exact(text))
    } else {
        Some(Integer::Huge(text))
    }
}

/// `TypeAdapter(bool).validate_python(raw)`.
#[must_use]
pub fn parse_bool(raw: &str) -> Option<bool> {
    // Deliberately no trim: pydantic rejects `" true "` and `"1 "`.
    match raw.to_ascii_lowercase().as_str() {
        "true" | "t" | "yes" | "y" | "on" | "1" => Some(true),
        "false" | "f" | "no" | "n" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// The `int_parsing` envelope entry for `location` (e.g. `["query", "limit"]`).
#[must_use]
pub fn int_error(location: &[&str], raw: &str) -> ValidationError {
    ValidationError {
        kind: INT_PARSING.to_owned(),
        loc: location.iter().map(|part| (*part).to_owned()).collect(),
        msg: INT_PARSING_MESSAGE.to_owned(),
        input: JsonValue::String(raw.to_owned()),
    }
}

/// The `bool_parsing` envelope entry for `include_movies`.
#[must_use]
pub fn bool_error(location: &[&str], raw: &str) -> ValidationError {
    ValidationError {
        kind: BOOL_PARSING.to_owned(),
        loc: location.iter().map(|part| (*part).to_owned()).collect(),
        msg: BOOL_PARSING_MESSAGE.to_owned(),
        input: JsonValue::String(raw.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(raw: &str) -> Option<String> {
        parse_int(raw).map(|value| value.as_str().to_owned())
    }

    #[test]
    fn plain_integers() {
        assert_eq!(int("5").as_deref(), Some("5"));
        assert_eq!(int("0").as_deref(), Some("0"));
        assert_eq!(int("-5").as_deref(), Some("-5"));
        assert_eq!(int("+5").as_deref(), Some("5"));
        assert_eq!(int("-0").as_deref(), Some("0"));
    }

    #[test]
    fn python_whitespace_is_stripped() {
        for raw in [" 5 ", "\t5\t", "\n5\r", "\u{3000}5", "\u{a0}5\u{a0}"] {
            assert_eq!(int(raw).as_deref(), Some("5"), "{raw:?} must parse");
        }
        // `str.isspace()` says these are spaces but `str.strip()` disagrees.
        for raw in ["\u{1c}5", "5\u{1c}"] {
            assert_eq!(int(raw), None, "{raw:?} must be rejected");
        }
    }

    #[test]
    fn underscore_separators() {
        assert_eq!(int("1_0").as_deref(), Some("10"));
        assert_eq!(int("1_0.0").as_deref(), Some("10"));
        assert_eq!(int("1_000").as_deref(), Some("1000"));
        for raw in ["_10", "1__0", "10_", "1_", "5.0_0", "1_.0"] {
            assert_eq!(int(raw), None, "{raw:?} must be rejected");
        }
    }

    #[test]
    fn trailing_zero_fractions_only() {
        for raw in ["5.0", "5.00", "10.000", "007.0", "-5.0", "+5.0", "0.0"] {
            assert!(int(raw).is_some(), "{raw:?} must parse");
        }
        assert_eq!(int("5.0").as_deref(), Some("5"));
        assert_eq!(int("-5.00").as_deref(), Some("-5"));
        assert_eq!(int("10.000").as_deref(), Some("10"));
        for raw in ["5.5", "5.10", "5.0001", "1.", ".5", "5.0e0", "1e3", "0x10"] {
            assert_eq!(int(raw), None, "{raw:?} must be rejected");
        }
    }

    #[test]
    fn empty_and_garbage() {
        for raw in [
            "", " ", "+", "-", ".", "abc", "5,0", "+-5", "５", "NaN", "inf",
        ] {
            assert_eq!(int(raw), None, "{raw:?} must be rejected");
        }
    }

    #[test]
    fn arbitrary_precision_survives() {
        let parsed = parse_int("9999999999999999999999999").expect("valid int");
        assert_eq!(parsed.as_str(), "9999999999999999999999999");
        assert_eq!(parsed.to_i64_saturating(), i64::MAX);
        assert_eq!(
            parse_int("-9999999999999999999999999")
                .expect("valid int")
                .to_i64_saturating(),
            i64::MIN
        );
        assert_eq!(parse_int("50").expect("valid").to_i64_saturating(), 50);
    }

    #[test]
    fn booleans() {
        for raw in ["true", "TRUE", "True", "t", "yes", "Y", "on", "1"] {
            assert_eq!(parse_bool(raw), Some(true), "{raw:?}");
        }
        for raw in ["false", "F", "no", "n", "off", "0"] {
            assert_eq!(parse_bool(raw), Some(false), "{raw:?}");
        }
        for raw in ["", " ", " true ", "1 ", "zzz", "2", "01", "tr", "TRUE!"] {
            assert_eq!(parse_bool(raw), None, "{raw:?} must be rejected");
        }
    }

    #[test]
    fn error_shapes_match_fastapi() {
        let error = int_error(&["query", "limit"], "abc");
        assert_eq!(error.kind, "int_parsing");
        assert_eq!(error.loc, ["query", "limit"]);
        assert_eq!(error.msg, INT_PARSING_MESSAGE);
        assert_eq!(error.input, JsonValue::String("abc".to_owned()));

        let error = bool_error(&["query", "include_movies"], "zzz");
        assert_eq!(error.kind, "bool_parsing");
        assert_eq!(error.loc, ["query", "include_movies"]);
        assert_eq!(error.msg, BOOL_PARSING_MESSAGE);
    }
}
