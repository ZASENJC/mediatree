//! A parser for the YAML subset used by `contracts/diff-rules.yaml`.
//!
//! The rules file is deliberately written inside the subset understood by
//! `tools/golden/yaml_subset.py` (A9: block mappings and sequences, flow
//! collections, quoted scalars, `#` comments only after whitespace; no anchors,
//! no aliases, no block scalars). This module implements the same subset in
//! Rust so the harness reads the rules file with the *same* grammar the
//! validator uses, and a future edit that steps outside it fails loudly in both
//! places instead of silently changing meaning.
//!
//! Output is `serde_json::Value`, which keeps the rest of the harness free of a
//! second value model: the rules file is data, not a schema.
//!
//! Differences from a full YAML parser, all of them intentional:
//! * duplicate mapping keys are an error (silently keeping the last one hides
//!   copy/paste mistakes in a 50-entry rule file);
//! * a document that steps outside the subset returns an error naming the line
//!   instead of guessing.

use serde_json::{Map, Value};

/// Parse one document. `source_name` only appears in error messages.
pub fn parse(source: &str, source_name: &str) -> Result<Value, String> {
    let mut lines = Vec::new();
    for (index, raw) in source.lines().enumerate() {
        let lineno = index + 1;
        let line = strip_comment(raw);
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('\t') || line.trim_start().starts_with('\t') {
            return Err(format!(
                "{source_name}:{lineno}: tabs are not allowed for indentation"
            ));
        }
        let indent = line.len() - line.trim_start().len();
        lines.push(Line {
            lineno,
            indent,
            text: line.trim_end().to_string(),
        });
    }
    if lines.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let mut cursor = Cursor { lines, at: 0 };
    let value = cursor.parse_node(0, source_name)?;
    if cursor.at < cursor.lines.len() {
        let line = &cursor.lines[cursor.at];
        return Err(format!(
            "{source_name}:{}: unexpected content `{}` at indentation {}",
            line.lineno,
            line.text.trim(),
            line.indent
        ));
    }
    Ok(value)
}

struct Line {
    lineno: usize,
    indent: usize,
    text: String,
}

struct Cursor {
    lines: Vec<Line>,
    at: usize,
}

impl Cursor {
    /// Parse a block node whose first line sits at `indent`.
    fn parse_node(&mut self, indent: usize, source: &str) -> Result<Value, String> {
        let line = match self.lines.get(self.at) {
            Some(line) => line,
            None => return Ok(Value::Null),
        };
        if line.indent < indent {
            return Ok(Value::Null);
        }
        if line.indent > indent {
            return Err(format!(
                "{source}:{}: unexpected indentation (expected {indent}, got {})",
                line.lineno, line.indent
            ));
        }
        let text = line.text[line.indent..].to_string();
        if text.starts_with("- ") || text == "-" {
            self.parse_block_sequence(indent, source)
        } else {
            self.parse_block_mapping(indent, source)
        }
    }

    fn parse_block_sequence(&mut self, indent: usize, source: &str) -> Result<Value, String> {
        let mut items = Vec::new();
        while let Some(line) = self.lines.get(self.at) {
            let (lineno, text, line_indent) = (line.lineno, line.text.clone(), line.indent);
            if line_indent < indent {
                break;
            }
            if line_indent > indent {
                return Err(format!(
                    "{source}:{lineno}: unexpected indentation inside a sequence (expected {indent}, got {line_indent})"
                ));
            }
            let rest = &text[indent..];
            if !(rest.starts_with("- ") || rest == "-") {
                break;
            }
            let item_text = rest[1..].trim_start();
            let item_indent = indent + (rest.len() - item_text.len());
            if item_text.is_empty() {
                self.at += 1;
                let child = self.parse_node(indent + 2, source)?;
                items.push(child);
                continue;
            }
            // `- key: value` starts a mapping whose keys sit at item_indent.
            if looks_like_mapping_entry(item_text) {
                // Rewrite the current line so the mapping parser sees a normal
                // block mapping starting at `item_indent`, then parse it.
                let saved = self.lines[self.at].text.clone();
                let saved_indent = self.lines[self.at].indent;
                self.lines[self.at].text = format!("{}{}", " ".repeat(item_indent), item_text);
                self.lines[self.at].indent = item_indent;
                let value = self.parse_block_mapping(item_indent, source)?;
                // Restore in case the mapping parser stopped before consuming it
                // (it always consumes at least this line, but restoring keeps the
                // struct consistent if that ever changes).
                if self.at < self.lines.len()
                    && self.lines[self.at].lineno == lineno
                    && self.lines[self.at].indent == item_indent
                {
                    self.lines[self.at].text = saved;
                    self.lines[self.at].indent = saved_indent;
                }
                items.push(value);
                continue;
            }
            // Scalar / flow value spanning this line only.
            items.push(parse_scalar(item_text, lineno, source)?);
            self.at += 1;
        }
        Ok(Value::Array(items))
    }

