//! Proves `src/routes/generated.rs` still matches `contracts/routes.yaml`.
//!
//! The Rust build cannot read YAML (no YAML crate in ADR-004's stack), so the
//! route table is generated and committed. Without a parity test the two would
//! drift the moment someone edits `routes.yaml` and forgets to re-run
//! `tools/generate_routes.py`.
//!
//! The test re-reads the YAML with [`parser`], a deliberately small parser for the
//! subset `routes.yaml` uses (block mappings, block sequences, flow sequences,
//! quoted and unquoted scalars). It is not a general YAML parser and does not try
//! to be — `tools/golden/validate_routes.py` (A1) is the authority for whether the
//! file itself is well formed.
//!
//! # What is compared
//!
//! Every field of every row, plus the two constants and the `static_public_paths`
//! table. Counts are checked separately by `routes/mod.rs`'s unit tests (ADR-013).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use contracts::routes::{Auth, QueryParam, Route, ROUTES, STATIC_PUBLIC_PATHS};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("rust/crates/contracts has three ancestors above it")
        .to_path_buf()
}

fn routes_yaml() -> String {
    let path = repo_root().join("contracts/routes.yaml");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// The subset of YAML `routes.yaml` uses, parsed into [`Yaml`].
///
/// Handles: nested block mappings, block sequences of mappings, flow sequences of
/// scalars (`[a, b]`), single- and double-quoted scalars, `null`, integers,
/// booleans, and `#` comments. Anything outside that subset is an error rather
/// than a silent misparse, so a change to `routes.yaml`'s style shows up here.
mod parser {
    #[derive(Debug, Clone, PartialEq)]
    pub enum Yaml {
        Null,
        Bool(bool),
        Int(i64),
        Str(String),
        List(Vec<Yaml>),
        Map(Vec<(String, Yaml)>),
    }

    impl Yaml {
        pub fn get(&self, key: &str) -> Option<&Yaml> {
            match self {
                Yaml::Map(entries) => entries
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value),
                _ => None,
            }
        }

        pub fn as_str(&self) -> Option<&str> {
            match self {
                Yaml::Str(text) => Some(text),
                _ => None,
            }
        }

        pub fn as_i64(&self) -> Option<i64> {
            match self {
                Yaml::Int(value) => Some(*value),
                _ => None,
            }
        }

        pub fn as_bool(&self) -> Option<bool> {
            match self {
                Yaml::Bool(value) => Some(*value),
                _ => None,
            }
        }

        pub fn as_list(&self) -> Option<&[Yaml]> {
            match self {
                Yaml::List(items) => Some(items),
                _ => None,
            }
        }

        /// A list of strings; an empty list for `[]`.
        pub fn as_strings(&self) -> Option<Vec<String>> {
            let items = self.as_list()?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(item.as_str()?.to_string());
            }
            Some(out)
        }
    }

    #[derive(Debug, Clone)]
    struct Line {
        indent: usize,
        text: String,
        number: usize,
    }

    pub fn parse(source: &str) -> Result<Yaml, String> {
        let mut lines = Vec::new();
        for (index, raw) in source.lines().enumerate() {
            let number = index + 1;
            let stripped = strip_comment(raw);
            if stripped.trim().is_empty() {
                continue;
            }
            let indent = stripped.len() - stripped.trim_start().len();
            lines.push(Line {
                indent,
                text: stripped.trim().to_string(),
                number,
            });
        }
        let (value, consumed) = parse_node(&lines, 0, 0)?;
        if consumed != lines.len() {
            return Err(format!(
                "line {}: unexpected trailing content `{}`",
                lines[consumed].number, lines[consumed].text
            ));
        }
        Ok(value)
    }

    fn strip_comment(line: &str) -> String {
        let bytes = line.as_bytes();
        let mut in_single = false;
        let mut in_double = false;
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            if in_single {
                if byte == b'\'' {
                    in_single = false;
                }
            } else if in_double {
                if byte == b'\\' {
                    index += 3;
                    continue;
                }
                if byte == b'"' {
                    in_double = false;
                }
            } else if byte == b'\'' {
                in_single = true;
            } else if byte == b'"' {
                in_double = true;
            } else if byte == b'#' && (index == 0 || bytes[index - 1] == b' ') {
                return line[..index].to_string();
            }
            index += 1;
        }
        line.to_string()
    }

    fn parse_node(lines: &[Line], index: usize, indent: usize) -> Result<(Yaml, usize), String> {
        let Some(line) = lines.get(index) else {
            return Ok((Yaml::Null, index));
        };
        if line.text.starts_with("- ") || line.text == "-" {
            return parse_sequence(lines, index, indent);
        }
        if line.text.contains(':') {
            return parse_mapping(lines, index, indent);
        }
        let value = parse_scalar(&line.text)
            .ok_or_else(|| format!("line {}: cannot parse `{}`", line.number, line.text))?;
        Ok((value, index + 1))
    }

    fn parse_sequence(
        lines: &[Line],
        index: usize,
        indent: usize,
    ) -> Result<(Yaml, usize), String> {
        let mut items = Vec::new();
        let mut cursor = index;
        while let Some(line) = lines.get(cursor) {
            if line.indent != indent || !(line.text.starts_with("- ") || line.text == "-") {
                break;
            }
            let rest = line.text.strip_prefix('-').unwrap_or("").trim();
            if rest.is_empty() {
                // `-` alone: the item is the following block.
                let (value, next) = parse_node(lines, cursor + 1, indent + 1)?;
                items.push(value);
                cursor = next;
                continue;
            }
            // `- key: value` — an inline mapping start. Re-indent the rest as a
            // synthetic line at the item's content column and parse a mapping.
            if rest.contains(':')
                && !rest.starts_with('[')
                && !rest.starts_with('"')
                && !rest.starts_with('\'')
            {
                let content_indent = indent + (line.text.len() - rest.len());
                let mut synthetic: Vec<Line> = vec![Line {
                    indent: content_indent,
                    text: rest.to_string(),
                    number: line.number,
                }];
                let mut lookahead = cursor + 1;
                while let Some(next) = lines.get(lookahead) {
                    if next.indent < content_indent {
                        break;
                    }
                    synthetic.push(next.clone());
                    lookahead += 1;
                }
                let (value, consumed) = parse_mapping(&synthetic, 0, content_indent)?;
                if consumed != synthetic.len() {
                    return Err(format!(
                        "line {}: could not consume the whole mapping item",
                        line.number
                    ));
                }
                items.push(value);
                cursor = lookahead;
                continue;
            }
            let value = parse_scalar(rest)
                .ok_or_else(|| format!("line {}: cannot parse `{rest}`", line.number))?;
            items.push(value);
            cursor += 1;
        }
        Ok((Yaml::List(items), cursor))
    }

    fn parse_mapping(lines: &[Line], index: usize, indent: usize) -> Result<(Yaml, usize), String> {
        let mut entries: Vec<(String, Yaml)> = Vec::new();
        let mut cursor = index;
        while let Some(line) = lines.get(cursor) {
            if line.indent != indent {
                break;
            }
            if line.text.starts_with("- ") {
                break;
            }
            let Some((key, rest)) = split_key(&line.text) else {
                return Err(format!("line {}: expected `key: value`", line.number));
            };
            if rest.is_empty() {
                // The value is the next block, at greater indent.
                let next_indent = lines.get(cursor + 1).map(|line| line.indent);
                match next_indent {
                    Some(next) if next > indent => {
                        let (value, next) = parse_node(lines, cursor + 1, next)?;
                        entries.push((key, value));
                        cursor = next;
                    }
                    _ => {
                        entries.push((key, Yaml::Null));
                        cursor += 1;
                    }
                }
                continue;
            }
            let value = parse_scalar(rest)
                .ok_or_else(|| format!("line {}: cannot parse `{rest}`", line.number))?;
            entries.push((key, value));
            cursor += 1;
        }
        Ok((Yaml::Map(entries), cursor))
    }

    fn split_key(text: &str) -> Option<(String, &str)> {
        if let Some(rest) = text.strip_prefix('"') {
            let end = rest.find('"')?;
            let key = rest[..end].to_string();
            let after = rest[end + 1..].trim_start();
            let after = after.strip_prefix(':')?;
            return Some((key, after.trim()));
        }
        // `key: value` and `key:` (an empty value whose block follows) are both
        // valid; the latter is what `static_public_paths:` looks like.
        let (key, rest) = match text.split_once(": ") {
            Some((key, rest)) => (key, rest),
            None => (text.strip_suffix(':')?, ""),
        };
        Some((key.trim().to_string(), rest.trim()))
    }

    fn parse_scalar(text: &str) -> Option<Yaml> {
        let text = text.trim();
        if text.is_empty() || text == "null" || text == "~" {
            return Some(Yaml::Null);
        }
        if text == "true" {
            return Some(Yaml::Bool(true));
        }
        if text == "false" {
            return Some(Yaml::Bool(false));
        }
        if let Ok(value) = text.parse::<i64>() {
            return Some(Yaml::Int(value));
        }
        if text.starts_with('[') && text.ends_with(']') {
            let inner = &text[1..text.len() - 1];
            if inner.trim().is_empty() {
                return Some(Yaml::List(Vec::new()));
            }
            let mut items = Vec::new();
            for part in split_flow(inner) {
                items.push(parse_scalar(part.trim())?);
            }
            return Some(Yaml::List(items));
        }
        if text.starts_with('\'') && text.ends_with('\'') && text.len() >= 2 {
            return Some(Yaml::Str(text[1..text.len() - 1].replace("''", "'")));
        }
        if text.starts_with('"') && text.ends_with('"') && text.len() >= 2 {
            let inner = &text[1..text.len() - 1];
            return Some(Yaml::Str(unescape_double(inner)));
        }
        Some(Yaml::Str(text.to_string()))
    }

    fn split_flow(text: &str) -> Vec<String> {
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut depth = 0usize;
        let mut quote: Option<char> = None;
        for ch in text.chars() {
            match quote {
                Some(active) => {
                    current.push(ch);
                    if ch == active {
                        quote = None;
                    }
                }
                None => {
                    if ch == '\'' || ch == '"' || ch == '{' || ch == '[' {
                        if ch == '\'' || ch == '"' {
                            quote = Some(ch);
                        } else {
                            depth += 1;
                        }
                        current.push(ch);
                    } else if ch == '}' || ch == ']' {
                        depth = depth.saturating_sub(1);
                        current.push(ch);
                    } else if ch == ',' && depth == 0 {
                        parts.push(std::mem::take(&mut current));
                    } else {
                        current.push(ch);
                    }
                }
            }
        }
        if !current.trim().is_empty() {
            parts.push(current);
        }
        parts
    }

    fn unescape_double(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        }
        out
    }
}

