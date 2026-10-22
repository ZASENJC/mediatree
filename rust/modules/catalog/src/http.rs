//! Query-string access and FastAPI-compatible response bodies.
//!
//! # Query semantics
//!
//! Starlette parses the query string into a list of `(key, value)` pairs and
//! `QueryParams.get(key)` returns **the last** pair for `key`. That detail is
//! visible in behaviour (`?limit=1&limit=2` is `limit = 2`), so [`QueryParams`]
//! stores the pairs in order and resolves a lookup to the last one, rather than
//! deserialising into a map and losing the order.
//!
//! Values are **not** percent-decoded into a normalised form: Starlette decodes
//! `+` as a space and `%XX` as bytes (UTF-8, `errors="replace"`), which
//! [`axum`]'s `Query` extractor already did by the time a handler runs — but
//! `axum`'s `Query<HashMap<..>>` both sorts and cannot express "present with an
//! empty value" versus "absent", which is the distinction that decides 422 vs
//! default. So the raw query string is parsed here, once, into
//! [`QueryParams`].
//!
//! # Response bytes
//!
//! `docs/rust-refactor/03-contracts.md` §1.2 requires byte-identical bodies.
//! Python's `JSONResponse` uses `separators=(",", ":")` (the `ujson`-style
//! compact form) while the JSON **TEXT columns inside** the response are
//! `json.dumps(..., ensure_ascii=False)` with the default `", "` / `": "`. Both
//! writers already exist in `mt-store` (`py_json_dumps`), so the only thing this
//! module adds is a compact renderer over the same [`Value`] tree:
//! [`compact_json`].

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use contracts::error::ErrorEnvelope;
use mt_store::pyjson::Value;

/// The parsed query string of one request.
#[derive(Debug, Clone, Default)]
pub struct QueryParams {
    pairs: Vec<(String, String)>,
}

impl QueryParams {
    /// Parses a raw query string (`"a=1&b=2"`, without the leading `?`).
    ///
    /// A pair with no `=` is present with an empty value, exactly like Starlette:
    /// `?limit` fails `int` parsing rather than falling back to the default.
    /// Percent-decoding keeps a literal `%` when the escape is malformed, and
    /// `+` becomes a space.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let mut pairs = Vec::new();
        for chunk in raw.split('&') {
            if chunk.is_empty() {
                continue;
            }
            let (key, value) = match chunk.split_once('=') {
                Some((key, value)) => (key, value),
                None => (chunk, ""),
            };
            pairs.push((percent_decode(key), percent_decode(value)));
        }
        Self { pairs }
    }

    /// The last value for `key`, or `None` when the parameter is absent.
    ///
    /// "The last" is what Starlette does; see the module docs.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// `key` as a string, with FastAPI's default for an absent parameter.
    #[must_use]
    pub fn string(&self, key: &str, default: &str) -> String {
        self.get(key).unwrap_or(default).to_owned()
    }
}

/// Decodes `%XX` escapes and `+`, replacing invalid UTF-8 with `U+FFFD`.
///
/// Starlette decodes the whole query string as UTF-8 with
/// `errors="replace"` before splitting it, so a broken escape is kept verbatim
/// only where it is not a valid escape at all.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push((high << 4) | low);
                        index += 3;
                    }
                    _ => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Renders [`Value`] the way FastAPI's `JSONResponse` does: `,` and `:` with no
/// spaces, non-ASCII as UTF-8, and floats through Python's `repr`.
///
/// `py_json_dumps` is byte-exact for `json.dumps(..., ensure_ascii=False)` — the
/// **column** writer — so the only difference is the two separators. Instead of
/// duplicating the string/float escaping (the part that must not drift), this
/// walks the tree and calls the column writer for every scalar.
#[must_use]
pub fn compact_json(value: &Value) -> String {
    let mut out = String::new();
    write_compact(&mut out, value);
    out
}

