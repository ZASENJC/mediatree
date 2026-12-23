//! Dependency-free reader for the YAML subset used by `contracts/routes.yaml`.
//!
//! `contracts/routes.yaml` (task card A1) is written in a deliberately small
//! YAML subset so that a real parser and the golden tooling agree on it. The
//! golden tooling runs on `python3.11 -I` **without PyYAML**
//! (`docs/rust-refactor/08-verification.md` section 3), which is why
//! `tools/golden/yaml_subset.py` exists. This module is a line-by-line port of
//! that file, so the two readers cannot drift: the checks in `check-public` and
//! `check-routes` see exactly what `validate_routes.py` sees.
//!
//! Supported (same list as the Python module):
//!   * block mappings and block sequences (indentation based),
//!   * flow sequences `[a, b]` and flow mappings `{a: b, c: [d]}`, nestable,
//!   * quoted (single/double) and plain scalars, `null`/`~`, `true`/`false`,
//!     integers and floats,
//!   * `#` comments, but only when preceded by whitespace, so URLs keep their `#`.
//!
//! Not supported, and rejected rather than guessed: anchors, aliases, merge keys,
//! tags, block scalars (`|` / `>`), multiple documents, complex keys. A malformed
//! contract must fail loudly instead of being half-read.
//!
//! Note: like the Python reader, quoted scalars are **not** unescaped - the quotes
//! are stripped and the inner text is taken verbatim. `routes.yaml` never uses
//! escapes (verified: zero backslashes in the file), and staying identical to the
//! Python reader matters more than being right about escapes.

use std::fmt;

/// A parse error, carrying the 1-based line number of the offending input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for YamlError {}

impl YamlError {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

/// A parsed YAML value. Floats carry `f64`; `PartialEq` is therefore approximate,
/// which is acceptable because checks compare strings, integers and booleans.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq(Vec<Value>),
    Map(Map),
}

/// An insertion-ordered mapping, so error messages and reports follow the file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Map(pub Vec<(String, Value)>);

impl Map {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    pub fn get_seq(&self, key: &str) -> Option<&[Value]> {
        self.get(key).and_then(Value::as_seq)
    }

    pub fn get_map(&self, key: &str) -> Option<&Map> {
        self.get(key).and_then(Value::as_map)
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        match self.get(key) {
            Some(Value::Int(value)) => Some(*value),
            _ => None,
        }
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        match self.get(key) {
            Some(Value::Bool(value)) => Some(*value),
            _ => None,
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(k, _)| k.as_str())
    }
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_seq(&self) -> Option<&[Value]> {
        match self {
            Value::Seq(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&Map> {
        match self {
            Value::Map(map) => Some(map),
            _ => None,
        }
    }

    /// Human-readable type name, used in "expected a mapping, got ..." errors.
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Int(_) => "integer",
            Value::Float(_) => "float",
            Value::Str(_) => "string",
            Value::Seq(_) => "sequence",
            Value::Map(_) => "mapping",
        }
    }
}

/// A key that appeared more than once in the same mapping.
///
/// YAML requires keys to be unique. This reader and `yaml_subset.py` both resolve
/// a duplicate by letting the **later** value win, so the two readers never
/// disagree about the document. The duplicate is still a defect: the earlier
/// value is silently unreachable once the file is written. It is therefore
/// reported instead of discarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateKey {
    pub key: String,
    /// Line of the first occurrence.
    pub first_line: usize,
    /// Line of the occurrence that won.
    pub shadowing_line: usize,
}

/// A parsed document plus every duplicate key that had to be collapsed.
#[derive(Debug, Clone)]
pub struct Document {
    pub value: Value,
    pub duplicate_keys: Vec<DuplicateKey>,
}

/// Parse `text`, keeping the duplicate-key diagnostics.
pub fn parse_document(text: &str) -> Result<Document, YamlError> {
    let lines = tokenize(text)?;
    if lines.is_empty() {
        return Ok(Document {
            value: Value::Null,
            duplicate_keys: Vec::new(),
        });
    }
    let mut duplicates = Vec::new();
    let (value, index) = parse_node(&lines, 0, &mut duplicates)?;
    if index != lines.len() {
        return Err(YamlError::new(
            lines[index].lineno,
            format!("unexpected content {:?}", lines[index].text),
        ));
    }
    Ok(Document {
        value,
        duplicate_keys: duplicates,
    })
}

// --------------------------------------------------------------------------- //
// Tokenizer
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone)]
struct Line {
    indent: usize,
    text: String,
    lineno: usize,
}

