//! A small JSON reader that keeps Python's value shapes and key order.
//!
//! Java-free (no `serde_json`) on purpose: adding a dependency would edit
//! `rust/Cargo.lock`, which is C lane-owned (06-collaboration red line 1), and
//! D2 is not allowed to change it. The grammar is RFC 8259; the *value* model
//! matches [`crate::pyjson::Value`]:
//!
//! - an object keeps its **insertion order** (Python's `dict` does, and
//!   `json.dumps` then reproduces that order — `05-data-compat.md` §1 requires
//!   it for `local_metadata`);
//! - `1` becomes [`crate::pyjson::Value::Int`], `1.0` and `1e3` become
//!   [`crate::pyjson::Value::Float`], because `json.loads("1.0")` is a `float`
//!   in Python and re-dumping it must print `1.0`;
//! - duplicate keys keep the **last** value at the **first** position, which is
//!   what `json.loads` does through `dict.__setitem__`.
//!
//! Errors are [`ParseError`] with a byte offset; callers in the query layer
//! swallow them exactly like Python's `except (json.JSONDecodeError, TypeError)`
//! blocks do, so the message only matters for tests and logs.
//!
//! # `Infinity`, `-Infinity` and `NaN`
//!
//! Python's `json` module is **not** strict RFC 8259: `json.dumps(float("inf"))`
//! writes `Infinity`, and `json.loads` reads `NaN`, `Infinity` and `-Infinity`
//! back (documented behaviour, `json.loads` docstring). This reader accepts the
//! same three tokens so a value Python wrote can be read back, even though no
//! MediaTree column is expected to contain one.

use crate::pyjson::Value;

/// Why a JSON document could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Byte offset of the problem.
    pub offset: usize,
    /// What was wrong.
    pub kind: ParseErrorKind,
}

/// The specific problem found by [`parse_json`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseErrorKind {
    /// The document ended in the middle of a value.
    UnexpectedEnd,
    /// A character that cannot start a value here.
    UnexpectedCharacter(char),
    /// A literal (`true`/`false`/`null`) was misspelled or truncated.
    InvalidLiteral,
    /// A string was not terminated.
    UnterminatedString,
    /// A `\u` escape was malformed.
    InvalidEscape,
    /// A number had no digits.
    InvalidNumber,
    /// Trailing bytes after the top-level value.
    TrailingData,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "JSON parse error at byte {}: {:?}",
            self.offset, self.kind
        )
    }
}

impl std::error::Error for ParseError {}

