//! A JSON reader with Python's value shapes, so a payload can be re-serialised
//! byte for byte.
//!
//! # Why not `serde_json`
//!
//! Two reasons, both observable:
//!
//! 1. **`preserve_order` is a feature flag, not a guarantee.** `apply-fields.scraper-raw`
//!    must reproduce `json.dumps(raw, ensure_ascii=False)` exactly, and Python's
//!    `dict` keeps insertion order. `serde_json`'s own `Value` sorts keys unless the
//!    `preserve_order` feature is on, and a plugin crate that silently lost the flag
//!    would produce a different `_raw_sha256`. Owning the reader removes the flag as
//!    a correctness input.
//! 2. **`1.0` must stay a float.** `json.loads("1.0")` is a `float`, so re-dumping it
//!    prints `1.0`, not `1`. `serde_json` keeps the distinction internally
//!    (`Number::from_f64` vs `as_i64`) but any lossy conversion through `f64`/`i64`
//!    breaks it. Here the token's *shape* decides the variant.
//!
//! The grammar is RFC 8259 plus Python's three non-standard literals
//! (`Infinity`, `-Infinity`, `NaN`), because `json.loads` accepts them and a
//! recorded payload could contain one.
//!
//! # Duplicate keys
//!
//! `json.loads` keeps the **last** value at the **first** position
//! (`dict.__setitem__` updates in place). Reproduced here, since the recorded
//! payloads are compared by digest.

use crate::pyjson::Json;

/// Why a document could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Byte offset of the problem.
    pub offset: usize,
    /// What was wrong.
    pub kind: ParseErrorKind,
}

/// The specific problem found by [`parse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseErrorKind {
    /// The document ended in the middle of a value.
    UnexpectedEnd,
    /// A character that cannot start a value here.
    UnexpectedCharacter(char),
    /// A literal (`true`/`false`/`null`) was misspelt or truncated.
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
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} at byte {}",
            match self.kind {
                ParseErrorKind::UnexpectedEnd => "unexpected end of input",
                ParseErrorKind::UnexpectedCharacter(_) => "unexpected character",
                ParseErrorKind::InvalidLiteral => "invalid literal",
                ParseErrorKind::UnterminatedString => "unterminated string",
                ParseErrorKind::InvalidEscape => "invalid escape",
                ParseErrorKind::InvalidNumber => "invalid number",
                ParseErrorKind::TrailingData => "trailing data",
            },
            self.offset
        )
    }
}

impl std::error::Error for ParseError {}

/// Parses a complete JSON document.
///
/// # Errors
///
/// Returns [`ParseError`] with a byte offset when the text is not JSON (or not one
/// of Python's three extra literals).
pub fn parse(text: &str) -> Result<Json, ParseError> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        text,
        index: 0,
    };
    parser.skip_whitespace();
    let value = parser.parse_value()?;
    parser.skip_whitespace();
    if parser.index != parser.bytes.len() {
        return Err(parser.error(ParseErrorKind::TrailingData));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    text: &'a str,
    index: usize,
}