    fn parse_block_mapping(&mut self, indent: usize, source: &str) -> Result<Value, String> {
        let mut map = Map::new();
        while let Some(line) = self.lines.get(self.at) {
            let (lineno, text, line_indent) = (line.lineno, line.text.clone(), line.indent);
            if line_indent < indent {
                break;
            }
            if line_indent > indent {
                return Err(format!(
                    "{source}:{lineno}: unexpected indentation in a mapping (expected {indent}, got {line_indent})"
                ));
            }
            let rest = &text[indent..];
            if rest.starts_with("- ") || rest == "-" {
                break;
            }
            let Some(colon) = find_key_colon(rest) else {
                return Err(format!(
                    "{source}:{lineno}: expected `key: value`, got `{}`",
                    rest.trim_end()
                ));
            };
            let key_text = rest[..colon].trim();
            if key_text.is_empty() {
                return Err(format!("{source}:{lineno}: empty mapping key"));
            }
            // A key may be plain (`mode`) or quoted (`"a b"`). Flow collections are
            // not supported as keys: the rules file never does that, and a silent
            // non-string key would be unusable downstream.
            let key = match unquote(key_text) {
                Some(unquoted) => unquoted,
                None => key_text.to_string(),
            };
            let after = rest[colon + 1..].trim_start();
            self.at += 1;
            let value = if after.is_empty() {
                // The value is either a nested block (deeper indentation) or null.
                match self.lines.get(self.at) {
                    Some(next) if next.indent > indent => self.parse_node(next.indent, source)?,
                    Some(next)
                        if next.indent == indent
                            && (next.text[indent..].starts_with("- ")
                                || &next.text[indent..] == "-") =>
                    {
                        // `key:` followed by a sequence at the same indentation is
                        // legal YAML and appears in the rules file (`routes:` under
                        // `scope:` is always deeper, but `cases:` style lists are not
                        // guaranteed to be, so accept both forms).
                        self.parse_block_sequence(indent, source)?
                    }
                    _ => Value::Null,
                }
            } else {
                parse_scalar(after, lineno, source)?
            };
            if map.insert(key.clone(), value).is_some() {
                return Err(format!("{source}:{lineno}: duplicate key `{key}`"));
            }
            let _ = lineno;
        }
        Ok(Value::Object(map))
    }
}

/// Strip a trailing `# comment`. A `#` only starts a comment when it is preceded
/// by whitespace or starts the line, matching `yaml_subset.py`.
fn strip_comment(raw: &str) -> String {
    let bytes: Vec<char> = raw.chars().collect();
    let mut quote: Option<char> = None;
    for (index, ch) in bytes.iter().enumerate() {
        match quote {
            Some(q) => {
                if *ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(*ch),
                '#' if index == 0 || bytes[index - 1].is_whitespace() => {
                    return raw.chars().take(index).collect::<String>();
                }
                _ => {}
            },
        }
    }
    raw.to_string()
}

fn looks_like_mapping_entry(text: &str) -> bool {
    find_key_colon(text).is_some() && !text.starts_with('{') && !text.starts_with('[')
}

/// Index of the `:` that separates key from value, skipping `:` inside quotes or
/// flow collections (`{routes: [a,b]}` keys are flow maps, not block keys).
fn find_key_colon(text: &str) -> Option<usize> {
    let chars: Vec<char> = text.chars().collect();
    let mut quote: Option<char> = None;
    let mut depth = 0i32;
    for (index, ch) in chars.iter().enumerate() {
        match quote {
            Some(q) => {
                if *ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(*ch),
                '{' | '[' => depth += 1,
                '}' | ']' => depth -= 1,
                ':' if depth == 0 => {
                    // `key:` requires a space or end-of-line after the colon,
                    // otherwise `http://x` would parse as a mapping.
                    let next = chars.get(index + 1);
                    if next.is_none() || next.is_some_and(|c| c.is_whitespace()) {
                        return Some(char_index_to_byte(text, index));
                    }
                }
                _ => {}
            },
        }
    }
    None
}

fn char_index_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

fn parse_scalar(text: &str, lineno: usize, source: &str) -> Result<Value, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Value::Null);
    }
    if text.starts_with('{') || text.starts_with('[') {
        let mut chars = text.chars();
        return parse_flow(&mut chars, lineno, source);
    }
    Ok(scalar_value(text))
}

fn parse_flow(
    chars: &mut std::str::Chars<'_>,
    lineno: usize,
    source: &str,
) -> Result<Value, String> {
    let mut buf = String::new();
    for ch in chars.by_ref() {
        buf.push(ch);
        if balanced(&buf) {
            return flow_from_text(&buf, lineno, source);
        }
    }
    Err(format!(
        "{source}:{lineno}: unterminated flow collection `{buf}`"
    ))
}