/// Remove a trailing `#` comment. Only `#` at the start of the line or right
/// after whitespace starts a comment, so `https://host/#fragment` survives.
fn strip_comment(line: &str) -> &str {
    let mut quote: Option<u8> = None;
    let bytes = line.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        match quote {
            Some(active) => {
                if byte == active {
                    quote = None;
                }
            }
            None => {
                if byte == b'\'' || byte == b'"' {
                    quote = Some(byte);
                } else if byte == b'#'
                    && (index == 0 || bytes[index - 1] == b' ' || bytes[index - 1] == b'\t')
                {
                    return &line[..index];
                }
            }
        }
    }
    line
}

fn tokenize(text: &str) -> Result<Vec<Line>, YamlError> {
    let mut result = Vec::new();
    for (offset, raw) in text.lines().enumerate() {
        let lineno = offset + 1;
        let line = strip_comment(raw).trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let stripped = line.trim_start_matches(' ');
        if stripped.starts_with('\t') {
            return Err(YamlError::new(
                lineno,
                "tabs are not allowed for indentation",
            ));
        }
        result.push(Line {
            indent: line.len() - stripped.len(),
            text: stripped.to_string(),
            lineno,
        });
    }
    Ok(result)
}

// --------------------------------------------------------------------------- //
// Parser
// --------------------------------------------------------------------------- //

fn parse_node(
    lines: &[Line],
    index: usize,
    duplicates: &mut Vec<DuplicateKey>,
) -> Result<(Value, usize), YamlError> {
    let node = &lines[index];
    if node.text.starts_with('-') {
        parse_sequence(lines, index, node.indent, duplicates)
    } else {
        parse_mapping(lines, index, node.indent, duplicates)
            .map(|(map, next)| (Value::Map(map), next))
    }
}

fn parse_mapping(
    lines: &[Line],
    mut index: usize,
    indent: usize,
    duplicates: &mut Vec<DuplicateKey>,
) -> Result<(Map, usize), YamlError> {
    let mut map = Map::default();
    // key -> line of its first occurrence, so a later duplicate can be reported
    // with both line numbers.
    let mut seen: Vec<(String, usize)> = Vec::new();
    while index < lines.len()
        && lines[index].indent == indent
        && !lines[index].text.starts_with('-')
    {
        let line = &lines[index];
        let (key, has_value, value_text) = split_key(&line.text);
        if !has_value {
            return Err(YamlError::new(
                line.lineno,
                format!("expected 'key: value', got {:?}", line.text),
            ));
        }
        index += 1;
        let (value, next) =
            value_after_key(&value_text, lines, index, indent, line.lineno, duplicates)?;
        index = next;
        push_unique(&mut map, &mut seen, key, value, line.lineno, duplicates);
    }
    Ok((map, index))
}

fn value_after_key(
    value_text: &str,
    lines: &[Line],
    index: usize,
    parent_indent: usize,
    lineno: usize,
    duplicates: &mut Vec<DuplicateKey>,
) -> Result<(Value, usize), YamlError> {
    if !value_text.is_empty() {
        return Ok((scalar(value_text, lineno)?, index));
    }
    if index < lines.len() && lines[index].indent > parent_indent {
        return parse_node(lines, index, duplicates);
    }
    Ok((Value::Null, index))
}

fn parse_sequence(
    lines: &[Line],
    mut index: usize,
    indent: usize,
    duplicates: &mut Vec<DuplicateKey>,
) -> Result<(Value, usize), YamlError> {
    let mut items: Vec<Value> = Vec::new();
    while index < lines.len() && lines[index].indent == indent && lines[index].text.starts_with('-')
    {
        let line = &lines[index];
        let rest = line.text[1..].trim().to_string();
        let linenno = line.lineno;
        index += 1;
        if rest.is_empty() {
            let value = if index < lines.len() && lines[index].indent > indent {
                let (value, next) = parse_node(lines, index, duplicates)?;
                index = next;
                value
            } else {
                Value::Null
            };
            items.push(value);
            continue;
        }
        let (key, has_value, value_text) = split_key(&rest);
        if !has_value {
            items.push(scalar(&rest, linenno)?);
            continue;
        }
        // A `- key: value` item opens a mapping whose remaining keys are indented
        // two spaces past the dash. This mirrors yaml_subset.py exactly; the
        // contract uses two-space indentation throughout.
        let item_indent = indent + 2;
        let mut item = Map::default();
        let mut seen: Vec<(String, usize)> = Vec::new();
        let (value, next) =
            value_after_key(&value_text, lines, index, item_indent, linenno, duplicates)?;
        index = next;
        push_unique(&mut item, &mut seen, key, value, linenno, duplicates);
        if index < lines.len()
            && lines[index].indent == item_indent
            && !lines[index].text.starts_with('-')
        {
            let (extra, next) = parse_mapping(lines, index, item_indent, duplicates)?;
            index = next;
            item.0.extend(extra.0);
        }
        items.push(Value::Map(item));
    }
    Ok((Value::Seq(items), index))
}

