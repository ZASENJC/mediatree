//! The comparison stage: structural, fail-closed, no tolerance.
//!
//! `08-verification.md` section 2 and `comparison` in
//! `contracts/diff-rules.yaml` fix the rules this module implements:
//!
//! * status codes must be **identical** (including "both failed at the transport
//!   layer", which is a real observation, not a skip);
//! * JSON is compared recursively, with `int` and `float` **distinct** and
//!   `null` **distinct from an absent key**;
//! * byte streams are compared by length then sha256 (A6 kept only digests, so
//!   that is the granularity available — a length mismatch is reported
//!   separately because it is the more actionable of the two);
//! * object key order is ignored, array order is preserved (except where the
//!   normalization stage already sorted a declared-unordered collection);
//! * there is no sampling, no percentage tolerance, no similarity score
//!   (`policy.percent_tolerance: forbidden`).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::normalize::{Body, Observed};
use crate::rules::Ruleset;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DifferenceKind {
    Status,
    Header,
    JsonValue,
    JsonType,
    JsonMissing,
    ArrayLength,
    BodyKind,
    BytesLength,
    BytesDigest,
    Transport,
    TextValue,
}

impl DifferenceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            DifferenceKind::Status => "status",
            DifferenceKind::Header => "header",
            DifferenceKind::JsonValue => "json-value",
            DifferenceKind::JsonType => "json-type",
            DifferenceKind::JsonMissing => "json-missing",
            DifferenceKind::ArrayLength => "array-length",
            DifferenceKind::BodyKind => "body-kind",
            DifferenceKind::BytesLength => "bytes-length",
            DifferenceKind::BytesDigest => "bytes-digest",
            DifferenceKind::Transport => "transport",
            DifferenceKind::TextValue => "text-value",
        }
    }
}

/// One concrete difference. `path` is a JSONPath into the response body, or a
/// pseudo-path (`response.status`, `response.headers.content-type`) for the
/// non-body parts, so a report can point at it without prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    pub kind: DifferenceKind,
    pub path: String,
    pub left: String,
    pub right: String,
}

impl Difference {
    pub fn render(&self) -> String {
        format!(
            "{} at {}: left={} right={}",
            self.kind.as_str(),
            self.path,
            self.left,
            self.right
        )
    }

    /// Which DIFF id (if any) can plausibly explain this difference.
    ///
    /// Deliberately *not* a list of ids the corpus declared: the corpus
    /// declaration is advisory (A6 recorded it for documentation), and letting it
    /// grant a waiver would bypass `diff-rules.yaml`. The mapping below is a
    /// narrow, auditable correspondence to a rule whose `scope.routes` already
    /// contains this route; `waive.rs` then also has to satisfy the rule's
    /// `require` block.
    pub fn candidate_diffs(&self) -> Vec<&'static str> {
        match (self.kind.clone(), self.path.as_str()) {
            // DIFF-001 covers the whole Range matrix, including the 416/200
            // branches and the transport-level disconnect Python produces on
            // `bytes=200-100`.
            (DifferenceKind::Status, _) => vec!["DIFF-001", "DIFF-048"],
            (DifferenceKind::Transport, _) => vec!["DIFF-001"],
            (DifferenceKind::Header, path) if path.contains("content-range") => vec!["DIFF-001"],
            (DifferenceKind::Header, path) if path.contains("content-disposition") => {
                vec!["DIFF-002"]
            }
            (DifferenceKind::BytesDigest | DifferenceKind::BytesLength, _) => vec!["DIFF-002"],
            _ => Vec::new(),
        }
    }
}

