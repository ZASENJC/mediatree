//! FastAPI's `data: dict` body parsing, reduced to the four shapes a read route
//! can see.
//!
//! Only `catalog.library_verify` takes a body in this card, and its Python
//! signature is `async def api_verify_library(data: dict)` — no pydantic model, so
//! the errors come from FastAPI's `dict` validation, not from a schema. Probing
//! `fastapi 0.136.1` gives exactly four outcomes:
//!
//! | request | status | body |
//! |---|---|---|
//! | body absent, or `null` | 422 | `{"type":"missing","loc":["body"],"msg":"Field required","input":null}` |
//! | valid JSON, but not an object | 422 | `{"type":"dict_type","loc":["body"],"msg":"Input should be a valid dictionary","input":<the value>}` |
//! | not valid JSON | 422 | `{"type":"json_invalid","loc":["body",<pos>],"msg":"JSON decode error","input":{},"ctx":{"error":"<cpython text>"}}` |
//! | a JSON object | 200 | the handler runs |
//!
//! The last row is what makes a "reject anything unexpected" shortcut wrong: `{}`
//! is a **valid** body, and the route then answers `400 {"detail":"Bad Request"}`
//! because `media_root` is falsy. The corpus case
//! `catalog.library_verify.missing-root` pins exactly that pair.
//!
//! # `json_invalid` is approximated, and here is exactly how far
//!
//! The corpus has no `json_invalid` case for this route, and reproducing CPython's
//! decoder byte-for-byte would mean reimplementing `json.decoder`'s scanner (its
//! `Expecting ',' delimiter` family depends on *where in the grammar* the failure
//! happened, which `mt-store`'s error kinds do not record).
//!
//! What this module guarantees, verified against `python3.11` + `fastapi 0.136.1`:
//!
//! | body | status | `loc` | `ctx.error` | matches CPython |
//! |---|---|---|---|---|
//! | *(empty)* | 422 `missing` | `["body"]` | — | ✅ |
//! | `null` | 422 `missing` | `["body"]` | — | ✅ |
//! | `[1]`, `"hi"` | 422 `dict_type` | `["body"]` | — | ✅ |
//! | `{` | 422 `json_invalid` | `["body",1]` | `Expecting property name enclosed in double quotes` | ✅ |
//! | `{oops` | 422 `json_invalid` | `["body",1]` | `Expecting property name enclosed in double quotes` | ✅ |
//! | `  ` | 422 `json_invalid` | `["body",2]` | `Expecting value` | ✅ |
//! | `{"a": 1,}` | 422 `json_invalid` | `["body",8]` | `Expecting property name enclosed in double quotes` | ✅ |
//! | `{"a": 1} x` | 422 `json_invalid` | `["body",9]` | `Extra data` | ✅ |
//!
//! Known **divergences**, all in the `ctx.error` text and/or the offset, never in the
//! status or the member set:
//!
//! | body | CPython | this module | why |
//! |---|---|---|---|
//! | `{"a" 1}` | pos 5, `Expecting ':' delimiter` | pos 6, `Expecting property name …` | the shared parser reports "unexpected character" without saying which grammar slot it was in |
//! | `{"a": 01}` | pos 7, `Expecting ',' delimiter` | pos 8, `Expecting property name …` | same |
//! | `[1,2` | pos 4, `Expecting ',' delimiter` | pos 4, `Expecting value` | same |
//! | `{"a": "x` | pos 6 (the opening quote), `Unterminated string starting at` | pos 8, same text | the parser reports where it ran out, CPython where the string began |
//! | `{"a": tru}` | pos 6, `Expecting value` | pos 10, `Expecting value` | offset only |
//!
//! Fixing these needs `mt-store`'s parser to report the enclosing grammar state, which
//! is D2's file, not this card's. The divergence is recorded in
//! `docs/rust-refactor/lanes/E/E1a.md` §5 so a later card can close it deliberately
//! instead of discovering it from a failing test.

use contracts::error::ValidationError;
use mt_store::pyjson::Value;
use mt_store::pyjson_parse::{parse_json, ParseErrorKind};
use serde_json::Value as JsonValue;

use crate::failure::Failure;

/// What the body turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    /// A JSON object, decoded into the module's [`Value`] so a caller reads
    /// members without a second JSON implementation.
    Object(Vec<(String, Value)>),
}