/// Parses one JSON document.
///
/// # Errors
///
/// Returns [`ParseError`] for malformed input. Trailing whitespace is allowed,
/// trailing data is not (Python's `json.loads` behaves the same way).
pub fn parse_json(text: &str) -> Result<Value, ParseError> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        position: 0,
    };
    parser.skip_whitespace();
    let value = parser.parse_value()?;
    parser.skip_whitespace();
    if parser.position != parser.bytes.len() {
        return Err(parser.error(ParseErrorKind::TrailingData));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl Parser<'_> {
    fn error(&self, kind: ParseErrorKind) -> ParseError {
        ParseError {
            offset: self.position,
            kind,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.position).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.position += 1;
        Some(byte)
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.position += 1;
        }
    }

    fn expect_literal(&mut self, literal: &str, value: Value) -> Result<Value, ParseError> {
        for expected in literal.bytes() {
            match self.bump() {
                Some(actual) if actual == expected => {}
                Some(_) => return Err(self.error(ParseErrorKind::InvalidLiteral)),
                None => return Err(self.error(ParseErrorKind::UnexpectedEnd)),
            }
        }
        Ok(value)
    }

    fn parse_value(&mut self) -> Result<Value, ParseError> {
        match self.peek() {
            None => Err(self.error(ParseErrorKind::UnexpectedEnd)),
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => Ok(Value::String(self.parse_string()?)),
            Some(b't') => self.expect_literal("true", Value::Bool(true)),
            Some(b'f') => self.expect_literal("false", Value::Bool(false)),
            Some(b'n') => self.expect_literal("null", Value::Null),
            // Non-standard but Python-compatible, see the module docs.
            Some(b'N') => self.expect_literal("NaN", Value::Float(f64::NAN)),
            Some(b'I') => self.expect_literal("Infinity", Value::Float(f64::INFINITY)),
            Some(b'-') if self.bytes.get(self.position + 1) == Some(&b'I') => {
                // `-Infinity`
                self.position += 1;
                self.expect_literal("Infinity", Value::Float(f64::NEG_INFINITY))
            }
            Some(byte) if byte == b'-' || byte.is_ascii_digit() => self.parse_number(),
            Some(byte) => Err(self.error(ParseErrorKind::UnexpectedCharacter(byte as char))),
        }
    }

    fn parse_object(&mut self) -> Result<Value, ParseError> {
        self.position += 1; // '{'
        let mut pairs: Vec<(String, Value)> = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.position += 1;
            return Ok(Value::Object(pairs));
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'"') {
                return match self.peek() {
                    None => Err(self.error(ParseErrorKind::UnexpectedEnd)),
                    Some(byte) => {
                        Err(self.error(ParseErrorKind::UnexpectedCharacter(byte as char)))
                    }
                };
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            if self.bump() != Some(b':') {
                return Err(self.error(ParseErrorKind::UnexpectedCharacter(':')));
            }
            self.skip_whitespace();
            let value = self.parse_value()?;
            match pairs.iter_mut().find(|(existing, _)| *existing == key) {
                Some(slot) => slot.1 = value,
                None => pairs.push((key, value)),
            }
            self.skip_whitespace();
            match self.bump() {
                Some(b',') => continue,
                Some(b'}') => return Ok(Value::Object(pairs)),
                Some(byte) => {
                    return Err(self.error(ParseErrorKind::UnexpectedCharacter(byte as char)))
                }
                None => return Err(self.error(ParseErrorKind::UnexpectedEnd)),
            }
        }
    }

    fn parse_array(&mut self) -> Result<Value, ParseError> {
        self.position += 1; // '['
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.position += 1;
            return Ok(Value::Array(items));
        }
        loop {
            self.skip_whitespace();
            items.push(self.parse_value()?);
            self.skip_whitespace();
            match self.bump() {
                Some(b',') => continue,
                Some(b']') => return Ok(Value::Array(items)),
                Some(byte) => {
                    return Err(self.error(ParseErrorKind::UnexpectedCharacter(byte as char)))
                }
                None => return Err(self.error(ParseErrorKind::UnexpectedEnd)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, ParseError> {
        debug_assert_eq!(self.peek(), Some(b'"'));
        self.position += 1;
        let mut out = String::new();
        loop {
            let Some(byte) = self.bump() else {
                return Err(self.error(ParseErrorKind::UnterminatedString));
            };
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(escape) = self.bump() else {
                        return Err(self.error(ParseErrorKind::UnterminatedString));
                    };
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => out.push(self.parse_unicode_escape()?),
                        _ => return Err(self.error(ParseErrorKind::InvalidEscape)),
                    }
                }
                _ => {
                    // Multi-byte UTF-8: take the whole sequence.
                    let start = self.position - 1;
                    let width = utf8_width(byte);
                    if width == 0 {
                        return Err(self.error(ParseErrorKind::InvalidEscape));
                    }
                    self.position = start + width;
                    let slice = self
                        .bytes
                        .get(start..self.position)
                        .ok_or_else(|| self.error(ParseErrorKind::UnexpectedEnd))?;
                    let text = std::str::from_utf8(slice)
                        .map_err(|_| self.error(ParseErrorKind::InvalidEscape))?;
                    out.push_str(text);
                }
            }
        }
    }

    fn parse_unicode_escape(&mut self) -> Result<char, ParseError> {
        let high = self.parse_hex4()?;
        // A surrogate pair: `\uD83D\uDE00`.
        if (0xD800..0xDC00).contains(&high) {
            if self.bump() != Some(b'\\') || self.bump() != Some(b'u') {
                return Err(self.error(ParseErrorKind::InvalidEscape));
            }
            let low = self.parse_hex4()?;
            if !(0xDC00..0xE000).contains(&low) {
                return Err(self.error(ParseErrorKind::InvalidEscape));
            }
            let combined = 0x1_0000 + ((high - 0xD800) << 10) + (low - 0xDC00);
            return char::from_u32(combined)
                .ok_or_else(|| self.error(ParseErrorKind::InvalidEscape));
        }
        char::from_u32(high).ok_or_else(|| self.error(ParseErrorKind::InvalidEscape))
    }

    fn parse_hex4(&mut self) -> Result<u32, ParseError> {
        let mut value: u32 = 0;
        for _ in 0..4 {
            let Some(byte) = self.bump() else {
                return Err(self.error(ParseErrorKind::UnexpectedEnd));
            };
            let digit = match byte {
                b'0'..=b'9' => u32::from(byte - b'0'),
                b'a'..=b'f' => u32::from(byte - b'a') + 10,
                b'A'..=b'F' => u32::from(byte - b'A') + 10,
                _ => return Err(self.error(ParseErrorKind::InvalidEscape)),
            };
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<Value, ParseError> {
        let start = self.position;
        let mut is_float = false;
        if self.peek() == Some(b'-') {
            self.position += 1;
        }
        // Integer part.
        match self.peek() {
            Some(b'0') => self.position += 1,
            Some(byte) if byte.is_ascii_digit() => self.skip_digits(),
            _ => return Err(self.error(ParseErrorKind::InvalidNumber)),
        }
        if self.peek() == Some(b'.') {
            is_float = true;
            self.position += 1;
            if !matches!(self.peek(), Some(byte) if byte.is_ascii_digit()) {
                return Err(self.error(ParseErrorKind::InvalidNumber));
            }
            self.skip_digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.position += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.position += 1;
            }
            if !matches!(self.peek(), Some(byte) if byte.is_ascii_digit()) {
                return Err(self.error(ParseErrorKind::InvalidNumber));
            }
            self.skip_digits();
        }
        let text = std::str::from_utf8(&self.bytes[start..self.position])
            .map_err(|_| self.error(ParseErrorKind::InvalidNumber))?;
        if is_float {
            text.parse::<f64>()
                .map(Value::Float)
                .map_err(|_| self.error(ParseErrorKind::InvalidNumber))
        } else {
            match text.parse::<i64>() {
                Ok(value) => Ok(Value::Int(value)),
                // `json.loads("12345678901234567890")` yields a Python int with
                // arbitrary precision; f64 is the closest we can do without a
                // big-integer dependency, and no MediaTree column needs it.
                Err(_) => text
                    .parse::<f64>()
                    .map(Value::Float)
                    .map_err(|_| self.error(ParseErrorKind::InvalidNumber)),
            }
        }
    }

    fn skip_digits(&mut self) {
        while matches!(self.peek(), Some(byte) if byte.is_ascii_digit()) {
            self.position += 1;
        }
    }
}