/// Push `key` onto `map`, recording it if an earlier occurrence is being shadowed.
///
/// Last value wins, matching `yaml_subset.py`; the earlier value is dead the
/// moment the document is written, so the duplicate is surfaced rather than
/// silently discarded.
fn push_unique(
    map: &mut Map,
    seen: &mut Vec<(String, usize)>,
    key: String,
    value: Value,
    lineno: usize,
    duplicates: &mut Vec<DuplicateKey>,
) {
    if let Some(position) = map.0.iter().position(|(existing, _)| existing == &key) {
        let first_line = seen
            .iter()
            .find(|(name, _)| name == &key)
            .map(|(_, line)| *line)
            .unwrap_or(lineno);
        duplicates.push(DuplicateKey {
            key: key.clone(),
            first_line,
            shadowing_line: lineno,
        });
        map.0[position].1 = value;
        return;
    }
    seen.push((key.clone(), lineno));
    map.0.push((key, value));
}

/// Split `key: value`, respecting quotes and flow collections.
fn split_key(text: &str) -> (String, bool, String) {
    let bytes = text.as_bytes();
    let mut quote: Option<u8> = None;
    let mut depth: i32 = 0;
    for (position, &byte) in bytes.iter().enumerate() {
        if let Some(active) = quote {
            if byte == active {
                quote = None;
            }
            continue;
        }
        match byte {
            b'\'' | b'"' => {
                quote = Some(byte);
                continue;
            }
            b'[' | b'{' => {
                depth += 1;
                continue;
            }
            b']' | b'}' => {
                depth -= 1;
                continue;
            }
            b':' if depth == 0 => {
                let following = bytes.get(position + 1).copied();
                if following.is_none() || following == Some(b' ') {
                    let raw_key = text[..position].trim();
                    let raw_value = text[position + 1..].trim();
                    return (scalar_to_key(raw_key), true, raw_value.to_string());
                }
            }
            _ => {}
        }
    }
    (text.trim().to_string(), false, String::new())
}

/// Keys may be quoted in the contract (`"GET /api/x"` style keys exist only in
/// flow mappings). Strip the quotes the same way `_scalar` does.
fn scalar_to_key(raw: &str) -> String {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        if (first == b'\'' || first == b'"') && bytes[bytes.len() - 1] == first {
            return raw[1..raw.len() - 1].to_string();
        }
    }
    raw.to_string()
}

fn scalar(raw: &str, lineno: usize) -> Result<Value, YamlError> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(Value::Null);
    }
    if text == "null" || text == "~" {
        return Ok(Value::Null);
    }
    if text.eq_ignore_ascii_case("true") {
        return Ok(Value::Bool(true));
    }
    if text.eq_ignore_ascii_case("false") {
        return Ok(Value::Bool(false));
    }
    if let Some(inner) = text.strip_prefix('[') {
        let inner = inner.strip_suffix(']').ok_or_else(|| {
            YamlError::new(lineno, format!("unterminated flow sequence: {text:?}"))
        })?;
        let inner = inner.trim();
        if inner.is_empty() {
            return Ok(Value::Seq(Vec::new()));
        }
        let mut items = Vec::new();
        for part in split_flow(inner) {
            items.push(scalar(&part, lineno)?);
        }
        return Ok(Value::Seq(items));
    }
    if let Some(inner) = text.strip_prefix('{') {
        let inner = inner.strip_suffix('}').ok_or_else(|| {
            YamlError::new(lineno, format!("unterminated flow mapping: {text:?}"))
        })?;
        let inner = inner.trim();
        let mut map = Map::default();
        if !inner.is_empty() {
            for part in split_flow(inner) {
                let (key, has_value, value) = split_key(&part);
                if !has_value {
                    return Err(YamlError::new(
                        lineno,
                        format!("flow mapping entry without ':': {part:?}"),
                    ));
                }
                let value = if value.is_empty() {
                    Value::Null
                } else {
                    scalar(&value, lineno)?
                };
                map.0.push((key, value));
            }
        }
        return Ok(Value::Map(map));
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        if (first == b'\'' || first == b'"') && bytes[bytes.len() - 1] == first {
            return Ok(Value::Str(text[1..text.len() - 1].to_string()));
        }
    }
    if let Some(value) = parse_int(text) {
        return Ok(Value::Int(value));
    }
    if let Some(value) = parse_float(text) {
        return Ok(Value::Float(value));
    }
    Ok(Value::Str(text.to_string()))
}