use parser::{parse, Yaml};

fn document() -> Yaml {
    let source = routes_yaml();
    parse(&source)
        .unwrap_or_else(|error| panic!("routes.yaml is outside the test parser's subset: {error}"))
}

/// Renders a YAML `default:` the way Python's source text spells it.
///
/// `routes.yaml` writes typed defaults — `default: ""`, `default: 50`,
/// `default: created_desc`, `default: false` — and the generated table stores the
/// *Python literal text* of each (`""`, `50`, `created_desc`, `false`). A generic
/// parser has to reproduce that spelling, so numbers and booleans are rendered
/// here rather than being coerced to strings by the YAML layer.
fn default_text(value: Option<&Yaml>) -> Option<String> {
    match value? {
        Yaml::Null => None,
        Yaml::Str(text) => Some(text.clone()),
        Yaml::Int(number) => Some(number.to_string()),
        Yaml::Bool(flag) => Some(if *flag { "true" } else { "false" }.to_string()),
        other => panic!("a query default may only be a scalar, got {other:?}"),
    }
}

/// Index the contract's rows by id.
fn contract_routes(document: &Yaml) -> BTreeMap<String, Vec<(String, Yaml)>> {
    let rows = document
        .get("routes")
        .and_then(Yaml::as_list)
        .expect("routes.yaml has a routes list");
    let mut map = BTreeMap::new();
    for row in rows {
        let Yaml::Map(entries) = row else {
            panic!("every route row is a mapping");
        };
        let id = row
            .get("id")
            .and_then(Yaml::as_str)
            .expect("every row has an id")
            .to_string();
        assert!(
            map.insert(id.clone(), entries.clone()).is_none(),
            "duplicate route id `{id}` in routes.yaml"
        );
    }
    map
}