fn write_compact(out: &mut String, value: &Value) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_compact(out, item);
            }
            out.push(']');
        }
        Value::Object(pairs) => {
            out.push('{');
            for (index, (key, item)) in pairs.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                // A key is a scalar; the column writer escapes it exactly like
                // Python, including the C0 control escapes.
                out.push_str(&mt_store::pyjson::py_json_dumps(&Value::String(
                    key.clone(),
                )));
                out.push(':');
                write_compact(out, item);
            }
            out.push('}');
        }
        scalar => out.push_str(&mt_store::pyjson::py_json_dumps(scalar)),
    }
}

/// The content type FastAPI's `JSONResponse` sets.
pub const JSON_CONTENT_TYPE: &str = "application/json";

/// A 200 with a Python-compatible body.
#[must_use]
pub fn json_response(value: &Value) -> Response {
    let body = compact_json(value);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)],
        body,
    )
        .into_response()
}

/// An error status carrying FastAPI's `{"detail": ...}` envelope.
#[must_use]
pub fn error_response(status: StatusCode, envelope: &ErrorEnvelope) -> Response {
    let body = compact_error(envelope);
    (status, [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)], body).into_response()
}

/// Renders a [`crate::failure::Failure`].
///
/// Identical to [`error_response`] for three of its four variants; the fourth
/// (`json_invalid`) appends the `ctx` member that
/// `contracts::error::ValidationError` does not model.
#[must_use]
pub fn failure_response(failure: &crate::failure::Failure) -> Response {
    let body = match failure {
        crate::failure::Failure::InvalidJson { position, error } => format!(
            "{{\"detail\":[{{\"type\":\"json_invalid\",\"loc\":[\"body\",{position}],\
             \"msg\":\"JSON decode error\",\"input\":{{}},\"ctx\":{{\"error\":{}}}}}]}}",
            mt_store::pyjson::py_json_dumps(&Value::String(error.clone()))
        ),
        other => compact_error(&other.envelope()),
    };
    (
        failure.status(),
        [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)],
        body,
    )
        .into_response()
}

/// Renders an error envelope the way FastAPI does.
///
/// Not through [`Value`]: the envelope is a `contracts` type serialised by
/// `serde_json`, whose float and escape rules differ from Python's. The envelope
/// only ever holds strings, so a dedicated writer is both exact and small.
#[must_use]
pub fn compact_error(envelope: &ErrorEnvelope) -> String {
    let detail = match &envelope.detail {
        contracts::error::Detail::Text(text) => {
            format!(
                "{{\"detail\":{}}}",
                mt_store::pyjson::py_json_dumps(&Value::String(text.clone()))
            )
        }
        contracts::error::Detail::Validation(errors) => {
            let mut out = String::from("{\"detail\":[");
            for (index, error) in errors.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str("{\"type\":");
                out.push_str(&mt_store::pyjson::py_json_dumps(&Value::String(
                    error.kind.clone(),
                )));
                out.push_str(",\"loc\":[");
                for (position, part) in error.loc.iter().enumerate() {
                    if position > 0 {
                        out.push(',');
                    }
                    out.push_str(&mt_store::pyjson::py_json_dumps(&Value::String(
                        part.clone(),
                    )));
                }
                out.push_str("],\"msg\":");
                out.push_str(&mt_store::pyjson::py_json_dumps(&Value::String(
                    error.msg.clone(),
                )));
                out.push_str(",\"input\":");
                out.push_str(&render_input(&error.input));
                out.push('}');
            }
            out.push_str("]}");
            out
        }
    };
    // The optional `code` / `module` / `plugin` members exist only on the 503 shapes
    // (`02 §4`). They go **after** `detail`, which is the order `03 §1.1` writes them
    // in: `{"detail": "存储服务暂不可用", "code": "storage_unavailable"}`. Appending
    // before the closing brace is the only insertion point that keeps `detail` first;
    // splicing at a fixed offset would corrupt the object.
    let mut suffix = String::new();
    if let Some(code) = envelope.code {
        suffix.push_str(&format!(",\"code\":\"{}\"", code.as_str()));
    }
    if let Some(module) = &envelope.module {
        suffix.push_str(&format!(
            ",\"module\":{}",
            mt_store::pyjson::py_json_dumps(&Value::String(module.clone()))
        ));
    }
    if let Some(plugin) = &envelope.plugin {
        suffix.push_str(&format!(
            ",\"plugin\":{}",
            mt_store::pyjson::py_json_dumps(&Value::String(plugin.clone()))
        ));
    }
    if suffix.is_empty() {
        return detail;
    }
    let mut out = detail;
    // `detail` always ends with the object's closing brace.
    out.pop();
    out.push_str(&suffix);
    out.push('}');
    out
}