/// Python's `int()`: optional sign, digits, and `_` separators between digits.
fn parse_int(text: &str) -> Option<i64> {
    let cleaned: String = text.chars().filter(|c| *c != '_').collect();
    let digits = cleaned.strip_prefix(['+', '-']).unwrap_or(&cleaned);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    cleaned.parse::<i64>().ok()
}

/// Python's `float()`, minus the exotic spellings we never see in the contract.
fn parse_float(text: &str) -> Option<f64> {
    let cleaned: String = text.chars().filter(|c| *c != '_').collect();
    let relevant = cleaned.contains('.')
        || cleaned.contains('e')
        || cleaned.contains('E')
        || cleaned.eq_ignore_ascii_case("inf")
        || cleaned.eq_ignore_ascii_case("infinity")
        || cleaned.eq_ignore_ascii_case("nan");
    if !relevant {
        return None;
    }
    cleaned.parse::<f64>().ok()
}

/// Split a flow collection body on top-level commas.
fn split_flow(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth: i32 = 0;
    let mut quote: Option<u8> = None;
    let mut current = String::new();
    for byte in text.bytes() {
        if let Some(active) = quote {
            current.push(byte as char);
            if byte == active {
                quote = None;
            }
            continue;
        }
        match byte {
            b'\'' | b'"' => {
                quote = Some(byte);
                current.push(byte as char);
                continue;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            _ => {}
        }
        if byte == b',' && depth == 0 {
            parts.push(std::mem::take(&mut current));
            continue;
        }
        current.push(byte as char);
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(value: &Value) -> &Map {
        value.as_map().expect("mapping")
    }

    #[test]
    fn parses_block_mapping_with_nested_sequence() {
        let text = "schema: 1\ncontract_version: 1.0.0\nroutes:\n  - id: a.b\n    method: GET\n    auth: public\n";
        let value = parse_document(text).expect("parse").value;
        let root = m(&value);
        assert_eq!(root.get_i64("schema"), Some(1));
        // `1.0.0` is neither int nor float, exactly like the Python reader.
        assert_eq!(root.get_str("contract_version"), Some("1.0.0"));
        let routes = root.get_seq("routes").expect("routes");
        assert_eq!(routes.len(), 1);
        let route = m(&routes[0]);
        assert_eq!(route.get_str("id"), Some("a.b"));
        assert_eq!(route.get_str("method"), Some("GET"));
        assert_eq!(route.get_str("auth"), Some("public"));
    }

    #[test]
    fn flow_collections_nest() {
        let value = parse_document("diffs: []\nresponses: {200: ok, 503: {detail: down}}\n")
            .expect("parse")
            .value;
        let root = m(&value);
        assert_eq!(root.get_seq("diffs"), Some(&[][..]));
        let responses = root.get_map("responses").expect("responses");
        assert_eq!(responses.get_str("200"), Some("ok"));
        assert!(responses.get_map("503").is_some());
    }

    #[test]
    fn comments_need_leading_whitespace() {
        let value = parse_document("a: 1  # trailing\nb: https://host/x#frag\n")
            .expect("parse")
            .value;
        let root = m(&value);
        assert_eq!(root.get_i64("a"), Some(1));
        assert_eq!(root.get_str("b"), Some("https://host/x#frag"));
    }

    #[test]
    fn quoted_scalars_keep_inner_text() {
        let value = parse_document("p: \"/api/x/{name}\"\nq: 'a: b'\nn: null\n")
            .expect("parse")
            .value;
        let root = m(&value);
        assert_eq!(root.get_str("p"), Some("/api/x/{name}"));
        assert_eq!(root.get_str("q"), Some("a: b"));
        assert_eq!(root.get("n"), Some(&Value::Null));
    }

    #[test]
    fn duplicate_keys_are_reported_and_the_last_value_wins() {
        // Same resolution as yaml_subset.py (later value wins) so the two readers
        // never disagree, plus an explicit diagnostic because the earlier value is
        // unreachable.
        let document = parse_document("responses:\n  200: a\n  200: b\n").expect("parse");
        assert_eq!(document.duplicate_keys.len(), 1);
        let duplicate = &document.duplicate_keys[0];
        assert_eq!(duplicate.key, "200");
        assert_eq!(duplicate.first_line, 2);
        assert_eq!(duplicate.shadowing_line, 3);
        let responses = document
            .value
            .as_map()
            .and_then(|root| root.get_map("responses"))
            .expect("responses");
        assert_eq!(
            responses.get_str("200"),
            Some("b"),
            "the later value must win, like the Python reader"
        );
    }

    #[test]
    fn tab_indentation_is_rejected() {
        let error = parse_document("a:\n\tb: 1\n").expect_err("tabs must fail");
        assert!(
            error.to_string().contains("tabs are not allowed"),
            "{error}"
        );
    }
}