fn owned<'a>(entries: &'a [(String, Yaml)], key: &str) -> &'a Yaml {
    entries
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
        .unwrap_or_else(|| panic!("routes.yaml row is missing `{key}`"))
}

fn strings(entries: &[(String, Yaml)], key: &str) -> Vec<String> {
    owned(entries, key)
        .as_strings()
        .unwrap_or_else(|| panic!("`{key}` must be a list of strings"))
}

fn auth_of(entries: &[(String, Yaml)]) -> Auth {
    Auth::parse(owned(entries, "auth").as_str().expect("auth is a string"))
        .expect("auth is a known level")
}

#[test]
fn the_generated_table_covers_every_contract_row() {
    let document = document();
    let contract = contract_routes(&document);
    assert_eq!(contract.len(), 103, "routes.yaml must have 103 rows");
    assert_eq!(ROUTES.len(), contract.len(), "row count drift");

    let generated: BTreeMap<&str, &Route> = ROUTES.iter().map(|route| (route.id, route)).collect();
    for id in contract.keys() {
        assert!(
            generated.contains_key(id.as_str()),
            "`{id}` is in routes.yaml but missing from ROUTES; re-run tools/generate_routes.py"
        );
    }
    for id in generated.keys() {
        assert!(
            contract.contains_key(*id),
            "`{id}` is in ROUTES but not in routes.yaml; re-run tools/generate_routes.py"
        );
    }
}