impl Body {
    /// The member `key`, if present.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Body::Object(pairs) => pairs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
        }
    }

    /// The member `key` when it is a genuine string (no coercion).
    #[must_use]
    pub fn exact_string(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Value::String(text) => Some(text.as_str()),
            _ => None,
        }
    }

    /// `data.get(key, "")` for the string members this route reads.
    ///
    /// `None` for a present-but-`null` member, which is what `data.get(key, "")`
    /// distinguishes: Python's `dict.get` returns `None` for an explicit `null`,
    /// and `if not mr` treats both the same way, so the caller only needs
    /// "falsy or not".
    #[must_use]
    pub fn string(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            Value::String(text) => Some(text.clone()),
            Value::Null => None,
            other => Some(mt_store::pyjson::py_json_dumps(other)),
        }
    }

    /// Whether `key` is present at all (including as `null`).
    #[must_use]
    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Every member, in the order the client sent it.
    ///
    /// The order is observable: `save_category` returns the dict it was handed
    /// (`database.py:1146`), so a response echoes the request's members in the client's
    /// order. Python 3.7+ dicts preserve insertion order and CPython's JSON decoder
    /// keeps the document order, which is why this is a `Vec` of pairs rather than a
    /// map.
    #[must_use]
    pub fn pairs(&self) -> &[(String, Value)] {
        match self {
            Body::Object(pairs) => pairs,
        }
    }
}

/// Parses `raw` the way FastAPI does for a required `dict` parameter.
///
/// # Errors
///
/// The 422 [`Failure`] for each of the three rejection shapes.
pub fn parse_dict_body(raw: &[u8]) -> Result<Body, Failure> {
    if raw.is_empty() {
        return Err(Failure::missing_body());
    }
    let Ok(text) = std::str::from_utf8(raw) else {
        // A body that is not UTF-8 cannot be JSON; CPython reports a decode error
        // at the first offending byte.
        return Err(Failure::invalid_json(0, EXPECTING_VALUE));
    };
    if text.trim().is_empty() {
        // `b"  "` → FastAPI reports the offset *after* the whitespace.
        return Err(Failure::invalid_json(text.len(), EXPECTING_VALUE));
    }
    let parsed = parse_json(text).map_err(|error| {
        Failure::invalid_json(
            error.offset,
            cpython_message(&error.kind, text, error.offset),
        )
    })?;
    match parsed {
        Value::Null => Err(Failure::missing_body()),
        Value::Object(pairs) => Ok(Body::Object(pairs)),
        other => Err(Failure::validation(vec![ValidationError {
            kind: "dict_type".to_owned(),
            loc: vec!["body".to_owned()],
            msg: "Input should be a valid dictionary".to_owned(),
            input: to_json(&other),
        }])),
    }
}

const EXPECTING_VALUE: &str = "Expecting value";
const EXPECTING_PROPERTY: &str = "Expecting property name enclosed in double quotes";

/// A best-effort CPython `json` decoder message for one parse error.
///
/// `text` and `offset` are needed for the one case where the kind is not enough:
/// CPython says "Expecting property name" when the decoder ran out of input *inside
/// an object* (`{`, `{oops`, `{"a": 1,}`) and "Expecting value" everywhere else
/// (`"  "`, `[`, `""`). The surrounding character is what tells the two apart.
fn cpython_message(kind: &ParseErrorKind, text: &str, offset: usize) -> &'static str {
    match kind {
        ParseErrorKind::UnexpectedEnd => {
            if inside_object(text, offset) {
                EXPECTING_PROPERTY
            } else {
                EXPECTING_VALUE
            }
        }
        // The inputs the probe recorded (`{`, `{oops`) fail while looking for a
        // member name, which CPython words exactly like this.
        ParseErrorKind::UnexpectedCharacter(_) => EXPECTING_PROPERTY,
        ParseErrorKind::InvalidLiteral => EXPECTING_VALUE,
        ParseErrorKind::UnterminatedString => "Unterminated string starting at",
        ParseErrorKind::InvalidEscape => "Invalid \\escape",
        ParseErrorKind::InvalidNumber => EXPECTING_VALUE,
        ParseErrorKind::TrailingData => "Extra data",
    }
}

/// Whether the last non-whitespace character before `offset` opens a member slot.
///
/// `{` and `,` inside an object both mean "a member name is expected next", which is
/// exactly when CPython words the error as "Expecting property name".
fn inside_object(text: &str, offset: usize) -> bool {
    text[..offset.min(text.len())]
        .chars()
        .rev()
        .find(|character| !character.is_whitespace())
        .is_some_and(|character| character == '{' || character == ',')
}

