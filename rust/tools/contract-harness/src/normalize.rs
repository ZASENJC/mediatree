//! Normalization: everything that is allowed to differ *before* comparison.
//!
//! 08-verification.md section 2 lists four families (timestamps by field path,
//! ULID / nonce / token by format only, `ORDER BY RANDOM()` as a set, headers by
//! whitelist). `contracts/diff-rules.yaml` states them precisely, and A9 added two
//! more that 08 does not name (log lines with embedded wall-clock times, and the
//! timestamp inside a backup filename) — see A9-G5.
//!
//! Two layers, applied in this order and *reported separately*:
//!
//! 1. **rules layer** — driven only by `contracts/diff-rules.yaml`.
//! 2. **corpus layer** — the `volatile` / `unordered` / `environment_dependent`
//!    declarations A6 recorded per case. These are evidence that a value is not
//!    reproducible (a random temp filename, a log tail, an ffmpeg-encoded JPEG),
//!    not a permission slip: the corpus layer **only** fires on a path that the
//!    rules layer did not already cover, and every masked path is listed in the
//!    report so a reviewer can see exactly what was not compared.
//!
//! Nothing here can waive a difference. Waiving is a separate stage (`waive.rs`)
//! that needs an approved DIFF and a satisfied `require` block. Keeping the two
//! apart is what makes "Python vs Python is zero differences" meaningful: a
//! difference that normalization does not explain still fails.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::corpus::Case;
use crate::jsonpath::Path;
use crate::rules::Ruleset;
use crate::timeutil::{parse_any_timestamp, relative_token, Window};

/// Which layer normalized a value. The count per layer is a headline number in
/// the report: "how many of the zero differences were real byte equality".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    Rules,
    Corpus,
}

impl Layer {
    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Rules => "rules",
            Layer::Corpus => "corpus",
        }
    }
}

/// One normalization that actually fired.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NormalizationRecord {
    pub layer: Layer,
    pub kind: String,
    pub path: String,
    /// `both` when the same value shape was normalized on both sides; `left` /
    /// `right` when only one side needed it (which is itself information).
    pub side: String,
    pub rule: Option<String>,
}

/// A response body after decoding, before normalization.
#[derive(Debug, Clone)]
pub enum Body {
    Json(Value),
    Text(String),
    /// Binary payload: only a digest and a length are kept (red line 12, and the
    /// same rule A6 followed when it recorded the corpus).
    Digest {
        sha256: String,
        length: u64,
    },
    /// The request never produced a response (A6 recorded one such case:
    /// `playback.stream.range-inverted`, where uvicorn drops the connection).
    Transport,
}

#[derive(Debug, Clone)]
pub struct Observed {
    pub status: Option<u16>,
    pub headers: BTreeMap<String, String>,
    pub body: Body,
    pub error: Option<String>,
    /// Whether the body was modified by normalization (affects whether
    /// `Content-Length` may be compared numerically).
    pub body_normalized: bool,
}

impl Observed {
    #[cfg(test)]
    pub fn from_json(status: Option<u16>, headers: BTreeMap<String, String>, value: Value) -> Self {
        Observed {
            status,
            headers,
            body: Body::Json(value),
            error: None,
            body_normalized: false,
        }
    }
}

/// The rules the normalization stage needs, lifted out of `diff-rules.yaml`.
pub struct NormalizationRules {
    pub window: Window,
    /// `(path, routes, value_is)` from `normalization.timestamps.http_paths`.
    pub timestamp_paths: Vec<(Path, BTreeSet<String>, String)>,
    /// `normalization.timestamps.http_by_key.keys`, applied at any depth.
    pub timestamp_keys: BTreeSet<String>,
    /// `(path, routes, pattern name)` from `normalization.identifiers.paths`.
    pub identifier_paths: Vec<(Path, BTreeSet<String>, String)>,
    pub identifier_patterns: BTreeMap<String, regex::Regex>,
    /// Routes whose `ORDER BY RANDOM()` output is compared as a set.
    pub unordered_routes: BTreeSet<String>,
    /// `(path, routes, pattern, replace)` from `normalization.text_paths`.
    pub text_paths: Vec<(Path, BTreeSet<String>, regex::Regex, String)>,
    /// Header name -> (pattern, replace) from `normalization.header_paths`.
    pub header_paths: BTreeMap<String, (regex::Regex, String)>,
    /// The 9 compare-able response headers, lowercased.
    pub header_whitelist: BTreeSet<String>,
    /// Header names compared as a set of lines rather than one string.
    pub header_set_of_lines: BTreeSet<String>,
    /// `nondeterministic_choice.choices`: random pick that must come from a set.
    pub choices: Vec<Choice>,
    /// Additional candidate sources the harness accepts on top of
    /// `nondeterministic_choice.candidates` / `also_allow`. See `Choice::sources`.
    pub choice_extra_sources: Vec<Path>,
}

#[derive(Debug, Clone)]
pub struct Choice {
    pub path: Path,
    pub routes: BTreeSet<String>,
    pub candidates: Path,
    pub also_allow: Vec<Path>,
}