/// Compare two normalized observations and return every difference.
///
/// `expect_transport_failure` tells the comparison that a transport-level failure is
/// the *expected* outcome for this case (A6 recorded `status: null` for it).
///
/// Two rules combine here and both matter:
///
/// * **A double transport failure is not a pass by default.** "Both servers refused
///   to answer" is not evidence that they behave the same; it is evidence that
///   neither was reached. Letting it count as equal turned a whole misconfigured run
///   into a silent success (observed: 250/250 cases "passed" with no response on
///   either side).
/// * **…unless the corpus says the request was *supposed* to be dropped.** Exactly one
///   recorded case is like that: `playback.stream.range-inverted`, where Python sends
///   a negative `Content-Length` and uvicorn closes the connection. Reproducing that
///   drop on both sides is correct, so it is a pass; a 416 on the right (what DIFF-001
///   asks Rust to return) is caught as a *status* difference instead.
pub fn compare(
    rules: &Ruleset,
    route_id: &str,
    left: &Observed,
    right: &Observed,
    expect_transport_failure: bool,
) -> Vec<Difference> {
    let mut differences = Vec::new();

    if left.status.is_none() && right.status.is_none() {
        if !expect_transport_failure {
            differences.push(Difference {
                kind: DifferenceKind::Transport,
                path: "response".to_string(),
                left: format!(
                    "no response ({})",
                    left.error
                        .clone()
                        .unwrap_or_else(|| "unknown error".to_string())
                ),
                right: format!(
                    "no response ({})",
                    right
                        .error
                        .clone()
                        .unwrap_or_else(|| "unknown error".to_string())
                ),
            });
        }
        return differences;
    }

    // ---- status ------------------------------------------------------------ //
    if left.status != right.status {
        differences.push(Difference {
            kind: DifferenceKind::Status,
            path: "response.status".to_string(),
            left: describe_status(left.status),
            right: describe_status(right.status),
        });
    }
    if left.error != right.error {
        // The *error text* is library-specific (`RemoteProtocolError: ...`), so it
        // is not compared; only "did it fail" is. Status comparison above already
        // catches `Some(200)` vs `None`.
        let left_failed = left.error.is_some();
        let right_failed = right.error.is_some();
        if left_failed != right_failed {
            differences.push(Difference {
                kind: DifferenceKind::Transport,
                path: "response.error".to_string(),
                left: left.error.clone().unwrap_or_else(|| "<none>".to_string()),
                right: right.error.clone().unwrap_or_else(|| "<none>".to_string()),
            });
        }
    }

    // ---- headers ----------------------------------------------------------- //
    let ignore_content_length = rules.rules_for_route(route_id).iter().any(|rule| {
        // `compare.headers.Content-Length: ignore` — R-002 (streamed archive) and
        // R-013's `would_compare` both disable it; only an approved waiver can.
        rule.grants_waiver()
            && rule
                .raw
                .get("compare")
                .and_then(|compare| compare.get("headers"))
                .and_then(|headers| headers.get("Content-Length"))
                .and_then(Value::as_str)
                == Some("ignore")
    });
    let header_names: Vec<String> = left
        .headers
        .keys()
        .chain(right.headers.keys())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    for name in header_names {
        if ignore_content_length && name == "content-length" {
            continue;
        }
        let left_value = left.headers.get(&name);
        let right_value = right.headers.get(&name);
        if left_value == right_value {
            continue;
        }
        differences.push(Difference {
            kind: DifferenceKind::Header,
            path: format!("response.headers.{name}"),
            left: left_value
                .cloned()
                .unwrap_or_else(|| "<absent>".to_string()),
            right: right_value
                .cloned()
                .unwrap_or_else(|| "<absent>".to_string()),
        });
    }

    // ---- body ------------------------------------------------------------- //
    compare_bodies(&mut differences, left, right);

    differences
}

fn describe_status(status: Option<u16>) -> String {
    match status {
        Some(code) => code.to_string(),
        None => "<no response>".to_string(),
    }
}