fn utf8_width(byte: u8) -> usize {
    match byte {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_keep_int_float_distinction() {
        assert_eq!(parse_json("1").unwrap(), Value::Int(1));
        assert_eq!(parse_json("1.0").unwrap(), Value::Float(1.0));
        assert_eq!(parse_json("1e3").unwrap(), Value::Float(1000.0));
        assert_eq!(parse_json("-2.5").unwrap(), Value::Float(-2.5));
        assert_eq!(parse_json("0").unwrap(), Value::Int(0));
    }

    #[test]
    fn object_key_order_is_preserved() {
        let value = parse_json(r#"{"search_name": "review me", "code": "BETA-002"}"#).unwrap();
        let Value::Object(pairs) = value else {
            panic!("expected object");
        };
        assert_eq!(pairs[0].0, "search_name");
        assert_eq!(pairs[1].0, "code");
    }

    #[test]
    fn duplicate_keys_keep_first_position_last_value() {
        let value = parse_json(r#"{"a": 1, "b": 2, "a": 3}"#).unwrap();
        let Value::Object(pairs) = value else {
            panic!("expected object");
        };
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0], ("a".to_owned(), Value::Int(3)));
        assert_eq!(pairs[1].0, "b");
    }

    #[test]
    fn strings_unescape_like_python() {
        assert_eq!(
            parse_json(r#""a\"b\\c\nd\u00e9\ud83d\ude00""#).unwrap(),
            Value::String("a\"b\\c\ndé😀".to_owned())
        );
    }

    #[test]
    fn malformed_documents_are_errors() {
        assert!(parse_json("").is_err());
        assert!(parse_json("{").is_err());
        assert!(parse_json("[1,]").is_err());
        assert!(parse_json("not json").is_err());
        assert!(parse_json("1 2").is_err());
        assert!(parse_json("\"unterminated").is_err());
    }

    #[test]
    fn decoded_values_round_trip_through_the_writer() {
        let text = r#"{"a": [1, 2.5], "b": null, "c": "中文"}"#;
        let value = parse_json(text).unwrap();
        assert_eq!(
            crate::py_json_dumps(&value),
            r#"{"a": [1, 2.5], "b": null, "c": "中文"}"#
        );
    }
}
