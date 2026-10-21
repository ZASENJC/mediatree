//! The `py_json_dumps` boundary (03-contracts.md §1.2, 05-data-compat.md §1).
//!
//! # The rule
//!
//! 03 §1.2: the JSON TEXT columns (`cast`, `crew`, `local_metadata`,
//! `external_audio_tracks`, `review_candidates`, `categories.movie_ids`) must be
//! byte-for-byte identical to Python's `json.dumps(value, ensure_ascii=False)` —
//! separators `", "` and `": "`, non-ASCII written as UTF-8.
//!
//! 05 §1 repeats it for the whole database and adds the ordering requirement:
//! `local_metadata`'s key order must match the Python dict's insertion order.
//!
//! # Who implements it
//!
//! 03 §1.2 says **`mt-store` provides `py_json_dumps()`**, and D2 has done
//! exactly that: `mt_store::pyjson::py_json_dumps` reproduces CPython's behaviour
//! including `float.__repr__`'s shortest-round-trip digits and its
//! fixed-vs-exponential thresholds, and it is verified against recorded CPython
//! output in `rust/crates/mt-store/tests/pyjson_python_parity.rs`.
//!
//! This crate therefore **does not implement it**. Two independent writers of the
//! same byte format would drift, and the failure mode is silent: the database
//! would accumulate a second JSON dialect and a downgrade to the Python image
//! would read subtly different text. The contract crate's job is to state the
//! rule and give the tests something to compare against, not to own a second
//! implementation.
//!
//! # The distinction this module exists to prevent
//!
//! The A6 corpus makes the two formats visible in the same response:
//!
//! ```text
//! # HTTP body: compact separators (Uvicorn's JSONResponse)
//! {"movies":[{"id":1,"cast":"[{\"name\": \"基努·里维斯\", …
//!                                             ^^ this space is py_json_dumps
//! # JSON TEXT column inside it: ", " and ": "
//! ```
//!
//! A Rust implementation that serializes the column with plain `serde_json`
//! produces `[{"name":"基努·里维斯"…` — different bytes, same data. That is the
//! bug [`roundtrip`] and [`separator_warning`] are here to catch in review.
//!
//! # Usage
//!
//! ```
//! use contracts::pyjson;
//!
//! // Reading a JSON TEXT column back into a value.
//! let value: serde_json::Value = pyjson::parse_column(r#"[{"name": "x"}]"#).unwrap();
//! assert_eq!(value[0]["name"], "x");
//!
//! // The format a *writer* must produce is `", "` / `": "`; this helper renders a
//! // value the way Python would, for tests and for the contract harness's
//! // byte-comparison mode.
//! assert_eq!(
//!     pyjson::render_column(&serde_json::json!({"b": 1, "a": [1, 2]})),
//!     r#"{"b": 1, "a": [1, 2]}"#
//! );
//! ```

use serde_json::Value;

/// The separator Python's `json.dumps` writes between members and items.
///
/// A comma **and a space**. This constant exists so the rule has a name in the
/// codebase: any writer that emits `,` without the space is not
/// `py_json_dumps`-compatible.
pub const SEPARATOR: &str = ", ";

/// The separator Python writes between a key and its value.
pub const KEY_SEPARATOR: &str = ": ";

/// Parses a JSON TEXT column into a [`Value`].
///
/// The column is produced by `json.dumps`, so it is always valid JSON; a parse
/// failure means the database holds something the Python backend itself would
/// fail on (`database.py` catches `JSONDecodeError` and falls back to a legacy
/// split, which is why readers have to tolerate it).
///
/// # Errors
///
/// Returns [`ParseColumnError`] when the text is not valid JSON.
pub fn parse_column(text: &str) -> Result<Value, ParseColumnError> {
    serde_json::from_str(text).map_err(|error| ParseColumnError {
        message: error.to_string(),
        text: text.to_string(),
    })
}