fn compare_bodies(differences: &mut Vec<Difference>, left: &Observed, right: &Observed) {
    match (&left.body, &right.body) {
        (Body::Json(left_value), Body::Json(right_value)) => {
            compare_json(differences, "$", left_value, right_value)
        }
        (Body::Text(left_text), Body::Text(right_text)) => {
            if left_text != right_text {
                differences.push(Difference {
                    kind: DifferenceKind::TextValue,
                    path: "$".to_string(),
                    left: truncate(left_text),
                    right: truncate(right_text),
                });
            }
        }
        (
            Body::Digest {
                sha256: left_sha,
                length: left_length,
            },
            Body::Digest {
                sha256: right_sha,
                length: right_length,
            },
        ) => {
            if left_length != right_length {
                differences.push(Difference {
                    kind: DifferenceKind::BytesLength,
                    path: "response.body.length".to_string(),
                    left: left_length.to_string(),
                    right: right_length.to_string(),
                });
            }
            if left_sha != right_sha {
                differences.push(Difference {
                    kind: DifferenceKind::BytesDigest,
                    path: "response.body.sha256".to_string(),
                    left: truncate(left_sha),
                    right: truncate(right_sha),
                });
            }
        }
        (Body::Transport, Body::Transport) => {}
        (left_body, right_body) => {
            differences.push(Difference {
                kind: DifferenceKind::BodyKind,
                path: "response.body".to_string(),
                left: left_body.kind(),
                right: right_body.kind(),
            });
        }
    }
}

impl Body {
    fn kind(&self) -> String {
        match self {
            Body::Json(_) => "json".to_string(),
            Body::Text(_) => "text".to_string(),
            Body::Digest { .. } => "bytes".to_string(),
            Body::Transport => "transport-error".to_string(),
        }
    }
}

/// Recursive JSON comparison with `int`/`float` and `null`/missing kept distinct.
pub fn compare_json(differences: &mut Vec<Difference>, path: &str, left: &Value, right: &Value) {
    match (left, right) {
        (Value::Object(left_map), Value::Object(right_map)) => {
            for (key, left_value) in left_map {
                let child = child_path(path, key);
                match right_map.get(key) {
                    // `null` vs absent key is a difference (08 section 2), and the
                    // message says which side is missing.
                    None => differences.push(Difference {
                        kind: DifferenceKind::JsonMissing,
                        path: child,
                        left: summarize(left_value),
                        right: "<absent>".to_string(),
                    }),
                    Some(right_value) => compare_json(differences, &child, left_value, right_value),
                }
            }
            for key in right_map.keys() {
                if !left_map.contains_key(key) {
                    differences.push(Difference {
                        kind: DifferenceKind::JsonMissing,
                        path: child_path(path, key),
                        left: "<absent>".to_string(),
                        right: summarize(&right_map[key]),
                    });
                }
            }
        }
        (Value::Array(left_items), Value::Array(right_items)) => {
            if left_items.len() != right_items.len() {
                differences.push(Difference {
                    kind: DifferenceKind::ArrayLength,
                    path: path.to_string(),
                    left: left_items.len().to_string(),
                    right: right_items.len().to_string(),
                });
            }
            for (index, (left_item, right_item)) in
                left_items.iter().zip(right_items.iter()).enumerate()
            {
                compare_json(
                    differences,
                    &format!("{path}[{index}]"),
                    left_item,
                    right_item,
                );
            }
        }
        (Value::Number(left_number), Value::Number(right_number)) => {
            // `1` and `1.0` must differ: `progress_percent` is an `int` in one
            // query and a `float` expression in another, and the JSON type is part
            // of the contract (comparison.number_repr).
            if number_kind(left_number) != number_kind(right_number) || left_number != right_number
            {
                differences.push(Difference {
                    kind: if number_kind(left_number) != number_kind(right_number) {
                        DifferenceKind::JsonType
                    } else {
                        DifferenceKind::JsonValue
                    },
                    path: path.to_string(),
                    left: format_number(left_number),
                    right: format_number(right_number),
                });
            }
        }
        (Value::String(left_text), Value::String(right_text)) => {
            if left_text != right_text {
                differences.push(Difference {
                    kind: DifferenceKind::JsonValue,
                    path: path.to_string(),
                    left: truncate(left_text),
                    right: truncate(right_text),
                });
            }
        }
        (Value::Bool(left_flag), Value::Bool(right_flag)) => {
            if left_flag != right_flag {
                differences.push(Difference {
                    kind: DifferenceKind::JsonValue,
                    path: path.to_string(),
                    left: left_flag.to_string(),
                    right: right_flag.to_string(),
                });
            }
        }
        (Value::Null, Value::Null) => {}
        (left_value, right_value) => {
            differences.push(Difference {
                kind: DifferenceKind::JsonType,
                path: path.to_string(),
                left: format!("{}:{}", type_name(left_value), summarize(left_value)),
                right: format!("{}:{}", type_name(right_value), summarize(right_value)),
            });
        }
    }
}