impl NormalizationRules {
    pub fn from_ruleset(rules: &Ruleset, now: i64) -> Result<Self, String> {
        let normalization = rules
            .document
            .get("normalization")
            .ok_or_else(|| "diff-rules.yaml has no `normalization` block".to_string())?;
        let timestamps = normalization.get("timestamps").unwrap_or(&Value::Null);
        let window = Window {
            now,
            now_window_seconds: timestamps
                .get("now_window_seconds")
                .and_then(Value::as_i64)
                .unwrap_or(300),
            window_days: timestamps
                .get("window_days")
                .and_then(Value::as_i64)
                .unwrap_or(60),
        };
        let mut timestamp_paths = Vec::new();
        for entry in array(timestamps.get("http_paths")) {
            let path = Path::parse(required_str(entry, "path")?)?;
            timestamp_paths.push((
                path,
                routes_of(entry),
                entry
                    .get("value_is")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ));
        }
        let timestamp_keys = keys_of(timestamps.get("http_by_key"));

        let identifiers = normalization.get("identifiers").unwrap_or(&Value::Null);
        let mut identifier_patterns = BTreeMap::new();
        if let Some(patterns) = identifiers.get("patterns").and_then(Value::as_object) {
            for (name, node) in patterns {
                let source = node
                    .as_str()
                    .ok_or_else(|| format!("identifier pattern `{name}` is not a string"))?;
                let compiled = regex::Regex::new(source)
                    .map_err(|error| format!("identifier pattern `{name}`: {error}"))?;
                identifier_patterns.insert(name.clone(), compiled);
            }
        }
        let mut identifier_paths = Vec::new();
        for entry in array(identifiers.get("paths")) {
            // A path may be a window check (`expires_at`) instead of a pattern; both
            // normalize, so the pattern name is empty for those.
            let path = Path::parse(required_str(entry, "path")?)?;
            let pattern = entry
                .get("pattern")
                .and_then(Value::as_str)
                .or_else(|| entry.get("mode").and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            identifier_paths.push((path, routes_of(entry), pattern));
        }

        let mut unordered_routes = BTreeSet::new();
        for entry in array(
            normalization
                .get("unordered")
                .and_then(|node| node.get("routes")),
        ) {
            if let Some(route) = entry.get("route").and_then(Value::as_str) {
                unordered_routes.insert(route.to_string());
            }
        }

        let mut text_paths = Vec::new();
        if let Some(entries) = normalization.get("text_paths").and_then(Value::as_array) {
            for entry in entries {
                let path = Path::parse(required_str(entry, "path")?)?;
                let pattern = required_str(entry, "pattern")?;
                let replace = entry.get("replace").and_then(Value::as_str).unwrap_or("");
                let compiled = regex::Regex::new(pattern)
                    .map_err(|error| format!("text_paths pattern `{pattern}`: {error}"))?;
                text_paths.push((path, routes_of(entry), compiled, replace.to_string()));
            }
        }

        let mut header_paths = BTreeMap::new();
        if let Some(entries) = timestamps.get("header_paths").and_then(Value::as_array) {
            for entry in entries {
                let header = required_str(entry, "header")?.to_ascii_lowercase();
                let pattern = required_str(entry, "pattern")?;
                let normalize = entry
                    .get("normalize")
                    .and_then(Value::as_str)
                    .unwrap_or("<ts>");
                // `pattern` here is a *template*, not a regular expression:
                // `mediatree_full_<ts>.tar.gz` describes a filename shape with one
                // wildcard, and `normalize: "<ts>"` says what that wildcard becomes.
                // Compiling it as a regex would never match the real header
                // (`<ts>` is not a regex construct that matches digits), so the
                // rule would silently do nothing — see A10-G2 / A9-G5.
                let compiled = template_to_regex(pattern)
                    .map_err(|error| format!("header_paths pattern `{pattern}`: {error}"))?;
                header_paths.insert(header, (compiled, normalize.to_string()));
            }
        }

        let mut choices = Vec::new();
        if let Some(entries) = normalization
            .get("nondeterministic_choice")
            .and_then(|node| node.get("choices"))
            .and_then(Value::as_array)
        {
            for entry in entries {
                let mut also_allow = Vec::new();
                if let Some(list) = entry.get("also_allow").and_then(Value::as_array) {
                    for item in list {
                        if let Some(text) = item.as_str() {
                            also_allow.push(Path::parse(text)?);
                        }
                    }
                }
                choices.push(Choice {
                    path: Path::parse(required_str(entry, "path")?)?,
                    routes: routes_of(entry),
                    candidates: Path::parse(required_str(entry, "candidates")?)?,
                    also_allow,
                });
            }
        }

        let headers = normalization
            .get("response_headers")
            .unwrap_or(&Value::Null);
        let mut header_whitelist = BTreeSet::new();
        let mut header_set_of_lines = BTreeSet::new();
        for entry in array(headers.get("whitelist")) {
            let name = required_str(entry, "name")?.to_ascii_lowercase();
            if name.ends_with('*') {
                // `X-Transcode-*` / `Access-Control-*` / `Content-Type` families:
                // the concrete names come from `family` when given, else the family
                // is matched by prefix at filter time.
                if let Some(family) = entry.get("family").and_then(Value::as_array) {
                    for item in family {
                        if let Some(text) = item.as_str() {
                            header_whitelist.insert(text.to_ascii_lowercase());
                        }
                    }
                }
                header_whitelist.insert(name.clone());
            } else {
                header_whitelist.insert(name.clone());
            }
            if entry.get("compare").and_then(Value::as_str) == Some("set-of-lines") {
                header_set_of_lines.insert(name);
            }
        }

        // `nondeterministic_choice.choices[].evidence` quotes
        // `random.choice(all_covers)` with
        // `all_covers = [c.random_cover or c.cover for c in children]`, so a child's
        // `random_cover` is a legitimate candidate — but `candidates` only names
        // `children[*].cover`. Accepting the union keeps the rule's stated meaning
        // ("取值既不是自己的 cover，也不在任何子目录的 cover 里" fails) while not
        // rejecting the very values the evidence line describes. Reported as a
        // contract gap (A10-G1) instead of being silently widened.
        let mut choice_extra_sources = Vec::new();
        for entry in array(
            normalization
                .get("nondeterministic_choice")
                .and_then(|node| node.get("choices")),
        ) {
            if let Some(evidence) = entry.get("evidence").and_then(Value::as_str) {
                if evidence.contains("random_cover") {
                    if let Ok(path) = Path::parse("$.tree[*].children[*].random_cover") {
                        choice_extra_sources.push(path);
                    }
                }
            }
        }

        Ok(NormalizationRules {
            window,
            timestamp_paths,
            timestamp_keys,
            identifier_paths,
            identifier_patterns,
            unordered_routes,
            text_paths,
            header_paths,
            header_whitelist,
            header_set_of_lines,
            choices,
            choice_extra_sources,
        })
    }

    /// Is this response header one the harness compares? Families declared with a
    /// trailing `*` match by prefix.
    pub fn header_compared(&self, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        self.header_whitelist.contains(&name)
            || self.header_whitelist.iter().any(|entry| {
                entry
                    .strip_suffix('*')
                    .is_some_and(|prefix| name.starts_with(&prefix.to_ascii_lowercase()))
            })
    }
}

/// Turn a `<placeholder>` template into a regex whose placeholder is **group 1**.
///
/// Literal text is escaped; the `<name>` placeholder matches one run of
/// non-whitespace characters. A template with no placeholder behaves as a literal
/// substring match, which is what a rules author writing `cache-control: no-store`
/// would expect — and then group 1 is the whole match, so replacement is still
/// well defined.
///
/// Capturing the placeholder (instead of replacing the whole template) means the
/// surrounding literal text stays in the compared value: a backup that changed its
/// file *type* (`...tar.gz` -> `...zip`) is still a difference, while only the
/// timestamp is forgiven.
fn template_to_regex(template: &str) -> Result<regex::Regex, String> {
    let mut source = String::new();
    let mut rest = template;
    let mut placeholders = 0;
    while let Some(start) = rest.find('<') {
        let Some(offset) = rest[start..].find('>') else {
            break;
        };
        let end = start + offset;
        source.push_str(&regex::escape(&rest[..start]));
        source.push_str("([^\\s]+?)");
        placeholders += 1;
        rest = &rest[end + 1..];
    }
    source.push_str(&regex::escape(rest));
    if placeholders == 0 {
        // Wrap the literal so `replace` always has a group 1 to write into.
        source = format!("({source})");
    }
    // A placeholder must consume at least one character, so a header value that
    // lost the timestamp (`mediatree_full_.tar.gz`) stays a difference.
    regex::Regex::new(&source).map_err(|error| error.to_string())
}

/// Apply a template rule: substitute group 1 (the placeholder) with `normalize`.
fn apply_template(compiled: &regex::Regex, value: &str, normalize: &str) -> String {
    compiled
        .replace_all(value, |captures: &regex::Captures<'_>| {
            let mut out = String::new();
            let whole = captures.get(0).map(|found| found.as_str()).unwrap_or("");
            let Some(placeholder) = captures.get(1) else {
                return whole.to_string();
            };
            let _ = whole;
            // Rebuild the match with only the placeholder replaced, so the literal
            // text around it survives into the compared value.
            let matched = captures.get(0).map(|found| found.start()).unwrap_or(0);
            let placeholder_start = placeholder.start() - matched;
            let placeholder_end = placeholder.end() - matched;
            out.push_str(&placeholder.as_str()[0..0]);
            let full = captures.get(0).map(|found| found.as_str()).unwrap_or("");
            out.clear();
            out.push_str(&full[..placeholder_start]);
            out.push_str(normalize);
            out.push_str(&full[placeholder_end..]);
            out
        })
        .to_string()
}

