//! The JSONPath subset used by `contracts/diff-rules.yaml`.
//!
//! Every path in the rules file has the shape `$`, `$.a.b`, `$.a[*].b` or
//! `$[*].a`: root, named keys, and a single-level array wildcard. That is all the
//! rules need (`normalization.timestamps.http_paths`,
//! `normalization.identifiers.paths`, `normalization.text_paths`,
//! `normalization.nondeterministic_choice.choices`, `diff_rules[*].compare`
//! collections). Implementing the subset keeps the harness dependency-free and
//! makes an out-of-subset path in the rules file a hard error instead of a
//! silently-matching-everything wildcard.
//!
//! Paths are also *printed* in this form so a report entry says exactly which
//! rule path matched.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Key(String),
    Wildcard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    pub source: String,
    pub segments: Vec<Segment>,
}

impl Path {
    pub fn parse(text: &str) -> Result<Self, String> {
        let Some(mut rest) = text.strip_prefix('$') else {
            return Err(format!("path `{text}` does not start with `$`"));
        };
        let mut segments = Vec::new();
        loop {
            if rest.is_empty() {
                break;
            }
            if let Some(stripped) = rest.strip_prefix("[*]") {
                segments.push(Segment::Wildcard);
                rest = stripped;
                // The following `.key` is handled by the next iteration.
                continue;
            }
            let Some(stripped) = rest.strip_prefix('.') else {
                return Err(format!(
                    "path `{text}`: expected `.` or `[*]`, found `{rest}`"
                ));
            };
            rest = stripped;
            if let Some(stripped) = rest.strip_prefix("[*]") {
                segments.push(Segment::Wildcard);
                rest = stripped;
                continue;
            }
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            let key = &rest[..end];
            if key.is_empty() {
                return Err(format!("path `{text}`: empty key"));
            }
            segments.push(Segment::Key(key.to_string()));
            rest = &rest[end..];
        }
        Ok(Path {
            source: text.to_string(),
            segments,
        })
    }

    /// Every string addressed by this path, at any depth below the addressed
    /// values.
    ///
    /// `first()` returns only the first wildcard match, which is wrong for a
    /// candidate set: `$.tree[*].children[*].cover` has to contribute *every*
    /// child's cover, otherwise a random pick from the second child would look
    /// like it came from nowhere.
    pub fn collect_strings(&self, root: &Value) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        collect_into(root, &self.segments, &mut out);
        out
    }

    /// First value addressed by this path, if any.
    pub fn first<'a>(&self, root: &'a Value) -> Option<&'a Value> {
        let mut found = None;
        visit_read(root, &self.segments, &mut |value| {
            if found.is_none() {
                found = Some(value);
            }
        });
        found
    }

    /// Replace every value addressed by this path.
    pub fn map(&self, root: &mut Value, mut f: impl FnMut(&Value) -> Value) {
        let segments = self.segments.clone();
        visit_at(root, &segments, &mut |value| {
            let replacement = f(value);
            *value = replacement;
        });
    }
}

fn collect_into(value: &Value, segments: &[Segment], out: &mut std::collections::BTreeSet<String>) {
    let Some((head, tail)) = segments.split_first() else {
        collect_leaves(value, out);
        return;
    };
    match head {
        Segment::Key(key) => {
            if let Value::Object(map) = value {
                if let Some(child) = map.get(key) {
                    collect_into(child, tail, out);
                }
            }
        }
        Segment::Wildcard => {
            if let Value::Array(items) = value {
                for item in items {
                    collect_into(item, tail, out);
                }
            }
        }
    }
}

fn collect_leaves(value: &Value, out: &mut std::collections::BTreeSet<String>) {
    match value {
        Value::String(text) => {
            out.insert(text.clone());
        }
        Value::Array(items) => {
            for item in items {
                collect_leaves(item, out);
            }
        }
        Value::Object(map) => {
            // A candidate path may address objects whose strings live one level
            // deeper (`children[*]` as a whole); take every string inside.
            for item in map.values() {
                collect_leaves(item, out);
            }
        }
        _ => {}
    }
}

fn visit_read<'a>(value: &'a Value, segments: &[Segment], visit: &mut dyn FnMut(&'a Value)) {
    let Some((head, tail)) = segments.split_first() else {
        visit(value);
        return;
    };
    match head {
        Segment::Key(key) => {
            if let Value::Object(map) = value {
                if let Some(child) = map.get(key) {
                    visit_read(child, tail, visit);
                }
            }
        }
        Segment::Wildcard => {
            if let Value::Array(items) = value {
                for item in items {
                    visit_read(item, tail, visit);
                }
            }
        }
    }
}

fn visit_at(value: &mut Value, segments: &[Segment], visit: &mut dyn FnMut(&mut Value)) {
    let Some((head, tail)) = segments.split_first() else {
        visit(value);
        return;
    };
    match head {
        Segment::Key(key) => {
            if let Value::Object(map) = value {
                if let Some(child) = map.get_mut(key) {
                    visit_at(child, tail, visit);
                }
            }
        }
        Segment::Wildcard => {
            // A wildcard over a non-array is a no-op rather than an error: the same
            // rule path may be applied to responses of different shapes, and "absent"
            // must stay distinguishable from "mismatched".
            if let Value::Array(items) = value {
                for item in items.iter_mut() {
                    visit_at(item, tail, visit);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_the_shapes_used_by_the_rules_file() {
        for text in [
            "$",
            "$.token",
            "$.movies[*].created_at",
            "$[*].password_hash",
            "$.tree[*].children[*].cover",
            "$.items[*].error",
        ] {
            Path::parse(text).unwrap_or_else(|error| panic!("{text}: {error}"));
        }
        assert!(Path::parse("movies[*]").is_err());
        assert!(Path::parse("$.").is_err());
    }

    #[test]
    fn maps_every_wildcard_occurrence() {
        let mut value = json!({"movies": [{"created_at": "a"}, {"created_at": "b"}]});
        let path = Path::parse("$.movies[*].created_at").unwrap();
        path.map(&mut value, |_| json!("<now>"));
        assert_eq!(
            value,
            json!({"movies": [{"created_at": "<now>"}, {"created_at": "<now>"}]})
        );
    }

    #[test]
    fn a_wildcard_over_a_non_array_is_a_noop() {
        let mut value = json!({"movies": 3});
        Path::parse("$.movies[*].created_at")
            .unwrap()
            .map(&mut value, |_| json!("x"));
        assert_eq!(value, json!({"movies": 3}));
    }

    #[test]
    fn collect_strings_gathers_every_wildcard_match() {
        let value = json!({
            "tree": [
                {"children": [{"cover": "a"}, {"cover": "b"}]},
                {"children": [{"cover": "c"}]}
            ]
        });
        let found = Path::parse("$.tree[*].children[*].cover")
            .unwrap()
            .collect_strings(&value);
        assert_eq!(found.into_iter().collect::<Vec<_>>(), vec!["a", "b", "c"]);
    }

    #[test]
    fn reads_the_first_match() {
        let value = json!({"token": "abc", "expires_at": 12});
        assert_eq!(
            Path::parse("$.token").unwrap().first(&value),
            Some(&json!("abc"))
        );
        assert_eq!(Path::parse("$.nope").unwrap().first(&value), None);
    }
}