fn child_path(parent: &str, key: &str) -> String {
    if key
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        format!("{parent}.{key}")
    } else {
        format!("{parent}[\"{}\"]", key.replace('"', "\\\""))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumberKind {
    Integer,
    Float,
}

fn number_kind(number: &serde_json::Number) -> NumberKind {
    if number.is_i64() || number.is_u64() {
        NumberKind::Integer
    } else {
        NumberKind::Float
    }
}

fn format_number(number: &serde_json::Number) -> String {
    match number_kind(number) {
        NumberKind::Integer => format!("{}(int)", number),
        NumberKind::Float => format!("{}(float)", number),
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(number) => match number_kind(number) {
            NumberKind::Integer => "int",
            NumberKind::Float => "float",
        },
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn summarize(value: &Value) -> String {
    match value {
        Value::String(text) => truncate(text),
        Value::Null => "null".to_string(),
        other => truncate(&other.to_string()),
    }
}

/// Keep report entries readable: a 100 KB log line must not become the report.
fn truncate(text: &str) -> String {
    const LIMIT: usize = 300;
    if text.chars().count() <= LIMIT {
        return text.to_string();
    }
    let head: String = text.chars().take(LIMIT).collect();
    format!("{head}…({} chars)", text.chars().count())
}

/// Case-insensitive header map from a live response, keeping the first value of
/// a repeated header (the corpus recorded one value per header).
pub fn headers_from_pairs(pairs: &[(String, String)]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (name, value) in pairs {
        map.entry(name.to_ascii_lowercase())
            .or_insert_with(|| value.clone());
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::Observed;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn observed(value: Value) -> Observed {
        Observed::from_json(Some(200), BTreeMap::new(), value)
    }

    fn diff(left: Value, right: Value) -> Vec<Difference> {
        let mut out = Vec::new();
        compare_json(&mut out, "$", &left, &right);
        out
    }

    #[test]
    fn identical_documents_have_no_differences() {
        let value = json!({"a": [1, "x", null], "b": {"c": true}});
        assert!(diff(value.clone(), value).is_empty());
    }

    #[test]
    fn int_and_float_are_distinct() {
        let differences = diff(json!({"n": 1}), json!({"n": 1.0}));
        assert_eq!(differences.len(), 1, "{differences:?}");
        assert_eq!(differences[0].kind, DifferenceKind::JsonType);
        assert_eq!(differences[0].path, "$.n");
        assert!(differences[0].left.contains("int"));
        assert!(differences[0].right.contains("float"));
    }

    #[test]
    fn null_and_an_absent_key_are_distinct_in_both_directions() {
        let left_null = diff(json!({"n": null}), json!({}));
        assert_eq!(left_null.len(), 1);
        assert_eq!(left_null[0].kind, DifferenceKind::JsonMissing);
        assert_eq!(left_null[0].right, "<absent>");

        let right_null = diff(json!({}), json!({"n": null}));
        assert_eq!(right_null.len(), 1);
        assert_eq!(right_null[0].left, "<absent>");
        assert_eq!(right_null[0].right, "null");
    }

    #[test]
    fn an_extra_array_element_is_reported_as_a_length_difference() {
        let differences = diff(json!({"a": [1, 2]}), json!({"a": [1, 2, 3]}));
        assert!(differences
            .iter()
            .any(|difference| difference.kind == DifferenceKind::ArrayLength
                && difference.path == "$.a"));
    }

    #[test]
    fn array_order_matters_unless_normalization_sorted_it() {
        let differences = diff(json!({"a": [1, 2]}), json!({"a": [2, 1]}));
        assert_eq!(differences.len(), 2, "{differences:?}");
    }

    #[test]
    fn object_key_order_is_ignored() {
        assert!(diff(json!({"a": 1, "b": 2}), json!({"b": 2, "a": 1})).is_empty());
    }

    #[test]
    fn string_values_and_types_are_reported_with_their_path() {
        let differences = diff(json!({"a": {"b": "x"}}), json!({"a": {"b": "y"}}));
        assert_eq!(
            differences,
            vec![Difference {
                kind: DifferenceKind::JsonValue,
                path: "$.a.b".to_string(),
                left: "x".to_string(),
                right: "y".to_string(),
            }]
        );
        let typed = diff(json!({"a": "1"}), json!({"a": 1}));
        assert_eq!(typed[0].kind, DifferenceKind::JsonType);
    }

    #[test]
    fn status_and_header_differences_are_reported() {
        let rules = crate::rules::Ruleset {
            document: json!({}),
            rules: vec![],
            by_diff: BTreeMap::new(),
            registry: BTreeMap::new(),
        };
        let mut left = observed(json!({}));
        left.headers
            .insert("content-type".into(), "application/json".into());
        let mut right = Observed::from_json(Some(404), BTreeMap::new(), json!({}));
        right
            .headers
            .insert("content-type".into(), "text/plain".into());
        let differences = compare(&rules, "catalog.detail", &left, &right, false);
        assert!(differences
            .iter()
            .any(|difference| difference.kind == DifferenceKind::Status));
        assert!(differences
            .iter()
            .any(|difference| difference.path == "response.headers.content-type"));
    }

    #[test]
    fn byte_streams_compare_length_before_digest() {
        let rules = crate::rules::Ruleset {
            document: json!({}),
            rules: vec![],
            by_diff: BTreeMap::new(),
            registry: BTreeMap::new(),
        };
        let digest = |sha: &str, length: u64| Observed {
            status: Some(200),
            headers: BTreeMap::new(),
            body: Body::Digest {
                sha256: sha.to_string(),
                length,
            },
            error: None,
            body_normalized: false,
        };
        let differences = compare(
            &rules,
            "playback.stream",
            &digest("a", 10),
            &digest("b", 11),
            false,
        );
        assert_eq!(differences[0].kind, DifferenceKind::BytesLength);
        assert_eq!(differences[1].kind, DifferenceKind::BytesDigest);
    }

    #[test]
    fn a_transport_error_on_both_sides_is_not_a_pass() {
        // This is the "whole run silently succeeds" failure: if both sides fail to
        // answer, nothing was compared. It must fail, even though "left == right".
        let rules = crate::rules::Ruleset {
            document: json!({}),
            rules: vec![],
            by_diff: BTreeMap::new(),
            registry: BTreeMap::new(),
        };
        let failed = || Observed {
            status: None,
            headers: BTreeMap::new(),
            body: Body::Transport,
            error: Some("connection refused".into()),
            body_normalized: false,
        };
        let differences = compare(&rules, "catalog.movies", &failed(), &failed(), false);
        assert_eq!(differences.len(), 1, "{differences:?}");
        assert_eq!(differences[0].kind, DifferenceKind::Transport);
        assert!(differences[0].left.contains("connection refused"));

        // …but when the corpus recorded the drop as the expected outcome, both sides
        // dropping is a pass: that is the reproducing-the-bug case.
        let expected = compare(&rules, "playback.stream", &failed(), &failed(), true);
        assert!(expected.is_empty(), "{expected:?}");
    }

    #[test]
    fn a_transport_error_on_one_side_only_is_a_difference() {
        let rules = crate::rules::Ruleset {
            document: json!({}),
            rules: vec![],
            by_diff: BTreeMap::new(),
            registry: BTreeMap::new(),
        };
        let left = Observed {
            status: None,
            headers: BTreeMap::new(),
            body: Body::Transport,
            error: Some("connection reset".into()),
            body_normalized: false,
        };
        let right = observed(json!({}));
        let differences = compare(&rules, "playback.stream", &left, &right, false);
        assert!(differences
            .iter()
            .any(|difference| difference.kind == DifferenceKind::Transport));
    }

    #[test]
    fn unicode_paths_are_rendered_readably() {
        let differences = diff(json!({"标题": "a"}), json!({"标题": "b"}));
        assert_eq!(differences[0].path, "$[\"标题\"]");
    }
}