#[test]
fn every_generated_field_matches_the_contract() {
    let document = document();
    let contract = contract_routes(&document);

    let mut mismatches: Vec<String> = Vec::new();
    let mut notes_missing: Vec<&str> = Vec::new();
    for route in ROUTES {
        let entries = &contract[route.id];
        let mut expect = |field: &str, wanted: String, actual: String| {
            if wanted != actual {
                mismatches.push(format!(
                    "{}: {field} is `{actual}` but routes.yaml says `{wanted}`",
                    route.id
                ));
            }
        };

        expect(
            "method",
            owned(entries, "method").as_str().unwrap().to_string(),
            route.method.to_string(),
        );
        expect(
            "path",
            owned(entries, "path").as_str().unwrap().to_string(),
            route.path.to_string(),
        );
        expect(
            "owner",
            owned(entries, "owner").as_str().unwrap().to_string(),
            route.owner.to_string(),
        );
        expect(
            "auth",
            owned(entries, "auth").as_str().unwrap().to_string(),
            route.auth.as_str().to_string(),
        );
        expect(
            "timeout_ms",
            owned(entries, "timeout_ms").as_i64().unwrap().to_string(),
            route.timeout_ms.to_string(),
        );
        expect(
            "stream",
            owned(entries, "stream").as_bool().unwrap().to_string(),
            route.stream.to_string(),
        );
        expect(
            "python_handler",
            owned(entries, "python_handler")
                .as_str()
                .unwrap()
                .to_string(),
            route.python_handler.to_string(),
        );
        expect(
            "frontend_callers",
            format!("{:?}", strings(entries, "frontend_callers")),
            format!("{:?}", route.frontend_callers),
        );
        expect(
            "diffs",
            format!("{:?}", strings(entries, "diffs")),
            format!("{:?}", route.diffs),
        );

        // `request`
        let request = owned(entries, "request");
        expect(
            "request.body",
            request
                .get("body")
                .and_then(Yaml::as_str)
                .unwrap_or("none")
                .to_string(),
            route.request_body.to_string(),
        );
        expect(
            "request.body_fields",
            format!(
                "{:?}",
                request
                    .get("body_fields")
                    .and_then(Yaml::as_strings)
                    .unwrap_or_default()
            ),
            format!("{:?}", route.body_fields),
        );

        // `notes` is intentionally absent from the Rust struct: see the doc comment
        // on `Route`. Its presence in `routes.yaml` is asserted here so that the
        // evidence really is documented somewhere.
        let note = owned(entries, "notes")
            .as_str()
            .unwrap_or_default()
            .to_string();
        if note.is_empty() {
            notes_missing.push(route.id);
        }

        // `request.path` — a mapping of name -> type string.
        let mut path_params: Vec<(String, String)> = Vec::new();
        if let Some(Yaml::Map(pairs)) = request.get("path") {
            for (name, value) in pairs {
                path_params.push((name.clone(), value.as_str().unwrap_or_default().to_string()));
            }
        }
        expect(
            "request.path",
            format!("{path_params:?}"),
            format!(
                "{:?}",
                route
                    .path_params
                    .iter()
                    .map(|(name, kind)| ((*name).to_string(), (*kind).to_string()))
                    .collect::<Vec<_>>()
            ),
        );

        // `request.query`
        let mut query: Vec<QueryParam> = Vec::new();
        if let Some(Yaml::Map(pairs)) = request.get("query") {
            for (name, spec) in pairs {
                query.push(QueryParam {
                    name: Box::leak(name.clone().into_boxed_str()),
                    kind: Box::leak(
                        spec.get("type")
                            .and_then(Yaml::as_str)
                            .unwrap_or("str")
                            .to_string()
                            .into_boxed_str(),
                    ),
                    required: spec
                        .get("required")
                        .and_then(Yaml::as_bool)
                        .unwrap_or(false),
                    default: default_text(spec.get("default"))
                        .map(|text| Box::leak(text.into_boxed_str()) as &'static str),
                    source: Box::leak(
                        spec.get("source")
                            .and_then(Yaml::as_str)
                            .unwrap_or("declared")
                            .to_string()
                            .into_boxed_str(),
                    ),
                });
            }
        }
        expect(
            "request.query",
            format!(
                "{:?}",
                query
                    .iter()
                    .map(|param| (
                        param.name,
                        param.kind,
                        param.required,
                        param.default,
                        param.source
                    ))
                    .collect::<Vec<_>>()
            ),
            format!(
                "{:?}",
                route
                    .query_params
                    .iter()
                    .map(|param| (
                        param.name,
                        param.kind,
                        param.required,
                        param.default,
                        param.source
                    ))
                    .collect::<Vec<_>>()
            ),
        );

        // `auth` is compared twice on purpose: `auth_of` re-derives the level from
        // the YAML through the public parser, which is the function a consumer
        // would use.
        expect(
            "auth (parsed)",
            auth_of(entries).as_str().to_string(),
            route.auth.as_str().to_string(),
        );
    }

    assert!(
        mismatches.is_empty(),
        "{} field(s) drifted from routes.yaml; re-run tools/generate_routes.py:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
    assert!(
        notes_missing.is_empty(),
        "these rows lost their routes.yaml `notes` evidence: {notes_missing:?}"
    );
}

#[test]
fn constants_match_the_contract_header() {
    let document = document();
    assert_eq!(
        contracts::routes::CONTRACT_VERSION,
        document
            .get("contract_version")
            .and_then(Yaml::as_str)
            .expect("contract_version")
    );
    assert_eq!(
        contracts::routes::BASELINE_COMMIT,
        document
            .get("baseline_commit")
            .and_then(Yaml::as_str)
            .expect("baseline_commit")
    );
}

#[test]
fn static_public_paths_match() {
    let document = document();
    let entries = document
        .get("static_public_paths")
        .and_then(Yaml::as_list)
        .expect("static_public_paths");
    let expected: Vec<(String, String)> = entries
        .iter()
        .map(|entry| {
            (
                entry
                    .get("path")
                    .and_then(Yaml::as_str)
                    .unwrap()
                    .to_string(),
                entry
                    .get("match")
                    .and_then(Yaml::as_str)
                    .unwrap()
                    .to_string(),
            )
        })
        .collect();
    let actual: Vec<(String, String)> = STATIC_PUBLIC_PATHS
        .iter()
        .map(|(path, kind)| ((*path).to_string(), (*kind).to_string()))
        .collect();
    assert_eq!(actual, expected);
}

/// The `python_handler` values must all be `file:line` (ADR-013: the decorator's
/// line, so the two GET+HEAD handlers appear twice).
#[test]
fn python_handlers_are_decorator_references() {
    for route in ROUTES {
        let (file, line) = route
            .python_handler
            .rsplit_once(':')
            .unwrap_or_else(|| panic!("{}: python_handler is not file:line", route.id));
        assert!(file.starts_with("backend/app/"), "{}: {file}", route.id);
        assert!(
            line.parse::<u32>().is_ok(),
            "{}: `{line}` is not a line number",
            route.id
        );
    }
}

/// ADR-013 item 1: two GET+HEAD handlers contribute two rows each.
///
/// The two rows of a pair carry *different* decorator lines (the HEAD and GET
/// decorators), so the pair is identified by file + path — the same rule
/// `rust/xtask/src/routes.rs` uses to reach the 101 handler count.
#[test]
fn get_head_pairs_are_two_file_path_pairs() {
    let pairs = contracts::routes::get_head_pairs();
    assert_eq!(pairs.len(), 2, "exactly two GET+HEAD pairs");

    of_get_head_pairs_are_decorators_shared_between_methods();
}

fn of_get_head_pairs_are_decorators_shared_between_methods() {
    let pairs = contracts::routes::get_head_pairs();
    for (file, path) in &pairs {
        // The `{*name}` path is shared by DELETE (subtitles.fonts.delete), so
        // filter to the two methods the pair is about rather than asserting
        // the path carries only those two rows.
        let mut methods: Vec<&str> = ROUTES
            .iter()
            .filter(|route| route.python_file() == *file && route.path == *path)
            .map(|route| route.method)
            .filter(|method| *method == "GET" || *method == "HEAD")
            .collect();
        methods.sort_unstable();
        assert_eq!(
            methods,
            ["GET", "HEAD"],
            "{file} {path} must be exactly one GET and one HEAD row"
        );

        // Distinct decorator lines in the same file: that is what ADR-013
        // means by "python_handler 记装饰器行号". `{*name}` is also served by
        // DELETE, so the GET and HEAD lines are what must differ from each
        // other (236 and 237), not the only lines on that path.
        let mut lines: Vec<u32> = ROUTES
            .iter()
            .filter(|route| route.python_file() == *file && route.path == *path)
            .filter(|route| route.method == "GET" || route.method == "HEAD")
            .filter_map(Route::python_line)
            .collect();
        lines.sort_unstable();
        lines.dedup();
        assert_eq!(
            lines.len(),
            2,
            "{file} {path} must carry two decorator lines"
        );
    }

    // And the two pairs are the font endpoints.
    assert!(pairs
        .iter()
        .any(|(_, path)| *path == "/api/subtitle-fonts/default"));
    assert!(pairs
        .iter()
        .any(|(_, path)| *path == "/api/subtitle-fonts/{*name}"));
}