/// Converts a [`Value`] into the `serde_json` value a validation entry echoes.
fn to_json(value: &Value) -> JsonValue {
    match value {
        Value::Null => JsonValue::Null,
        Value::Bool(flag) => JsonValue::Bool(*flag),
        Value::Int(number) => JsonValue::Number((*number).into()),
        Value::Float(number) => {
            serde_json::Number::from_f64(*number).map_or(JsonValue::Null, JsonValue::Number)
        }
        Value::String(text) => JsonValue::String(text.clone()),
        Value::Array(items) => JsonValue::Array(items.iter().map(to_json).collect()),
        Value::Object(pairs) => JsonValue::Object(
            pairs
                .iter()
                .map(|(key, item)| (key.clone(), to_json(item)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_is_accepted() {
        let body = parse_dict_body(br#"{"media_root": "fixtures/media", "password": "x"}"#)
            .expect("an object is a valid body");
        assert_eq!(body.string("media_root").as_deref(), Some("fixtures/media"));
        assert_eq!(body.exact_string("password"), Some("x"));
        assert!(!body.contains("missing"));
    }

    #[test]
    fn empty_object_is_valid_but_has_no_members() {
        let body = parse_dict_body(b"{}").expect("{} is a valid dictionary");
        assert_eq!(body.string("media_root"), None);
    }

    #[test]
    fn null_member_is_not_a_string() {
        let body = parse_dict_body(br#"{"media_root": null}"#).expect("valid object");
        assert!(body.contains("media_root"));
        assert_eq!(body.string("media_root"), None);
    }

    #[test]
    fn empty_body_is_missing() {
        match parse_dict_body(b"") {
            Err(Failure::Validation(entries)) => {
                assert_eq!(entries[0].kind, "missing");
                assert_eq!(entries[0].loc, ["body"]);
                assert_eq!(entries[0].msg, "Field required");
                assert_eq!(entries[0].input, JsonValue::Null);
            }
            other => panic!("expected missing, got {other:?}"),
        }
    }

    #[test]
    fn json_null_is_missing() {
        match parse_dict_body(b"null") {
            Err(Failure::Validation(entries)) => assert_eq!(entries[0].kind, "missing"),
            other => panic!("expected missing, got {other:?}"),
        }
    }

    #[test]
    fn array_is_dict_type() {
        match parse_dict_body(b"[]") {
            Err(Failure::Validation(entries)) => {
                assert_eq!(entries[0].kind, "dict_type");
                assert_eq!(entries[0].loc, ["body"]);
                assert_eq!(entries[0].msg, "Input should be a valid dictionary");
                assert_eq!(entries[0].input, JsonValue::Array(Vec::new()));
            }
            other => panic!("expected dict_type, got {other:?}"),
        }
    }

    #[test]
    fn string_body_is_dict_type() {
        match parse_dict_body(br#""hi""#) {
            Err(Failure::Validation(entries)) => {
                assert_eq!(entries[0].kind, "dict_type");
                assert_eq!(entries[0].input, JsonValue::String("hi".to_owned()));
            }
            other => panic!("expected dict_type, got {other:?}"),
        }
    }

    /// The four shapes that match CPython exactly, alongside the divergences.
    ///
    /// This test exists so the approximation is a decision with a test, not an
    /// accident: changing any line here is a deliberate change to a documented gap.
    #[test]
    fn documented_json_invalid_gaps() {
        let cases: [(&str, usize, &str); 4] = [
            // matches CPython
            ("{\"a\": 1} x", 9, "Extra data"),
            // divergences (offset and/or text): see the module docs' table
            ("{\"a\" 1}", 6, EXPECTING_PROPERTY),
            ("[1,2", 4, EXPECTING_VALUE),
            ("{\"a\": \"x", 8, "Unterminated string starting at"),
        ];
        for (body, position, error) in cases {
            match parse_dict_body(body.as_bytes()) {
                Err(Failure::InvalidJson {
                    position: actual,
                    error: message,
                }) => {
                    assert_eq!(actual, position, "body {body:?}");
                    assert_eq!(message, error, "body {body:?}");
                }
                other => panic!("expected json_invalid for {body:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn invalid_json_carries_position_and_message() {
        match parse_dict_body(b"{") {
            Err(Failure::InvalidJson { position, error }) => {
                assert_eq!(position, 1);
                assert_eq!(error, EXPECTING_PROPERTY);
            }
            other => panic!("expected json_invalid, got {other:?}"),
        }
        match parse_dict_body(b"  ") {
            Err(Failure::InvalidJson { position, error }) => {
                assert_eq!(position, 2);
                assert_eq!(error, EXPECTING_VALUE);
            }
            other => panic!("expected json_invalid, got {other:?}"),
        }
    }
}