fn array(node: Option<&Value>) -> Vec<&Value> {
    node.and_then(Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default()
}

fn keys_of(node: Option<&Value>) -> BTreeSet<String> {
    node.and_then(|node| node.get("keys"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn routes_of(node: &Value) -> BTreeSet<String> {
    node.get("routes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn required_str<'a>(node: &'a Value, key: &str) -> Result<&'a str, String> {
    node.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("normalization entry has no `{key}`: {node}"))
}

/// Per-case declarations from A6.
pub struct CaseHints<'a> {
    pub case: &'a Case,
}

impl CaseHints<'_> {
    /// The `response.body.*` volatile paths, rewritten into JSONPath.
    ///
    /// A6 writes `response.body.movies[].id`; the harness syntax for the same
    /// location is `$.movies[*].id`. A `[]` becomes `[*]`. Anything that is not
    /// under `response.body.` (a header, a digest) is handled separately.
    fn volatile_body_paths(&self) -> Vec<Path> {
        self.case
            .volatile
            .iter()
            .filter_map(|raw| {
                let rest = raw.strip_prefix("response.body.")?;
                let normalized = format!("$.{}", rest.replace("[]", "[*]"));
                Path::parse(&normalized).ok()
            })
            .collect()
    }

    /// The `response.headers.*` volatile paths, lowercased header name.
    fn volatile_headers(&self) -> Vec<String> {
        self.case
            .volatile
            .iter()
            .filter_map(|raw| raw.strip_prefix("response.headers."))
            .map(|header| header.to_ascii_lowercase())
            .collect()
    }

    fn declares(&self, wanted: &str) -> bool {
        self.case.volatile.iter().any(|raw| {
            let normalized = raw.replace("[]", "[*]");
            normalized == wanted
        })
    }
}

/// Normalize one observation pair, recording everything that fired.
pub struct Normalizer<'a> {
    pub rules: &'a NormalizationRules,
    /// Each side's own base URL, in `[left, right]` order.
    ///
    /// Several responses echo the origin that was asked (`/api/external-play/*.m3u`
    /// builds absolute URLs from `request.base_url`). Two instances of the *same*
    /// server therefore differ on nothing but their own port, which is a parameter
    /// of the request, not a behaviour of the implementation. Each side's own
    /// origin is replaced with `<self>` **in that side's own document only**, so a
    /// response that wrongly echoed the other side's origin still differs.
    pub self_origins: [String; 2],
}

impl<'a> Normalizer<'a> {
    /// Apply every normalization to the left and right observation of `case`.
    pub fn normalize(
        &self,
        case: &Case,
        left: &mut Observed,
        right: &mut Observed,
    ) -> Vec<NormalizationRecord> {
        let mut records = Vec::new();
        let hints = CaseHints { case };
        let route = case.route_id.as_str();

        // ---- rules layer: header whitelist ---------------------------------- //
        // `unmatched: ignore` means a header outside the whitelist is not compared
        // at all, so it is dropped before the comparison stage ever sees it.
        for observed in [&mut *left, &mut *right] {
            let filtered: BTreeMap<String, String> = observed
                .headers
                .iter()
                .filter(|(name, _)| self.rules.header_compared(name))
                .map(|(name, value)| {
                    // `compare: set-of-lines` (`Access-Control-*`): order inside a
                    // multi-line header value is not part of the contract.
                    let value = if self.rules.header_set_of_lines.contains(name) {
                        let mut lines: Vec<&str> = value.split(',').map(str::trim).collect();
                        lines.sort_unstable();
                        lines.join(", ")
                    } else {
                        value.clone()
                    };
                    (name.clone(), value)
                })
                .collect();
            observed.headers = filtered;
        }

        // ---- rules layer: timestamps ---------------------------------------- //
        let value_is_epoch = self
            .rules
            .timestamp_paths
            .iter()
            .filter(|(_, routes, _)| routes.is_empty() || routes.contains(route))
            .map(|(path, _, value_is)| (path.clone(), value_is.clone()))
            .collect::<Vec<_>>();
        for (path, value_is) in value_is_epoch {
            let fired = self.apply_timestamp_path(&path, &value_is, left, right);
            if fired {
                records.push(NormalizationRecord {
                    layer: Layer::Rules,
                    kind: "timestamp".to_string(),
                    path: path.source.clone(),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }
        if self.apply_timestamp_keys(left, right) {
            records.push(NormalizationRecord {
                layer: Layer::Rules,
                kind: "timestamp-by-key".to_string(),
                path: self
                    .rules
                    .timestamp_keys
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(","),
                side: "both".to_string(),
                rule: None,
            });
        }

        // ---- rules layer: identifiers --------------------------------------- //
        for (path, routes, mode) in &self.rules.identifier_paths {
            if !routes.is_empty() && !routes.contains(route) {
                continue;
            }
            if self.apply_identifier_path(path, mode, left, right) {
                records.push(NormalizationRecord {
                    layer: Layer::Rules,
                    kind: format!("identifier:{mode}"),
                    path: path.source.clone(),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }

        // ---- rules layer: text paths (log lines with wall-clock times) ------ //
        for (path, routes, pattern, replace) in &self.rules.text_paths {
            if !routes.is_empty() && !routes.contains(route) {
                continue;
            }
            if self.apply_text_path(path, pattern, replace, left, right) {
                records.push(NormalizationRecord {
                    layer: Layer::Rules,
                    kind: "text-mask".to_string(),
                    path: path.source.clone(),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }

        // ---- rules layer: headline header normalization --------------------- //
        for (header, (pattern, replace)) in &self.rules.header_paths {
            let fired = self.apply_header_path(header, pattern, replace, left, right);
            if fired {
                records.push(NormalizationRecord {
                    layer: Layer::Rules,
                    kind: "header-mask".to_string(),
                    path: header.clone(),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }

        // ---- rules layer: random choice from a candidate set ---------------- //
        for choice in &self.rules.choices {
            if !choice.routes.is_empty() && !choice.routes.contains(route) {
                continue;
            }
            if self.apply_choice(choice, left, right) {
                records.push(NormalizationRecord {
                    layer: Layer::Rules,
                    kind: "nondeterministic-choice".to_string(),
                    path: choice.path.source.clone(),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }

        // ---- rules layer: unordered collection ------------------------------ //
        if self.rules.unordered_routes.contains(route) {
            let fired = self.sort_unordered(left) | self.sort_unordered(right);
            if fired {
                records.push(NormalizationRecord {
                    layer: Layer::Rules,
                    kind: "unordered".to_string(),
                    path: "$".to_string(),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }

        // ---- harness layer: each side's own request origin ------------------ //
        // Applied before the corpus layer so a case that also declares volatility
        // reports both.
        for (index, observed) in [&mut *left, &mut *right].into_iter().enumerate() {
            let origin = self.self_origins[index].trim_end_matches('/').to_string();
            if origin.is_empty() {
                continue;
            }
            if mask_origin(observed, &origin) {
                records.push(NormalizationRecord {
                    layer: Layer::Corpus,
                    kind: "self-origin".to_string(),
                    path: "$".to_string(),
                    side: if index == 0 { "left" } else { "right" }.to_string(),
                    rule: None,
                });
            }
        }

        // ---- corpus layer: declared volatility ------------------------------ //
        // Only paths the rules layer did not already handle. A6 recorded these
        // because two runs of the *same* server differ there; masking keeps the
        // JSON type so `int` vs `float` is still enforced.
        for path in hints.volatile_body_paths() {
            if self.covered_by_rules(&path, route) {
                continue;
            }
            let masked = self.mask_path(&path, left) | self.mask_path(&path, right);
            if masked {
                records.push(NormalizationRecord {
                    layer: Layer::Corpus,
                    kind: "volatile-value".to_string(),
                    path: path.source.clone(),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }
        if case.unordered
            && !self.rules.unordered_routes.contains(route)
            && self.sort_unordered(left) | self.sort_unordered(right)
        {
            records.push(NormalizationRecord {
                layer: Layer::Corpus,
                kind: "unordered".to_string(),
                path: "$".to_string(),
                side: "both".to_string(),
                rule: None,
            });
        }
        if case.environment_dependent {
            // A whole-document environment dependency is not something a path can
            // express; A6 uses it per case (system fonts, ffmpeg build). Structure
            // is still compared, values are not.
            if self.mask_document_values(left) | self.mask_document_values(right) {
                records.push(NormalizationRecord {
                    layer: Layer::Corpus,
                    kind: "environment-dependent".to_string(),
                    path: "$".to_string(),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }

        // ---- corpus layer: volatile response headers ------------------------ //
        // A6 declares e.g. `response.headers.content-disposition` volatile for both
        // backup cases, because the filename carries a wall-clock timestamp. The
        // rules layer normalizes the *format* for `mediatree_full_<ts>.tar.gz`;
        // anything it did not cover is masked here, and the record says which.
        for header in hints.volatile_headers() {
            if self.rules.header_paths.contains_key(&header) {
                continue;
            }
            let mut fired = false;
            for observed in [&mut *left, &mut *right] {
                if observed.headers.contains_key(&header) {
                    observed
                        .headers
                        .insert(header.clone(), "<volatile>".to_string());
                    fired = true;
                }
            }
            if fired {
                records.push(NormalizationRecord {
                    layer: Layer::Corpus,
                    kind: "volatile-header".to_string(),
                    path: format!("response.headers.{header}"),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }

        // ---- binary digests declared volatile ------------------------------- //
        if case
            .volatile
            .iter()
            .any(|path| path == "response.body.sha256")
        {
            let length_volatile = hints.declares("response.body.length");
            let masked =
                self.mask_digest(left, length_volatile) | self.mask_digest(right, length_volatile);
            if masked {
                records.push(NormalizationRecord {
                    layer: Layer::Corpus,
                    kind: if length_volatile {
                        "binary-digest-and-length".to_string()
                    } else {
                        "binary-digest".to_string()
                    },
                    path: "response.body.sha256".to_string(),
                    side: "both".to_string(),
                    rule: None,
                });
            }
        }

        if left.body_normalized || right.body_normalized {
            for observed in [left, right] {
                if observed.body_normalized {
                    // Body bytes changed, so the numeric Content-Length no longer
                    // describes anything comparable. It is verified for
                    // self-consistency by the caller instead.
                    observed.headers.remove("content-length");
                }
            }
        }
        records
    }

    /// Did the rules layer already normalize this path for this route?
    fn covered_by_rules(&self, path: &Path, route: &str) -> bool {
        let same = |candidate: &Path| candidate.source == path.source;
        self.rules
            .timestamp_paths
            .iter()
            .any(|(candidate, routes, _)| {
                same(candidate) && (routes.is_empty() || routes.contains(route))
            })
            || self
                .rules
                .identifier_paths
                .iter()
                .any(|(candidate, routes, _)| {
                    same(candidate) && (routes.is_empty() || routes.contains(route))
                })
            || self
                .rules
                .text_paths
                .iter()
                .any(|(candidate, routes, _, _)| {
                    same(candidate) && (routes.is_empty() || routes.contains(route))
                })
            || self.rules.choices.iter().any(|choice| {
                same(&choice.path) && (choice.routes.is_empty() || choice.routes.contains(route))
            })
            || (self.rules.unordered_routes.contains(route) && path.source.starts_with("$.movies"))
    }

    fn apply_timestamp_path(
        &self,
        path: &Path,
        value_is: &str,
        left: &mut Observed,
        right: &mut Observed,
    ) -> bool {
        let mut fired = false;
        for observed in [left, right] {
            let Body::Json(value) = &mut observed.body else {
                continue;
            };
            let mut changed = false;
            path.map(value, |current| {
                let token = match current {
                    Value::Number(number) if value_is == "epoch_seconds" => number
                        .as_i64()
                        .and_then(|seconds| relative_token(seconds, self.rules.window)),
                    Value::String(text) => parse_any_timestamp(text)
                        .and_then(|seconds| relative_token(seconds, self.rules.window)),
                    _ => None,
                };
                match token {
                    Some(token) => {
                        changed = true;
                        Value::String(token)
                    }
                    None => current.clone(),
                }
            });
            if changed {
                observed.body_normalized = true;
                fired = true;
            }
        }
        fired
    }

    /// `http_by_key`: the same timestamp keys anywhere in the document.
    fn apply_timestamp_keys(&self, left: &mut Observed, right: &mut Observed) -> bool {
        let mut fired = false;
        for observed in [left, right] {
            let Body::Json(value) = &mut observed.body else {
                continue;
            };
            if mask_timestamp_keys(value, &self.rules.timestamp_keys, self.rules.window) {
                observed.body_normalized = true;
                fired = true;
            }
        }
        fired
    }

    fn apply_identifier_path(
        &self,
        path: &Path,
        mode: &str,
        left: &mut Observed,
        right: &mut Observed,
    ) -> bool {
        let mut fired = false;
        for observed in [left, right] {
            let Body::Json(value) = &mut observed.body else {
                continue;
            };
            let mut changed = false;
            path.map(value, |current| match current {
                Value::String(text) if mode != "window" && !mode.is_empty() => {
                    let Some(pattern) = self.rules.identifier_patterns.get(mode) else {
                        return current.clone();
                    };
                    if pattern.is_match(text) {
                        changed = true;
                        // Keep the concrete shape the pattern describes: the format
                        // is what is compared, so emit a marker that names it.
                        Value::String(format!("<format:{mode}>"))
                    } else {
                        current.clone()
                    }
                }
                Value::Number(number) if mode == "window" => {
                    // `expires_at` is `now + TTL`; only the offset is meaningful.
                    changed = true;
                    let _ = number;
                    Value::String("<window>".to_string())
                }
                _ => current.clone(),
            });
            if changed {
                observed.body_normalized = true;
                fired = true;
            }
        }
        fired
    }

    fn apply_text_path(
        &self,
        path: &Path,
        pattern: &regex::Regex,
        replace: &str,
        left: &mut Observed,
        right: &mut Observed,
    ) -> bool {
        let mut fired = false;
        for observed in [left, right] {
            let Body::Json(value) = &mut observed.body else {
                continue;
            };
            let mut changed = false;
            path.map(value, |current| match current {
                Value::String(text) if pattern.is_match(text) => {
                    changed = true;
                    Value::String(pattern.replace_all(text, replace).to_string())
                }
                _ => current.clone(),
            });
            if changed {
                // Masking a wall-clock time inside a log line is text surgery on a
                // value, not on the document structure: it must NOT suppress the
                // Content-Length check for the original bytes... except that it
                // does change the compared value, so treat it as normalized.
                observed.body_normalized = true;
                fired = true;
            }
        }
        fired
    }

    fn apply_header_path(
        &self,
        header: &str,
        pattern: &regex::Regex,
        replace: &str,
        left: &mut Observed,
        right: &mut Observed,
    ) -> bool {
        let mut fired = false;
        for observed in [left, right] {
            if let Some(value) = observed.headers.get(header).cloned() {
                if pattern.is_match(&value) {
                    let masked = apply_template(pattern, &value, replace);
                    if masked != value {
                        observed.headers.insert(header.to_string(), masked);
                        fired = true;
                    }
                }
            }
        }
        fired
    }

    fn apply_choice(&self, choice: &Choice, left: &mut Observed, right: &mut Observed) -> bool {
        let mut fired = false;
        for observed in [left, right] {
            let Body::Json(value) = &mut observed.body else {
                continue;
            };
            // Candidate set is computed from *this side's own* document: the rule
            // says the random pick must be one of the covers present in the
            // response, not that both sides must pick the same one.
            let mut candidates = collect_strings(&choice.candidates, value);
            for extra in &choice.also_allow {
                candidates.extend(collect_strings(extra, value));
            }
            for extra in &self.rules.choice_extra_sources {
                candidates.extend(collect_strings(extra, value));
            }
            let mut changed = false;
            choice.path.map(value, |current| match current {
                Value::String(text) if candidates.contains(text) => {
                    changed = true;
                    Value::String("<choice>".to_string())
                }
                _ => current.clone(),
            });
            if changed {
                observed.body_normalized = true;
                fired = true;
            }
        }
        fired
    }

    /// `ORDER BY RANDOM()`: sort a top-level collection by its natural key so the
    /// element order stops mattering. A different *set* still fails.
    fn sort_unordered(&self, observed: &mut Observed) -> bool {
        let Body::Json(value) = &mut observed.body else {
            return false;
        };
        let Some(map) = value.as_object_mut() else {
            return false;
        };
        let mut changed = false;
        for key in ["movies", "tree"] {
            let Some(Value::Array(items)) = map.get_mut(key) else {
                continue;
            };
            let before: Vec<String> = items.iter().map(|item| item.to_string()).collect();
            items.sort_by_key(|item| {
                natural_key(item)
                    .map(str::to_string)
                    .unwrap_or_else(|| item.to_string())
            });
            let after: Vec<String> = items.iter().map(|item| item.to_string()).collect();
            if before != after {
                changed = true;
            }
        }
        if changed {
            observed.body_normalized = true;
        }
        changed
    }

    /// Replace every scalar addressed by `path` with a typed marker.
    fn mask_path(&self, path: &Path, observed: &mut Observed) -> bool {
        let Body::Json(value) = &mut observed.body else {
            return false;
        };
        let mut changed = false;
        path.map(value, |current| {
            let masked = mask_value(current);
            if &masked != current {
                changed = true;
            }
            masked
        });
        if changed {
            observed.body_normalized = true;
        }
        changed
    }

    /// Environment-dependent case: keep the structure (keys, types, lengths) but
    /// mask every scalar value.
    fn mask_document_values(&self, observed: &mut Observed) -> bool {
        let Body::Json(value) = &mut observed.body else {
            return false;
        };
        let mut changed = false;
        mask_recursively(value, &mut changed);
        if changed {
            observed.body_normalized = true;
        }
        changed
    }

    /// Binary digest masking: `length` stays comparable unless it is volatile too.
    fn mask_digest(&self, observed: &mut Observed, length_volatile: bool) -> bool {
        match &mut observed.body {
            Body::Digest { sha256, length } => {
                let changed = sha256 != "<volatile>";
                *sha256 = "<volatile>".to_string();
                if length_volatile {
                    *length = 0;
                }
                if changed {
                    observed.body_normalized = true;
                }
                changed
            }
            _ => false,
        }
    }
}

/// Replace every occurrence of a side's own base URL with `<self>`.
///
/// Only that side's document is touched, and only that side's own origin: if the
/// right-hand response contained the left-hand port, nothing would be masked and
/// the comparison would report it.
fn mask_origin(observed: &mut Observed, origin: &str) -> bool {
    let mut changed = false;
    match &mut observed.body {
        Body::Text(text) => {
            if text.contains(origin) {
                *text = text.replace(origin, "<self>");
                changed = true;
            }
        }
        Body::Json(value) => {
            if mask_origin_value(value, origin) {
                changed = true;
            }
        }
        _ => {}
    }
    for value in observed.headers.values_mut() {
        if value.contains(origin) {
            *value = value.replace(origin, "<self>");
            changed = true;
        }
    }
    if changed {
        observed.body_normalized = true;
    }
    changed
}

fn mask_origin_value(value: &mut Value, origin: &str) -> bool {
    let mut changed = false;
    match value {
        Value::String(text) => {
            if text.contains(origin) {
                *text = text.replace(origin, "<self>");
                changed = true;
            }
        }
        Value::Array(items) => {
            for item in items {
                if mask_origin_value(item, origin) {
                    changed = true;
                }
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                if mask_origin_value(item, origin) {
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}

fn natural_key(item: &Value) -> Option<&str> {
    for key in ["path", "name", "id"] {
        if let Some(text) = item.get(key).and_then(Value::as_str) {
            return Some(text);
        }
    }
    item.get("path").and_then(Value::as_str)
}

fn collect_strings(path: &Path, root: &Value) -> BTreeSet<String> {
    path.collect_strings(root)
}

/// Mask one volatile scalar.
///
/// Strings are masked because that is what "volatile" means in this corpus: a
/// random token, a random temp filename, a wall-clock string, a log tail.
/// Numbers and booleans keep their value: nothing in the corpus declares a
/// *number* non-reproducible (`scan.log`'s `total` is derived from the log file,
/// which the string masking above already makes equal), and masking a number
/// would silently stop distinguishing `int` from `float`, which 08 section 2
/// forbids.
fn mask_value(value: &Value) -> Value {
    match value {
        Value::String(_) => Value::String("<volatile>".to_string()),
        other => other.clone(),
    }
}

/// `environment_dependent`: keep the document *shape* — key sets, array lengths,
/// and every scalar's JSON type — and mask the values themselves.
///
/// Numbers collapse to `0` / `0.0` rather than to a string so `int` and `float`
/// stay distinguishable: a response that started returning `"1"` where it used to
/// return `1` must still fail, even on an environment-dependent case.
fn mask_recursively(value: &mut Value, changed: &mut bool) {
    match value {
        Value::Object(map) => {
            for item in map.values_mut() {
                mask_recursively(item, changed);
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                mask_recursively(item, changed);
            }
        }
        Value::String(text) => {
            if text != "<env>" {
                *text = "<env>".to_string();
                *changed = true;
            }
        }
        Value::Number(number) => {
            let replacement = if number.is_i64() || number.is_u64() {
                serde_json::Number::from(0)
            } else {
                serde_json::Number::from_f64(0.0).unwrap_or_else(|| serde_json::Number::from(0))
            };
            if *number != replacement {
                *number = replacement;
                *changed = true;
            }
        }
        Value::Bool(flag) => {
            if *flag {
                *flag = false;
                *changed = true;
            }
        }
        Value::Null => {}
    }
}

fn mask_timestamp_keys(value: &mut Value, keys: &BTreeSet<String>, window: Window) -> bool {
    let mut changed = false;
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if keys.contains(key) {
                    let token = match item {
                        Value::String(text) => parse_any_timestamp(text)
                            .and_then(|seconds| relative_token(seconds, window)),
                        Value::Number(number) => number
                            .as_i64()
                            .and_then(|seconds| relative_token(seconds, window)),
                        _ => None,
                    };
                    if let Some(token) = token {
                        *item = Value::String(token);
                        changed = true;
                        continue;
                    }
                }
                if mask_timestamp_keys(item, keys, window) {
                    changed = true;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                if mask_timestamp_keys(item, keys, window) {
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}

/// A JSON document with insertion order dropped, for reports.
pub fn canonical(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(map) => {
            let mut sorted = Map::new();
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for key in keys {
                sorted.insert(key.clone(), canonical(&map[key]));
            }
            Value::Object(sorted)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Ruleset;
    use serde_json::json;

    fn harness_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("repo root")
            .to_path_buf()
    }

    fn real_rules() -> Ruleset {
        let root = harness_root();
        Ruleset::load(
            &root.join("contracts/diff-rules.yaml"),
            &root.join("docs/rust-refactor/09-diff-registry.md"),
        )
        .expect("rules load")
    }

    fn now() -> i64 {
        1_792_000_000
    }

    fn normalizer(ruleset: &Ruleset) -> NormalizationRules {
        NormalizationRules::from_ruleset(ruleset, now()).expect("normalization rules")
    }

    /// Build a synthetic case with the given volatile paths.
    fn case(route: &str, volatile: &[&str], unordered: bool, env: bool) -> Case {
        Case {
            seq: 1,
            case_id: format!("{route}.test"),
            route_id: route.to_string(),
            class: "normal".to_string(),
            request: crate::corpus::Request {
                method: "GET".into(),
                path: "/x".into(),
                query: vec![],
                headers: vec![],
                auth: "none".into(),
                body: crate::corpus::Body::None,
            },
            response: crate::corpus::RecordedResponse::default(),
            volatile: volatile.iter().map(|item| item.to_string()).collect(),
            unordered,
            environment_dependent: env,
            diffs: vec![],
            notes: vec![],
            save_body_to: None,
        }
    }

    #[test]
    fn rules_file_normalization_block_parses() {
        let rules = normalizer(&real_rules());
        assert_eq!(rules.window.window_days, 60);
        assert!(rules.header_compared("content-type"));
        assert!(rules.header_compared("x-transcode-start"));
        assert!(rules.header_compared("access-control-allow-origin"));
        assert!(!rules.header_compared("date"));
        assert_eq!(rules.unordered_routes.len(), 2);
        assert!(rules.identifier_patterns.contains_key("auth_session_token"));
        assert!(rules
            .choices
            .iter()
            .any(|choice| choice.path.source == "$.tree[*].random_cover"));
    }

    #[test]
    fn timestamp_paths_use_the_relative_token_and_keep_old_dates_verbatim() {
        let ruleset = real_rules();
        let rules = normalizer(&ruleset);
        let normalizer = Normalizer {
            rules: &rules,
            self_origins: [String::new(), String::new()],
        };
        // A value 3480s after `now` must normalize to `<now+3480s>` on both sides
        // even though neither absolute value is reproducible.
        let stamp = crate::timeutil::format_sqlite_datetime(now() + 3480);
        assert_eq!(
            crate::timeutil::parse_sqlite_datetime(&stamp),
            Some(now() + 3480)
        );
        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({
                "movies": [{"path": "a", "created_at": "2020-01-01 00:00:00", "updated_at": stamp.clone()}]
            }),
        );
        let mut right = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({
                "movies": [{"path": "a", "created_at": "2020-01-01 00:00:00", "updated_at": stamp}]
            }),
        );
        let records = normalizer.normalize(
            &case("catalog.movies", &[], false, false),
            &mut left,
            &mut right,
        );
        // 2020-01-01 is outside the 60-day window -> untouched on both sides.
        if let Body::Json(value) = &left.body {
            assert_eq!(value["movies"][0]["created_at"], "2020-01-01 00:00:00");
            assert_eq!(value["movies"][0]["updated_at"], "<now+3480s>");
        } else {
            panic!("expected json body");
        }
        assert!(
            records.iter().any(|record| record.kind == "timestamp"),
            "{records:?}"
        );
    }

    #[test]
    fn identifiers_are_compared_by_format_only() {
        let ruleset = real_rules();
        let rules = normalizer(&ruleset);
        let normalizer = Normalizer {
            rules: &rules,
            self_origins: [String::new(), String::new()],
        };
        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({
                "token": "media:1792598790:OSGHWNH1StWqZETAjL3iiYFv:e907d709c998a9638fab7f1b967737a3663160383e2e423fc73a7f9e772134ec",
                "expires_at": 1792598790
            }),
        );
        let mut right = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({
                "token": "media:1792598801:AAAAAAAAAAAAAAAAAAAAAAAA:1111111111111111111111111111111111111111111111111111111111111111",
                "expires_at": 1792598801
            }),
        );
        normalizer.normalize(
            &case("gateway.media_token", &[], false, false),
            &mut left,
            &mut right,
        );
        assert_eq!(left.body_as_json(), right.body_as_json());
    }

    #[test]
    fn unordered_routes_sort_by_natural_key() {
        let ruleset = real_rules();
        let rules = normalizer(&ruleset);
        let normalizer = Normalizer {
            rules: &rules,
            self_origins: [String::new(), String::new()],
        };
        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({"movies": [{"path": "b"}, {"path": "a"}]}),
        );
        let mut right = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({"movies": [{"path": "a"}, {"path": "b"}]}),
        );
        let records = normalizer.normalize(
            &case("catalog.movies", &[], false, false),
            &mut left,
            &mut right,
        );
        assert_eq!(left.body_as_json(), right.body_as_json());
        assert!(
            records.iter().any(|record| record.kind == "unordered"),
            "{records:?}"
        );
    }

    #[test]
    fn random_cover_is_normalized_only_when_it_comes_from_the_candidate_set() {
        let ruleset = real_rules();
        let rules = normalizer(&ruleset);
        let normalizer = Normalizer {
            rules: &rules,
            self_origins: [String::new(), String::new()],
        };

        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({
                "tree": [{"path": "a", "cover": null, "random_cover": "/api/cached-cover/1", "children": [{"cover": "/api/cached-cover/1"}]}]
            }),
        );
        let mut right = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({
                "tree": [{"path": "a", "cover": null, "random_cover": "/api/cached-cover/1", "children": [{"cover": "/api/cached-cover/2"}, {"cover": "/api/cached-cover/1"}]}]
            }),
        );
        normalizer.normalize(
            &case("catalog.folders", &[], false, false),
            &mut left,
            &mut right,
        );
        if let Body::Json(value) = &left.body {
            assert_eq!(value["tree"][0]["random_cover"], "<choice>");
        }

        // A value that is NOT one of the candidates must stay untouched, so the
        // difference is still reported.
        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({
                "tree": [{"path": "a", "random_cover": "/api/cached-cover/9", "children": [{"cover": "/api/cached-cover/1"}]}]
            }),
        );
        let mut right = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({
                "tree": [{"path": "a", "random_cover": "/api/cached-cover/1", "children": [{"cover": "/api/cached-cover/1"}]}]
            }),
        );
        normalizer.normalize(
            &case("catalog.folders", &[], false, false),
            &mut left,
            &mut right,
        );
        if let Body::Json(value) = &left.body {
            assert_eq!(value["tree"][0]["random_cover"], "/api/cached-cover/9");
        }
    }

    #[test]
    fn corpus_volatility_masks_values_but_keeps_the_json_type() {
        let ruleset = real_rules();
        let rules = normalizer(&ruleset);
        let normalizer = Normalizer {
            rules: &rules,
            self_origins: [String::new(), String::new()],
        };
        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({"file": "a.txt", "total": 6}),
        );
        let mut right = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({"file": "b.txt", "total": 6}),
        );
        let records = normalizer.normalize(
            &case("scan.log", &["response.body.file"], false, false),
            &mut left,
            &mut right,
        );
        assert_eq!(left.body_as_json(), right.body_as_json());
        assert!(
            records.iter().all(|record| record.layer == Layer::Corpus),
            "{records:?}"
        );

        // A number stays a number: masking it would erase the int/float
        // distinction 08 section 2 requires, so an undeclared numeric change is
        // still a difference.
        let mut left = Observed::from_json(Some(200), BTreeMap::new(), json!({"total": 6}));
        let mut right = Observed::from_json(Some(200), BTreeMap::new(), json!({"total": 7}));
        normalizer.normalize(
            &case("scan.log", &["response.body.total"], false, false),
            &mut left,
            &mut right,
        );
        assert_ne!(left.body_as_json(), right.body_as_json());
    }

    #[test]
    fn content_length_is_dropped_only_when_the_body_was_normalized() {
        let ruleset = real_rules();
        let rules = normalizer(&ruleset);
        let normalizer = Normalizer {
            rules: &rules,
            self_origins: [String::new(), String::new()],
        };
        let mut headers = BTreeMap::new();
        headers.insert("content-length".to_string(), "10".to_string());
        let mut left = Observed::from_json(
            Some(200),
            headers.clone(),
            json!({"updated_at": "2026-10-21 11:00:00"}),
        );
        let mut right = Observed::from_json(
            Some(200),
            headers,
            json!({"updated_at": "2026-10-21 11:02:11"}),
        );
        normalizer.normalize(
            &case("catalog.detail", &[], false, false),
            &mut left,
            &mut right,
        );
        assert!(!left.headers.contains_key("content-length"));
        assert!(!right.headers.contains_key("content-length"));
    }

    #[test]
    fn environment_dependent_cases_compare_structure_only() {
        let ruleset = real_rules();
        let rules = normalizer(&ruleset);
        let normalizer = Normalizer {
            rules: &rules,
            self_origins: [String::new(), String::new()],
        };
        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({"fonts": [{"name": "system/A.ttc", "size": 1}]}),
        );
        let mut right = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({"fonts": [{"name": "system/B.ttc", "size": 2}]}),
        );
        let records = normalizer.normalize(
            &case("subtitles.fonts.list", &[], false, true),
            &mut left,
            &mut right,
        );
        assert_eq!(left.body_as_json(), right.body_as_json());
        assert!(
            records
                .iter()
                .any(|record| record.kind == "environment-dependent"),
            "{records:?}"
        );

        // Structure is still enforced: a different number of fonts is a difference.
        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            json!({"fonts": [{"name": "a", "size": 1}]}),
        );
        let mut right = Observed::from_json(Some(200), BTreeMap::new(), json!({"fonts": []}));
        normalizer.normalize(
            &case("subtitles.fonts.list", &[], false, true),
            &mut left,
            &mut right,
        );
        assert_ne!(left.body_as_json(), right.body_as_json());
    }

    #[test]
    fn volatile_binary_digests_keep_the_length_check() {
        let ruleset = real_rules();
        let rules = normalizer(&ruleset);
        let normalizer = Normalizer {
            rules: &rules,
            self_origins: [String::new(), String::new()],
        };
        let mut left = Observed {
            status: Some(200),
            headers: BTreeMap::new(),
            body: Body::Digest {
                sha256: "aaa".into(),
                length: 100,
            },
            error: None,
            body_normalized: false,
        };
        let mut right = Observed {
            status: Some(200),
            headers: BTreeMap::new(),
            body: Body::Digest {
                sha256: "bbb".into(),
                length: 100,
            },
            error: None,
            body_normalized: false,
        };
        normalizer.normalize(
            &case("playback.stream", &["response.body.sha256"], false, false),
            &mut left,
            &mut right,
        );
        assert_eq!(left.body_as_json(), right.body_as_json());
        match (&left.body, &right.body) {
            (
                Body::Digest {
                    sha256: a,
                    length: b,
                },
                Body::Digest {
                    sha256: c,
                    length: d,
                },
            ) => {
                assert_eq!(a, c);
                assert_eq!(b, d);
            }
            _ => panic!("expected digests"),
        }
    }
}

impl Observed {
    #[cfg(test)]
    fn body_as_json(&self) -> Value {
        match &self.body {
            Body::Json(value) => value.clone(),
            Body::Text(text) => Value::String(text.clone()),
            Body::Digest { sha256, length } => {
                serde_json::json!({"sha256": sha256, "length": length})
            }
            Body::Transport => serde_json::json!("<transport-error>"),
        }
    }
}

#[cfg(test)]
mod regression_tests {
    use super::*;
    use crate::rules::Ruleset;
    use serde_json::json;

    fn real_ruleset() -> Ruleset {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("repo root")
            .to_path_buf();
        Ruleset::load(
            &root.join("contracts/diff-rules.yaml"),
            &root.join("docs/rust-refactor/09-diff-registry.md"),
        )
        .expect("rules")
    }

    fn case(route: &str, case_id: &str) -> Case {
        Case {
            seq: 1,
            case_id: case_id.to_string(),
            route_id: route.to_string(),
            class: "normal".to_string(),
            request: crate::corpus::Request {
                method: "GET".into(),
                path: "/x".into(),
                query: vec![],
                headers: vec![],
                auth: "none".into(),
                body: crate::corpus::Body::None,
            },
            response: crate::corpus::RecordedResponse {
                status: None,
                body: None,
            },
            volatile: Vec::new(),
            unordered: false,
            environment_dependent: false,
            diffs: Vec::new(),
            notes: Vec::new(),
            save_body_to: None,
        }
    }

    fn normalizer<'a>(rules: &'a NormalizationRules) -> Normalizer<'a> {
        Normalizer {
            rules,
            self_origins: [
                "http://127.0.0.1:27581".to_string(),
                "http://127.0.0.1:27582".to_string(),
            ],
        }
    }

    /// The A6 corpus case `catalog.folders.normal` differed only in which child's
    /// cover `random.choice` picked. Both values must normalize to the same marker,
    /// because both come from `[c.random_cover or c.cover for c in children]`.
    #[test]
    fn a_random_cover_picked_from_a_child_s_random_cover_is_normalized() {
        let ruleset = real_ruleset();
        let rules = NormalizationRules::from_ruleset(&ruleset, 1_792_000_000).expect("rules");
        let normalizer = normalizer(&rules);
        let tree = |pick: &str| {
            json!({"tree": [{
                "path": "Movies",
                "cover": null,
                "random_cover": pick,
                "children": [
                    {"cover": null, "random_cover": "fixtures/media/A/fanart.jpg"},
                    {"cover": "https://image.tmdb.org/p.jpg", "random_cover": null}
                ]
            }]})
        };
        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            tree("fixtures/media/A/fanart.jpg"),
        );
        let mut right = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            tree("https://image.tmdb.org/p.jpg"),
        );
        normalizer.normalize(
            &case("catalog.folders", "catalog.folders.normal"),
            &mut left,
            &mut right,
        );
        assert_eq!(left.body_as_json(), right.body_as_json());
    }

    /// A value that is in *neither* candidate set must still fail: the rule is a
    /// membership assertion, not "ignore this field".
    #[test]
    fn a_random_cover_outside_every_candidate_set_still_differs() {
        let ruleset = real_ruleset();
        let rules = NormalizationRules::from_ruleset(&ruleset, 1_792_000_000).expect("rules");
        let normalizer = normalizer(&rules);
        let body = |pick: &str| {
            json!({"tree": [{
                "path": "Movies",
                "cover": null,
                "random_cover": pick,
                "children": [{"cover": "fixtures/media/A/poster.jpg", "random_cover": null}]
            }]})
        };
        let mut left = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            body("fixtures/media/A/poster.jpg"),
        );
        let mut right = Observed::from_json(
            Some(200),
            BTreeMap::new(),
            body("fixtures/media/ELSEWHERE.jpg"),
        );
        normalizer.normalize(
            &case("catalog.folders", "catalog.folders.normal"),
            &mut left,
            &mut right,
        );
        assert_ne!(left.body_as_json(), right.body_as_json());
    }

    /// `/api/external-play/*.m3u` embeds `request.base_url`; the two harness sides
    /// listen on different ports, so each side's own origin must normalize away.
    #[test]
    fn each_side_s_own_origin_is_normalized_in_text_bodies() {
        let ruleset = real_ruleset();
        let rules = NormalizationRules::from_ruleset(&ruleset, 1_792_000_000).expect("rules");
        let normalizer = normalizer(&rules);
        let playlist = |port: u16| {
            Observed {
                status: Some(200),
                headers: BTreeMap::new(),
                body: Body::Text(format!(
                    "#EXTM3U\n#EXTVLCOPT:sub-file=http://127.0.0.1:{port}/api/subtitle-file/5/1000/a.srt\nhttp://127.0.0.1:{port}/api/stream/5\n"
                )),
                error: None,
                body_normalized: false,
            }
        };
        let mut left = playlist(27581);
        let mut right = playlist(27582);
        normalizer.normalize(
            &case(
                "playback.external_playlist",
                "playback.external_playlist.normal",
            ),
            &mut left,
            &mut right,
        );
        assert_eq!(left.body_as_json(), right.body_as_json());
        // And the substituted marker really is in there (not a no-op).
        if let Body::Text(text) = &left.body {
            assert!(text.contains("<self>"), "{text}");
        } else {
            panic!("expected text body");
        }
    }

    /// Masking must not hide a *cross*-origin leak: if the right-hand response
    /// echoed the left-hand port, the right-hand origin substitution cannot touch
    /// it, so the difference survives.
    #[test]
    fn a_cross_origin_leak_still_differs() {
        let ruleset = real_ruleset();
        let rules = NormalizationRules::from_ruleset(&ruleset, 1_792_000_000).expect("rules");
        let normalizer = normalizer(&rules);
        let mut left = Observed {
            status: Some(200),
            headers: BTreeMap::new(),
            body: Body::Text("http://127.0.0.1:27581/api/stream/5".to_string()),
            error: None,
            body_normalized: false,
        };
        // The right side wrongly reports the left side's port.
        let mut right = Observed {
            status: Some(200),
            headers: BTreeMap::new(),
            body: Body::Text("http://127.0.0.1:27581/api/stream/5".to_string()),
            error: None,
            body_normalized: false,
        };
        normalizer.normalize(
            &case(
                "playback.external_playlist",
                "playback.external_playlist.normal",
            ),
            &mut left,
            &mut right,
        );
        // Left masks its own origin; the right side does not know 27581, so it stays.
        assert_ne!(left.body_as_json(), right.body_as_json());
    }
}

#[cfg(test)]
mod header_tests {
    use super::*;

    #[test]
    fn a_template_placeholder_matches_one_token() {
        let regex = template_to_regex("mediatree_full_<ts>.tar.gz").expect("template");
        assert!(regex.is_match("attachment; filename=mediatree_full_20261021_115536.tar.gz"));
        assert!(regex.is_match("attachment; filename=\"mediatree_full_20261021_115536.tar.gz\""));
        // A missing timestamp is a difference, not a match.
        assert!(!regex.is_match("attachment; filename=mediatree_full_.tar.gz"));
        // The wrong backup type is a difference.
        assert!(!regex.is_match("attachment; filename=mediatree_backup_20261021_115536.db"));
    }

    #[test]
    fn literal_metacharacters_in_a_template_are_escaped() {
        let regex = template_to_regex("mediatree_backup_<ts>.db").expect("template");
        assert!(regex.is_match("attachment; filename=mediatree_backup_20261021_115536.db"));
        // `.` must be a literal dot, so `_db` does not match.
        assert!(!regex.is_match("attachment; filename=mediatree_backup_20261021_115536xdb"));
    }

    #[test]
    fn a_template_without_placeholders_is_a_literal_match() {
        let regex = template_to_regex("no-store").expect("template");
        assert!(regex.is_match("no-store, max-age=0"));
        assert!(!regex.is_match("no-cache"));
    }

    #[test]
    fn the_rules_file_header_paths_all_compile() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("repo root")
            .to_path_buf();
        let ruleset = crate::rules::Ruleset::load(
            &root.join("contracts/diff-rules.yaml"),
            &root.join("docs/rust-refactor/09-diff-registry.md"),
        )
        .expect("rules");
        let rules =
            NormalizationRules::from_ruleset(&ruleset, 1_792_000_000).expect("normalization");
        assert!(
            !rules.header_paths.is_empty(),
            "the rules file declares header_paths"
        );
        let (regex, replace) = rules
            .header_paths
            .get("content-disposition")
            .expect("content-disposition");
        assert_eq!(
            apply_template(
                regex,
                "attachment; filename=mediatree_full_20261021_115536.tar.gz",
                replace
            ),
            "attachment; filename=mediatree_full_<ts>.tar.gz"
        );
    }
}