/// Renders a value exactly as Python's `json.dumps(value, ensure_ascii=False)`
/// would, for byte comparison in tests and in the contract harness.
///
/// # Scope
///
/// This is a **test and comparison helper**, not the writer. Production writers
/// call `mt_store::py_json_dumps`, which owns the float algorithm (Python's
/// `repr(float)` thresholds and shortest round-trip digits) that this function
/// deliberately delegates to [`serde_json`]. For the values that actually reach
/// the JSON TEXT columns — strings, integers, booleans, `null` and arrays or
/// objects of those — the two agree on every byte, which is what the corpus
/// round-trip test asserts. A float in a JSON TEXT column would need the real
/// `py_json_dumps`; [`renders_floats_exactly`] documents that boundary.
#[must_use]
pub fn render_column(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
}

/// Whether [`render_column`] can be trusted for `value`.
///
/// `false` as soon as a float appears anywhere: Python prints `repr(float)` with
/// its own fixed-vs-exponential thresholds, and only `mt_store::py_json_dumps`
/// reproduces that. Callers that need a byte-exact column containing a float must
/// use `mt-store`, not this helper.
#[must_use]
pub fn renders_floats_exactly(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.is_i64() || number.is_u64(),
        Value::Array(items) => items.iter().all(renders_floats_exactly),
        Value::Object(map) => map.values().all(renders_floats_exactly),
        _ => true,
    }
}

/// A review helper: the separators a produced column actually uses.
///
/// Returns `Ok(())` when the text uses Python's `", "` and `": "` (or contains no
/// separators at all, e.g. `[]` or `"text"`), and a message naming the offender
/// otherwise. Used by `tests/json_text_columns.rs` on every JSON TEXT column in
/// the corpus.
///
/// # Errors
///
/// Returns a human-readable description when the text is not
/// `py_json_dumps`-shaped.
pub fn separator_warning(text: &str) -> Result<(), String> {
    // A compact separator is a `,` or `:` immediately followed by a structural
    // character (quote, brace, bracket, digit, `-`, `t`, `f`, `n`) *outside* a
    // string literal. Scanning with a tiny state machine avoids flagging the
    // commas inside `"a, b"`.
    let bytes = text.as_bytes();
    let mut in_string = false;
    let mut escaped = false;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
            index += 1;
            continue;
        }
        if byte == b',' || byte == b':' {
            // Python writes both separators with a single following space; a
            // `}`/`]` directly after a comma only happens in indented output.
            match bytes.get(index + 1) {
                Some(next) if *next == b' ' => {}
                Some(next) if *next == b'}' || *next == b']' => {}
                _ => {
                    let context: String = text
                        .chars()
                        .skip(index.saturating_sub(20))
                        .take(40)
                        .collect();
                    return Err(format!(
                        "separator `{}` at byte {index} is not followed by a space (Python writes `{}`); context: …{context}…",
                        byte as char,
                        if byte == b',' { SEPARATOR } else { KEY_SEPARATOR }
                    ));
                }
            }
        }
        index += 1;
    }
    Ok(())
}

/// Why a JSON TEXT column could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseColumnError {
    /// serde_json's message.
    pub message: String,
    /// The offending text, kept for the log line.
    pub text: String,
}

impl std::fmt::Display for ParseColumnError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "JSON TEXT column is not valid JSON ({}): {}",
            self.message,
            truncate(&self.text, 120)
        )
    }
}

impl std::error::Error for ParseColumnError {}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                out.push_str(&int.to_string());
            } else if let Some(uint) = number.as_u64() {
                out.push_str(&uint.to_string());
            } else if let Some(float) = number.as_f64() {
                // Documented approximation: see `render_column`'s note. Callers
                // that care check `renders_floats_exactly` first.
                let rendered = format!("{float}");
                out.push_str(&rendered);
                if !rendered.contains('.') && !rendered.contains('e') && !rendered.contains('E') {
                    out.push_str(".0");
                }
            }
        }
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
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(SEPARATOR);
                }
                write_string(out, key);
                out.push_str(KEY_SEPARATOR);
                write_value(out, item);
            }
            out.push('}');
        }
    }
}