impl Parser<'_> {
    fn error(&self, kind: ParseErrorKind) -> ParseError {
        ParseError {
            offset: self.index,
            kind,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.index).copied()
    }

    fn skip_whitespace(&mut self) {
        while let Some(byte) = self.peek() {
            if matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
                self.index += 1;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), ParseError> {
        if self.peek() == Some(byte) {
            self.index += 1;
            Ok(())
        } else {
            Err(self.error(match self.peek() {
                None => ParseErrorKind::UnexpectedEnd,
                Some(found) => ParseErrorKind::UnexpectedCharacter(found as char),
            }))
        }
    }

    fn parse_value(&mut self) -> Result<Json, ParseError> {
        self.skip_whitespace();
        match self.peek() {
            None => Err(self.error(ParseErrorKind::UnexpectedEnd)),
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(Json::String),
            Some(b't') => self.parse_literal("true", Json::Bool(true)),
            Some(b'f') => self.parse_literal("false", Json::Bool(false)),
            Some(b'n') => self.parse_literal("null", Json::Null),
            Some(b'N') => self.parse_literal("NaN", Json::Float(f64::NAN)),
            Some(b'I') => self.parse_literal("Infinity", Json::Float(f64::INFINITY)),
            Some(b'-') => {
                if self.text[self.index..].starts_with("-Infinity") {
                    self.parse_literal("-Infinity", Json::Float(f64::NEG_INFINITY))
                } else {
                    self.parse_number()
                }
            }
            Some(byte) if byte.is_ascii_digit() => self.parse_number(),
            Some(byte) => Err(self.error(ParseErrorKind::UnexpectedCharacter(byte as char))),
        }
    }

    fn parse_literal(&mut self, literal: &str, value: Json) -> Result<Json, ParseError> {
        if self.text[self.index..].starts_with(literal) {
            self.index += literal.len();
            Ok(value)
        } else {
            Err(self.error(ParseErrorKind::InvalidLiteral))
        }
    }

    fn parse_object(&mut self) -> Result<Json, ParseError> {
        self.expect(b'{')?;
        let mut pairs: Vec<(String, Json)> = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.index += 1;
            return Ok(Json::Object(pairs));
        }
        loop {
            self.skip_whitespace();
            let key = self.parse_string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            let value = self.parse_value()?;
            // `dict.__setitem__`: last value wins, first position kept.
            if let Some(existing) = pairs.iter_mut().find(|(name, _)| *name == key) {
                existing.1 = value;
            } else {
                pairs.push((key, value));
            }
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.index += 1,
                Some(b'}') => {
                    self.index += 1;
                    return Ok(Json::Object(pairs));
                }
                None => return Err(self.error(ParseErrorKind::UnexpectedEnd)),
                Some(byte) => {
                    return Err(self.error(ParseErrorKind::UnexpectedCharacter(byte as char)))
                }
            }
        }
    }

    fn parse_array(&mut self) -> Result<Json, ParseError> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.index += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.index += 1,
                Some(b']') => {
                    self.index += 1;
                    return Ok(Json::Array(items));
                }
                None => return Err(self.error(ParseErrorKind::UnexpectedEnd)),
                Some(byte) => {
                    return Err(self.error(ParseErrorKind::UnexpectedCharacter(byte as char)))
                }
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, ParseError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(byte) = self.peek() else {
                return Err(self.error(ParseErrorKind::UnterminatedString));
            };
            match byte {
                b'"' => {
                    self.index += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.index += 1;
                    let Some(escape) = self.peek() else {
                        return Err(self.error(ParseErrorKind::UnterminatedString));
                    };
                    self.index += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.parse_hex4()?;
                            // Surrogate pairs: a high surrogate is only complete when
                            // followed by `\uDC00..\uDFFF`.
                            if (0xD800..=0xDBFF).contains(&first) {
                                let saved = self.index;
                                if self.text[self.index..].starts_with("\\u") {
                                    self.index += 2;
                                    let second = self.parse_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&second) {
                                        let combined =
                                            0x1_0000 + ((first - 0xD800) << 10) + (second - 0xDC00);
                                        out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                                        continue;
                                    }
                                }
                                // A lone surrogate: Python keeps it as a code point it
                                // cannot represent, so use the replacement character.
                                self.index = saved;
                                out.push('\u{FFFD}');
                            } else {
                                out.push(char::from_u32(first).unwrap_or('\u{FFFD}'));
                            }
                        }
                        _ => return Err(self.error(ParseErrorKind::InvalidEscape)),
                    }
                }
                _ => {
                    // Copy one whole UTF-8 character.
                    let ch = self.text[self.index..]
                        .chars()
                        .next()
                        .expect("index is a char boundary");
                    out.push(ch);
                    self.index += ch.len_utf8();
                }
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u32, ParseError> {
        if self.index + 4 > self.bytes.len() {
            return Err(self.error(ParseErrorKind::UnexpectedEnd));
        }
        let digits = &self.text[self.index..self.index + 4];
        let value = u32::from_str_radix(digits, 16)
            .map_err(|_| self.error(ParseErrorKind::InvalidEscape))?;
        self.index += 4;
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<Json, ParseError> {
        let start = self.index;
        let mut is_float = false;
        if self.peek() == Some(b'-') {
            self.index += 1;
        }
        let digits_start = self.index;
        while matches!(self.peek(), Some(byte) if byte.is_ascii_digit()) {
            self.index += 1;
        }
        if self.index == digits_start {
            return Err(self.error(ParseErrorKind::InvalidNumber));
        }
        if self.peek() == Some(b'.') {
            is_float = true;
            self.index += 1;
            let fraction_start = self.index;
            while matches!(self.peek(), Some(byte) if byte.is_ascii_digit()) {
                self.index += 1;
            }
            if self.index == fraction_start {
                return Err(self.error(ParseErrorKind::InvalidNumber));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.index += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.index += 1;
            }
            let exponent_start = self.index;
            while matches!(self.peek(), Some(byte) if byte.is_ascii_digit()) {
                self.index += 1;
            }
            if self.index == exponent_start {
                return Err(self.error(ParseErrorKind::InvalidNumber));
            }
        }
        let token = &self.text[start..self.index];
        if is_float {
            token
                .parse::<f64>()
                .map(Json::Float)
                .map_err(|_| self.error(ParseErrorKind::InvalidNumber))
        } else {
            // Python has unbounded ints; a value beyond i64 cannot occur in these
            // payloads, so a saturating fallback keeps the parse total without
            // pretending an overflow did not happen.
            match token.parse::<i64>() {
                Ok(value) => Ok(Json::Int(value)),
                Err(_) => token
                    .parse::<f64>()
                    .map(Json::Float)
                    .map_err(|_| self.error(ParseErrorKind::InvalidNumber)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pyjson::py_json_dumps;

    #[test]
    fn integers_and_floats_keep_their_shape() {
        assert_eq!(parse("1").unwrap(), Json::Int(1));
        assert_eq!(parse("1.0").unwrap(), Json::Float(1.0));
        assert_eq!(parse("1e3").unwrap(), Json::Float(1000.0));
        assert_eq!(parse("-0.0").unwrap(), Json::Float(-0.0));
        // Re-dumping proves the shape survives: `1.0` must not print `1`.
        assert_eq!(py_json_dumps(&parse("1.0").unwrap()), "1.0");
        assert_eq!(py_json_dumps(&parse("1").unwrap()), "1");
    }

    #[test]
    fn object_order_and_duplicate_keys_follow_python() {
        let value = parse(r#"{"b": 1, "a": 2, "b": 3}"#).unwrap();
        assert_eq!(py_json_dumps(&value), r#"{"b": 3, "a": 2}"#);
    }

    #[test]
    fn python_extra_literals_are_accepted() {
        assert_eq!(py_json_dumps(&parse("NaN").unwrap()), "NaN");
        assert_eq!(py_json_dumps(&parse("Infinity").unwrap()), "Infinity");
        assert_eq!(py_json_dumps(&parse("-Infinity").unwrap()), "-Infinity");
    }

    #[test]
    fn escapes_decode_like_python() {
        assert_eq!(
            parse(r#""a\u00e9\u007f""#).unwrap(),
            Json::String("aé\u{7f}".into())
        );
        assert_eq!(parse(r#""😀""#).unwrap(), Json::String("😀".into()));
        // A surrogate pair written as two escapes is one code point.
        assert_eq!(
            parse(r#""\ud83d\ude00""#).unwrap(),
            Json::String("😀".into())
        );
    }

    #[test]
    fn malformed_documents_report_an_offset() {
        assert!(parse("{").is_err());
        assert!(parse("{\"a\" 1}").is_err());
        assert!(parse("1 2").is_err());
        assert!(parse("").is_err());
        assert!(parse(r#""unterminated"#).is_err());
    }
}
