//! D2 acceptance: [`mt_store::py_json_dumps`] must be **byte-identical** to
//! CPython's `json.dumps(..., ensure_ascii=False)`.
//!
//! The expectations in `tests/fixtures/pyjson/vectors.json` are not hand-written:
//! `tools/make_pyjson_vectors.py` runs the real `json` module (Python version is
//! recorded in the file) over a corpus that targets the places where a
//! re-implementation drifts — separators, the escape set, `ensure_ascii=False`,
//! and `float.__repr__`'s notation thresholds.
//!
//! Regenerating:
//!
//! ```text
//! python3.11 rust/crates/mt-store/tools/make_pyjson_vectors.py
//! ```
//!
//! Then `cargo test -p mt-store --test pyjson_python_parity`.

use std::path::{Path, PathBuf};

use mt_store::pyjson::{py_json_dumps, py_json_dumps_indent2, Value};
use mt_store::pyjson_parse::parse_json;

fn vectors_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("pyjson")
        .join("vectors.json")
}

fn as_object(value: &Value) -> &[(String, Value)] {
    match value {
        Value::Object(pairs) => pairs,
        other => panic!("expected an object, got {other:?}"),
    }
}

fn lookup<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    as_object(value)
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn string_of(value: &Value) -> String {
    value.as_str().unwrap_or("").to_owned()
}

#[test]
fn serde_round_trip_preserves_python_object_order() {
    let python = r#"{"z": 2, "a": {"y": 0, "b": 1}}"#;
    let parsed: serde_json::Value = serde_json::from_str(python).expect("valid Python JSON");
    let wire = serde_json::to_string(&parsed).expect("serializable value");
    let value = parse_json(&wire).expect("valid wire JSON");
    assert_eq!(py_json_dumps(&value), python);
}

#[test]
fn every_vector_matches_cpython_byte_for_byte() {
    let path = vectors_path();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let document = parse_json(&text).expect("vectors.json is valid JSON");
    let vectors = lookup(&document, "vectors").expect("vectors array");
    let Value::Array(vectors) = vectors else {
        panic!("`vectors` must be an array");
    };

    let mut compared = 0;
    let mut failures = Vec::new();
    for vector in vectors {
        let name = string_of(lookup(vector, "name").expect("name"));
        let expected = string_of(lookup(vector, "compact").expect("compact"));
        let value = lookup(vector, "value").expect("value").clone();
        let actual = py_json_dumps(&value);
        if actual != expected {
            failures.push(format!(
                "`{name}`\n  value:    {value:?}\n  expected: {expected}\n  actual:   {actual}"
            ));
            continue;
        }
        // The `indent=2, sort_keys=True` form used by the B6 golden writer.
        let expected_pretty = string_of(lookup(vector, "indent2_sorted").expect("indent2_sorted"));
        let actual_pretty = py_json_dumps_indent2(&sort_keys(&value));
        if actual_pretty != expected_pretty {
            failures.push(format!(
                "`{name}` (indent=2, sort_keys=True)\n  expected: {expected_pretty}\n  actual:   {actual_pretty}"
            ));
            continue;
        }
        compared += 1;
    }

    if !failures.is_empty() {
        panic!(
            "{} of {} vectors differ from CPython:\n\n{}",
            failures.len(),
            compared + failures.len(),
            failures.join("\n\n")
        );
    }
    assert!(
        compared >= 50,
        "expected at least 50 vectors, saw {compared}"
    );
    println!("{compared} py_json vectors byte-identical to CPython");
}

/// The float formatter against a 426-case corpus produced by CPython itself.
///
/// `float.__repr__` is the single hardest part of the contract: Rust's `{}` never
/// switches to exponential notation and drops the `.0` on integral values, while
/// Python switches outside `1e-4 <= |x| < 1e16` and keeps the `.0`. A 400-value
/// random-bit-pattern corpus is what actually exercises the boundaries.
#[test]
fn float_formatting_matches_cpython_repr() {
    let path = vectors_path().with_file_name("float_corpus.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let document = parse_json(&text).expect("float_corpus.json is valid JSON");
    let cases = lookup(&document, "cases").expect("cases array");
    let Value::Array(cases) = cases else {
        panic!("`cases` must be an array");
    };

    let mut failures = Vec::new();
    for case in cases {
        let expected = string_of(lookup(case, "repr").expect("repr"));
        let value = lookup(case, "value")
            .and_then(Value::as_f64)
            .unwrap_or_else(|| panic!("case has no float value: {case:?}"));
        let actual = py_json_dumps(&Value::Float(value));
        if actual != expected {
            failures.push(format!("{value:?}: expected {expected}, got {actual}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} float cases differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
    assert!(cases.len() >= 400, "expected at least 400 cases");
    println!("{} float cases byte-identical to CPython", cases.len());
}

/// `json.dumps(..., sort_keys=True)`'s ordering.
fn sort_keys(value: &Value) -> Value {
    match value {
        Value::Object(pairs) => {
            let mut sorted: Vec<(String, Value)> = pairs
                .iter()
                .map(|(key, item)| (key.clone(), sort_keys(item)))
                .collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

/// The separator rule from §1.2, spelled out as its own test so a regression
/// names the actual cause instead of a 400-line diff.
#[test]
fn separators_are_comma_space_and_colon_space() {
    let value = parse_json(r#"{"a": [1, 2, 3], "b": {"c": 4}}"#).expect("json");
    assert_eq!(
        py_json_dumps(&value),
        r#"{"a": [1, 2, 3], "b": {"c": 4}}"#,
        "Python's default separators are `\", \"` and `\": \"`"
    );
}

/// `ensure_ascii=False` writes UTF-8 directly; this is the property that makes
/// `cast`/`crew`/`local_metadata` byte-compatible.
#[test]
fn non_ascii_is_never_escaped() {
    let value = Value::object([("标题", Value::from("中文 🎬"))]);
    let text = py_json_dumps(&value);
    assert_eq!(text, r#"{"标题": "中文 🎬"}"#);
    assert!(
        !text.contains("\\u"),
        "no \\u escapes with ensure_ascii=False"
    );
}

/// Key order is insertion order and is *not* sorted, which is why
/// `local_metadata` needs an ordered map.
#[test]
fn key_order_is_preserved_not_sorted() {
    let value = parse_json(r#"{"z": 1, "a": 2, "m": 3}"#).expect("json");
    assert_eq!(py_json_dumps(&value), r#"{"z": 1, "a": 2, "m": 3}"#);
}

/// Round-tripping a golden JSON column through parse → dumps must reproduce the
/// Python text exactly. The three columns below are the ones
/// `05-data-compat.md` §1 names.
#[test]
fn database_json_columns_round_trip() {
    let cases = [
        (
            r#"[{"name": "Cast A", "role": "Lead"}]"#,
            r#"[{"name": "Cast A", "role": "Lead"}]"#,
        ),
        (
            r#"[{"job": "Director", "name": "Director A"}]"#,
            r#"[{"job": "Director", "name": "Director A"}]"#,
        ),
        (
            r#"{"fanart_local": "fanart-alpha"}"#,
            r#"{"fanart_local": "fanart-alpha"}"#,
        ),
        ("[]", "[]"),
        ("{}", "{}"),
        (r#"[1, 2, 13]"#, "[1, 2, 13]"),
    ];
    for (source, expected) in cases {
        let value = parse_json(source).expect("json");
        assert_eq!(py_json_dumps(&value), expected, "source: {source}");
    }
}