/// Renders a [`ValidationError::input`], which is whatever the client sent.
fn render_input(input: &serde_json::Value) -> String {
    match input {
        serde_json::Value::Null => "null".to_owned(),
        serde_json::Value::String(text) => {
            mt_store::pyjson::py_json_dumps(&Value::String(text.clone()))
        }
        serde_json::Value::Bool(flag) => flag.to_string(),
        // Numbers are echoed as the JSON text serde kept, which is how FastAPI
        // prints them for the (rare) non-string inputs.
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::error::Detail;

    #[test]
    fn last_value_wins() {
        let params = QueryParams::parse("limit=1&limit=2");
        assert_eq!(params.get("limit"), Some("2"));
    }

    #[test]
    fn absent_versus_empty() {
        let params = QueryParams::parse("limit=");
        assert_eq!(params.get("limit"), Some(""));
        let params = QueryParams::parse("limit");
        assert_eq!(params.get("limit"), Some(""));
        let params = QueryParams::parse("");
        assert_eq!(params.get("limit"), None);
    }

    #[test]
    fn string_defaults() {
        let params = QueryParams::parse("q=abc");
        assert_eq!(params.string("q", ""), "abc");
        assert_eq!(params.string("media_root", ""), "");
        assert_eq!(params.string("sort", "created_desc"), "created_desc");
    }

    #[test]
    fn percent_and_plus_decoding() {
        let params = QueryParams::parse("q=a+b&folder=Show%2FS01&x=%zz&y=%E8%8A%9D");
        assert_eq!(params.get("q"), Some("a b"));
        assert_eq!(params.get("folder"), Some("Show/S01"));
        assert_eq!(params.get("x"), Some("%zz"));
        assert_eq!(params.get("y"), Some("芝"));
    }

    #[test]
    fn compact_matches_fastapi() {
        let value = Value::object([
            (
                "movies",
                Value::Array(vec![Value::object([
                    ("id", Value::Int(1)),
                    ("cast", Value::String("[{\"name\": \"A\"}]".to_owned())),
                    ("progress_percent", Value::Int(0)),
                    ("playback_position", Value::Float(0.0)),
                    ("title", Value::String("黑客".to_owned())),
                ])]),
            ),
            ("total", Value::Int(1)),
        ]);
        assert_eq!(
            compact_json(&value),
            "{\"movies\":[{\"id\":1,\"cast\":\"[{\\\"name\\\": \\\"A\\\"}]\",\"progress_percent\":0,\
             \"playback_position\":0.0,\"title\":\"黑客\"}],\"total\":1}"
        );
    }

    #[test]
    fn error_envelope_text() {
        let envelope = ErrorEnvelope::text("folder required");
        assert_eq!(compact_error(&envelope), "{\"detail\":\"folder required\"}");
        let envelope = ErrorEnvelope::text(contracts::error::messages::BAD_REQUEST);
        assert_eq!(compact_error(&envelope), "{\"detail\":\"Bad Request\"}");
    }

    #[test]
    fn error_envelope_validation_order() {
        let envelope = ErrorEnvelope::validation(vec![contracts::error::ValidationError {
            kind: "int_parsing".to_owned(),
            loc: vec!["query".to_owned(), "limit".to_owned()],
            msg: "Input should be a valid integer, unable to parse string as an integer".to_owned(),
            input: serde_json::Value::String("abc".to_owned()),
        }]);
        assert_eq!(
            compact_error(&envelope),
            "{\"detail\":[{\"type\":\"int_parsing\",\"loc\":[\"query\",\"limit\"],\
             \"msg\":\"Input should be a valid integer, unable to parse string as an integer\",\
             \"input\":\"abc\"}]}"
        );
        assert!(matches!(envelope.detail, Detail::Validation(_)));
    }
}