/// CPython's `ensure_ascii=False` escape set: `"`, `\`, the five short forms and
/// `\u00XX` for the remaining C0 controls. `/` is *not* escaped and neither is
/// `DEL` (0x7f), which is what `ensure_ascii=False` means.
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
                out.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn separators_are_python_defaults() {
        assert_eq!(
            render_column(&json!({"b": 1, "a": [1, 2]})),
            r#"{"b": 1, "a": [1, 2]}"#
        );
        assert_eq!(render_column(&json!([])), "[]");
        assert_eq!(render_column(&json!({})), "{}");
        assert_eq!(render_column(&json!(null)), "null");
    }

    #[test]
    fn compact_separators_are_not_python_style() {
        // The exact mistake a plain `serde_json::to_string` makes.
        let compact = r#"[{"name":"x"}]"#;
        let warning = separator_warning(compact).expect_err("compact must be flagged");
        assert!(warning.contains("separator `:`"), "{warning}");

        let python = r#"[{"name": "x"}]"#;
        separator_warning(python).expect("python style");
    }

    #[test]
    fn separators_inside_strings_are_not_flagged() {
        separator_warning(r#"{"a": "x, y: z"}"#).expect("commas in strings are data");
    }

    #[test]
    fn trailing_separator_before_a_brace_is_allowed() {
        // Indented output has `\n` after the comma, and the last member has none.
        separator_warning("{\n  \"a\": 1\n}").expect("indented form is not compact");
    }

    #[test]
    fn non_ascii_is_written_as_utf8() {
        assert_eq!(
            render_column(&json!({"name": "基努·里维斯"})),
            r#"{"name": "基努·里维斯"}"#
        );
        assert!(!render_column(&json!("黑客帝国")).contains("\\u"));
    }

    #[test]
    fn control_characters_use_pythons_escapes() {
        assert_eq!(render_column(&json!("a\tb\nc")), r#""a\tb\nc""#);
        assert_eq!(render_column(&json!("\u{1}")), r#""\u0001""#);
        // `/` and DEL are not escaped by `ensure_ascii=False`.
        assert_eq!(render_column(&json!("a/b")), r#""a/b""#);
        assert_eq!(render_column(&json!("a\u{7f}b")), "\"a\u{7f}b\"");
    }

    #[test]
    fn floats_are_outside_this_helpers_contract() {
        assert!(renders_floats_exactly(&json!({"n": 1})));
        assert!(renders_floats_exactly(&json!([{"s": "x", "b": true}])));
        assert!(!renders_floats_exactly(&json!({"score": 8.26})));
        assert!(!renders_floats_exactly(&json!([1.0])));
    }

    #[test]
    fn integers_keep_their_form() {
        assert_eq!(render_column(&json!({"n": 0})), r#"{"n": 0}"#);
        assert_eq!(render_column(&json!([1, 2, 3])), "[1, 2, 3]");
        assert!(renders_floats_exactly(&json!({"n": 0})));
    }

    #[test]
    fn parse_column_reads_a_recorded_value() {
        // Corpus seq 34, `movies[0].cast`.
        let text = r#"[{"name": "基努·里维斯", "character": "Neo", "id": 6384, "person_id": "6384", "profile_path": "https://image.tmdb.org/t/p/w185/8RZLOyYGsoRe9p44q3xin9QkMHv.jpg"}]"#;
        let value = parse_column(text).expect("valid");
        assert_eq!(value[0]["character"], "Neo");
        // Round-tripping the parsed value gives the recorded bytes back.
        assert_eq!(render_column(&value), text);
    }

    #[test]
    fn parse_column_reports_bad_input() {
        let error = parse_column("{not json").expect_err("must fail");
        assert!(error.to_string().contains("not valid JSON"), "{error}");
        assert!(error.text.contains("not json"));
    }

    #[test]
    fn long_errors_are_truncated() {
        let long = "x".repeat(500);
        let error = parse_column(&long).expect_err("must fail");
        assert!(error.to_string().chars().count() < 300);
    }
}