fn balanced(text: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for ch in text.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '{' | '[' => depth += 1,
                '}' | ']' => {
                    depth -= 1;
                    if depth == 0 {
                        return true;
                    }
                }
                _ => {}
            },
        }
    }
    false
}

fn flow_from_text(text: &str, lineno: usize, source: &str) -> Result<Value, String> {
    let mut parser = FlowParser {
        chars: text.chars().collect(),
        at: 0,
        lineno,
        source,
    };
    // Skip the leading whitespace that block parsing already trimmed.
    let value = parser.value()?;
    parser.skip_space();
    if parser.at != parser.chars.len() {
        return Err(format!(
            "{source}:{lineno}: trailing characters after flow collection: `{}`",
            parser.chars[parser.at..].iter().collect::<String>()
        ));
    }
    Ok(value)
}

struct FlowParser<'a> {
    chars: Vec<char>,
    at: usize,
    lineno: usize,
    source: &'a str,
}

impl FlowParser<'_> {
    fn error(&self, message: &str) -> String {
        format!("{}:{}: {message}", self.source, self.lineno)
    }

    fn skip_space(&mut self) {
        while self.chars.get(self.at).is_some_and(|ch| ch.is_whitespace()) {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn value(&mut self) -> Result<Value, String> {
        self.skip_space();
        match self.peek() {
            Some('{') => self.map(),
            Some('[') => self.sequence(),
            Some(_) => self.scalar(),
            None => Ok(Value::Null),
        }
    }

    fn map(&mut self) -> Result<Value, String> {
        self.at += 1; // `{`
        let mut map = Map::new();
        loop {
            self.skip_space();
            match self.peek() {
                Some('}') => {
                    self.at += 1;
                    return Ok(Value::Object(map));
                }
                None => return Err(self.error("unterminated flow mapping")),
                _ => {}
            }
            let key = self.scalar_token(true)?;
            self.skip_space();
            if self.peek() != Some(':') {
                return Err(self.error("expected `:` in a flow mapping"));
            }
            self.at += 1;
            let value = self.value()?;
            if map.insert(key.clone(), value).is_some() {
                return Err(self.error(&format!("duplicate key `{key}` in a flow mapping")));
            }
            self.skip_space();
            match self.peek() {
                Some(',') => {
                    self.at += 1;
                }
                Some('}') => {}
                None => return Err(self.error("unterminated flow mapping")),
                Some(other) => {
                    return Err(self.error(&format!("unexpected `{other}` in a flow mapping")))
                }
            }
        }
    }

    fn sequence(&mut self) -> Result<Value, String> {
        self.at += 1; // `[`
        let mut items = Vec::new();
        loop {
            self.skip_space();
            match self.peek() {
                Some(']') => {
                    self.at += 1;
                    return Ok(Value::Array(items));
                }
                None => return Err(self.error("unterminated flow sequence")),
                _ => {}
            }
            items.push(self.value()?);
            self.skip_space();
            match self.peek() {
                Some(',') => {
                    self.at += 1;
                }
                Some(']') => {}
                None => return Err(self.error("unterminated flow sequence")),
                Some(other) => {
                    return Err(self.error(&format!("unexpected `{other}` in a flow sequence")))
                }
            }
        }
    }

    fn scalar(&mut self) -> Result<Value, String> {
        let token = self.scalar_token(false)?;
        Ok(scalar_value(&token))
    }

    /// Read one token. In a flow mapping the token ends at `:`; elsewhere it ends
    /// at `,`, `]` or `}`.
    fn scalar_token(&mut self, stop_at_colon: bool) -> Result<String, String> {
        self.skip_space();
        let quote = match self.peek() {
            Some('"') | Some('\'') => self.peek(),
            _ => None,
        };
        if let Some(quote) = quote {
            self.at += 1;
            let mut token = String::new();
            loop {
                match self.peek() {
                    Some(ch) if ch == quote => {
                        self.at += 1;
                        return Ok(token);
                    }
                    Some('\\') if quote == '"' => {
                        self.at += 1;
                        let escaped = self
                            .peek()
                            .ok_or_else(|| self.error("unterminated escape in a quoted scalar"))?;
                        self.at += 1;
                        token.push(match escaped {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            other => other,
                        });
                    }
                    Some(ch) => {
                        self.at += 1;
                        token.push(ch);
                    }
                    None => return Err(self.error("unterminated quoted scalar")),
                }
            }
        }
        let mut token = String::new();
        while let Some(ch) = self.peek() {
            let ends = ch == ',' || ch == ']' || ch == '}' || (stop_at_colon && ch == ':');
            if ends {
                break;
            }
            self.at += 1;
            token.push(ch);
        }
        Ok(token.trim().to_string())
    }
}

fn scalar_value(text: &str) -> Value {
    let trimmed = text.trim();
    if let Some(unquoted) = unquote(trimmed) {
        return Value::String(unquoted);
    }
    match trimmed {
        "null" | "~" | "" => Value::Null,
        "true" | "True" | "yes" => Value::Bool(true),
        "false" | "False" | "no" => Value::Bool(false),
        _ => {
            if let Ok(number) = trimmed.parse::<i64>() {
                return Value::Number(number.into());
            }
            if let Ok(number) = trimmed.parse::<f64>() {
                if let Some(number) = serde_json::Number::from_f64(number) {
                    return Value::Number(number);
                }
            }
            Value::String(trimmed.to_string())
        }
    }
}

fn unquote(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 2 {
        return None;
    }
    let first = chars[0];
    let last = chars[chars.len() - 1];
    if first != last || (first != '"' && first != '\'') {
        return None;
    }
    let inner: String = chars[1..chars.len() - 1].iter().collect();
    if first == '\'' {
        return Some(inner.replace("''", "'"));
    }
    let mut out = String::with_capacity(inner.len());
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(match ch {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                other => other,
            });
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse_ok(text: &str) -> Value {
        parse(text, "<test>").expect("should parse")
    }

    #[test]
    fn parses_nested_blocks_and_flow_maps() {
        let value = parse_ok(
            "top:\n  list:\n    - {mode: a, routes: [x, y]}\n    - plain\n  nested:\n    key: 1\n",
        );
        assert_eq!(
            value,
            json!({"top": {"list": [{"mode": "a", "routes": ["x", "y"]}, "plain"],
                           "nested": {"key": 1}}})
        );
    }

    #[test]
    fn parses_the_shape_diff_rules_uses() {
        let value = parse_ok(
            "diff_rules:\n  - id: R-001\n    diff: DIFF-001\n    scope: {kind: route, routes: [playback.stream]}\n    compare:\n      mode: right-authoritative\n      cases:\n        - when: {header: {Range: \"bytes=-N\"}}\n          require: {status: 206}\n",
        );
        let rules = value["diff_rules"].as_array().expect("array");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["id"], "R-001");
        assert_eq!(rules[0]["scope"]["routes"][0], "playback.stream");
        assert_eq!(rules[0]["compare"]["cases"][0]["require"]["status"], 206);
    }

    #[test]
    fn keeps_comments_out_of_values_and_preserves_hashes_inside_quotes() {
        let value = parse_ok("a: 1  # trailing comment\nb: \"x # y\"\n");
        assert_eq!(value["a"], 1);
        assert_eq!(value["b"], "x # y");
    }

    #[test]
    fn plain_colon_inside_a_url_does_not_start_a_mapping() {
        let value = parse_ok("url: http://127.0.0.1:8080/api/health\n");
        assert_eq!(value["url"], "http://127.0.0.1:8080/api/health");
    }

    #[test]
    fn rejects_duplicate_keys() {
        let error = parse("a: 1\na: 2\n", "<test>").expect_err("duplicate key");
        assert!(error.contains("duplicate key"), "{error}");
    }

    #[test]
    fn rejects_tabs_for_indentation() {
        let error = parse("a:\n\t- x\n", "<test>").expect_err("tab");
        assert!(error.contains("tabs"), "{error}");
    }

    #[test]
    fn parses_empty_document_as_empty_object() {
        assert_eq!(parse("# only a comment\n", "<test>").unwrap(), json!({}));
    }

    #[test]
    fn parses_block_sequences_at_mapping_indentation() {
        let value = parse_ok("table: movies\nalign:\n- path\n- id\n");
        assert_eq!(value["align"], json!(["path", "id"]));
    }

    #[test]
    fn parses_quoted_strings_with_escapes_and_single_quotes() {
        let value = parse_ok("a: 'it''s'\nb: \"line\\nbreak\"\n");
        assert_eq!(value["a"], "it's");
        assert_eq!(value["b"], "line\nbreak");
    }

    #[test]
    fn parses_numbers_booleans_and_nulls() {
        let value = parse_ok("i: -3\nf: 1.5\nb: false\nn: null\ne:\n");
        assert_eq!(value["i"], json!(-3));
        assert_eq!(value["f"], json!(1.5));
        assert_eq!(value["b"], json!(false));
        assert!(value["n"].is_null());
        assert!(value["e"].is_null());
    }

    #[test]
    fn rejects_unbalanced_flow_collection() {
        let error = parse("a: {x: 1\n", "<test>").expect_err("unterminated");
        assert!(error.contains("unterminated"), "{error}");
    }
}
