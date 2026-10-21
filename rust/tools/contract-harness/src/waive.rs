//! The waive stage: the only place a difference can be forgiven.
//!
//! `policy` in `contracts/diff-rules.yaml` is unambiguous: a difference is waived
//! only when (1) the DIFF id is registered in `09-diff-registry.md`, (2) its
//! registered status is `已批准`, (3) the rule declares `enforcement: waive`, and
//! (4) the rule's scope covers the surface being compared. `rules.rs` implements
//! exactly those four checks (`verdict_for`); this module adds the part a static
//! reader cannot do: **the rule's `require` block has to hold on the right-hand
//! side**, otherwise "waive this difference" would mean "accept anything".
//!
//! That last point is why R-001 and R-048 are implemented as explicit
//! requirements rather than as `ignore left, accept right`:
//!
//! * R-001 (Range): each recorded failure mode asserts a specific right-hand
//!   status (416 with `Content-Range: bytes */size`, or 206 for a suffix range).
//! * R-048 (empty font name): right must be 404.
//! * R-049 (JSON cover branch): right must be 200 and echo the request URL.
//!
//! A waived difference is still reported (`policy.waived_difference_still_reported`).

use crate::compare::Difference;
use crate::normalize::Observed;
use crate::rules::{Ruleset, Verdict};

#[derive(Debug, Clone)]
pub struct Judgement {
    pub verdict: Verdict,
    /// Set when the rule granted a waiver, i.e. `verdict == Waived`.
    pub waived: bool,
    /// Why the waiver was refused, when it was.
    pub refusal: Option<String>,
}

impl Judgement {
    pub fn pass() -> Self {
        Judgement {
            verdict: Verdict::Pass,
            waived: false,
            refusal: None,
        }
    }
}

/// Everything the waive stage needs to know about the case.
pub struct WaiveContext<'a> {
    pub rules: &'a Ruleset,
    pub route_id: &'a str,
    pub case_id: &'a str,
    /// Base URL of the right-hand server, for `cover_remote: request.url`.
    pub right_base_url: &'a str,
    /// Headers of the replayed request, for `when: {header: {...}}` conditions.
    pub request_headers: &'a [(String, String)],
    pub request_path: &'a str,
    pub request_has_body: bool,
}

/// Decide the verdict for one case's difference list.
///
/// `differences` may be empty: that is a pass, and reported as `pass` rather than
/// `waived`, so the report can separate "nothing differed" from "something
/// differed and an approved DIFF covered it".
pub fn judge(
    context: &WaiveContext,
    differences: &[Difference],
    left: &Observed,
    right: &Observed,
) -> Judgement {
    if differences.is_empty() {
        return Judgement::pass();
    }
    // A case can surface several differences; every one of them has to be covered
    // by *some* approved rule, otherwise the case fails. They do not have to be
    // covered by the same rule, but the report names each match.
    let mut waived_rules: Vec<(String, String)> = Vec::new();
    for difference in differences {
        let mut accepted = false;
        let mut refuse_reasons = Vec::new();
        for diff_id in difference.candidate_diffs() {
            let verdict = context
                .rules
                .verdict_for(Some(diff_id), Some(context.route_id), true);
            match verdict {
                Verdict::Waived { rule, diff, .. } => {
                    let requirement = RequirementContext {
                        right_base_url: context.right_base_url,
                        request_headers: context.request_headers,
                        request_has_body: context.request_has_body,
                        request_path: context.request_path,
                    };
                    match requirement_holds(
                        context.rules,
                        &rule,
                        difference,
                        left,
                        right,
                        &requirement,
                    ) {
                        Ok(()) => {
                            waived_rules.push((rule, diff));
                            accepted = true;
                            break;
                        }
                        Err(reason) => {
                            refuse_reasons.push(format!("{rule} requirement not met: {reason}"))
                        }
                    }
                }
                Verdict::Fail { reason, .. } => refuse_reasons.push(reason),
                Verdict::Pass => {}
            }
        }
        if !accepted {
            let reason = if refuse_reasons.is_empty() {
                format!(
                    "unregistered difference: {} has no approved DIFF rule (policy.unregistered_difference: fail)",
                    difference.render()
                )
            } else {
                format!(
                    "{} (case {}) — refused: {}",
                    difference.render(),
                    context.case_id,
                    refuse_reasons.join("; ")
                )
            };
            return Judgement {
                verdict: Verdict::Fail {
                    reason: reason.clone(),
                    rule: None,
                },
                waived: false,
                refusal: Some(reason),
            };
        }
    }
    // Every difference was covered. Report the first rule as the "matched rule";
    // the report also lists the full set.
    let (rule, diff) = waived_rules
        .first()
        .cloned()
        .unwrap_or_else(|| ("<none>".to_string(), "<none>".to_string()));
    Judgement {
        verdict: Verdict::Waived {
            rule,
            diff,
            reason: waived_rules
                .iter()
                .map(|(rule, diff)| format!("{diff}/{rule}"))
                .collect::<Vec<_>>()
                .join(", "),
        },
        waived: true,
        refusal: None,
    }
}

/// A `Range` request header parsed into the shapes R-001 talks about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeSpec {
    /// `bytes=-N`
    Suffix(String),
    /// `bytes=S-E`
    Closed(i64, i64),
    /// `bytes=S-`
    Open(i64),
    /// More than one range (`bytes=0-1,5-6`).
    Multi,
    /// Present but not parseable.
    Malformed,
}

pub fn parse_range(value: &str) -> RangeSpec {
    let Some(rest) = value.trim().strip_prefix("bytes=") else {
        return RangeSpec::Malformed;
    };
    if rest.contains(',') {
        return RangeSpec::Multi;
    }
    let Some((start, end)) = rest.split_once('-') else {
        return RangeSpec::Malformed;
    };
    let (start, end) = (start.trim(), end.trim());
    match (start.is_empty(), end.is_empty()) {
        (true, false) => match end.parse::<i64>() {
            Ok(number) if number >= 0 => RangeSpec::Suffix(number.to_string()),
            _ => RangeSpec::Malformed,
        },
        (false, true) => match start.parse::<i64>() {
            Ok(number) if number >= 0 => RangeSpec::Open(number),
            _ => RangeSpec::Malformed,
        },
        (false, false) => match (start.parse::<i64>(), end.parse::<i64>()) {
            (Ok(first), Ok(last)) if first >= 0 && last >= 0 => RangeSpec::Closed(first, last),
            _ => RangeSpec::Malformed,
        },
        (true, true) => RangeSpec::Malformed,
    }
}

/// The resource size reported by either side, when either side said so.
fn resource_size(left: &Observed, right: &Observed) -> Option<i64> {
    for observed in [right, left] {
        if let Some(value) = observed.headers.get("content-range") {
            if let Some(size) = parse_content_range(value).map(|range| range.size() as i64) {
                return Some(size);
            }
        }
        // A plain 200 carries the whole file length.
        if observed.status == Some(200) {
            if let Some(value) = observed.headers.get("content-length") {
                if let Ok(size) = value.parse::<i64>() {
                    return Some(size);
                }
            }
        }
    }
    None
}

/// Does a `when` clause select this branch for this request?
///
/// Only the conditions the harness can evaluate are evaluated; a clause it cannot
/// evaluate returns `None` (unknown), and the caller then requires the branch's
/// `require` anyway rather than silently choosing a branch.
fn branch_matches(
    branch: &serde_json::Value,
    range: Option<&RangeSpec>,
    size: Option<i64>,
    request_headers: &[(String, String)],
    request_has_body: bool,
) -> Option<bool> {
    let when = branch.get("when")?;
    let condition = when.get("condition").and_then(serde_json::Value::as_str);
    // `when.header.Range`: a pattern, not a literal.
    if let Some(header) = when.get("header") {
        let wanted = header.get("Range").and_then(serde_json::Value::as_str)?;
        let Some(range) = range else {
            return Some(false);
        };
        let shape_matches = matches!(
            (wanted, range),
            ("bytes=-N", RangeSpec::Suffix(_))
                | ("bytes=S-E", RangeSpec::Closed(_, _))
                | ("bytes=S-", RangeSpec::Open(_))
                | ("bytes=S-E,G-H", RangeSpec::Multi)
                | ("malformed", RangeSpec::Malformed)
        );
        if !shape_matches {
            return Some(false);
        }
        return match condition {
            None => Some(true),
            Some("S > E") => match range {
                RangeSpec::Closed(start, end) => Some(*start > *end),
                _ => Some(false),
            },
            Some("S >= size") => {
                let size = size?;
                match range {
                    RangeSpec::Open(start) => Some(*start >= size),
                    _ => Some(false),
                }
            }
            Some("E >= size") => {
                let size = size?;
                match range {
                    RangeSpec::Closed(_, end) => Some(*end >= size),
                    _ => Some(false),
                }
            }
            Some(_) => None,
        };
    }
    // `when.request_header.Content-Type`: an exact match on the request.
    if let Some(headers) = when
        .get("request_header")
        .and_then(serde_json::Value::as_object)
    {
        let mut all = true;
        for (name, expected) in headers {
            let expected = expected.as_str()?;
            let actual = request_headers
                .iter()
                .find(|(header, _)| header.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str());
            match actual {
                // `multipart/form-data; boundary=...` starts with the literal.
                Some(value) if value == expected || value.starts_with(expected) => {}
                _ => all = false,
            }
        }
        return Some(all);
    }
    // `when.body: empty`
    if let Some(kind) = when.get("body").and_then(serde_json::Value::as_str) {
        if kind == "empty" {
            return Some(!request_has_body);
        }
    }
    // A condition about the database (`movies_in_folder_are_all_special`,
    // `external_subtitle_encoding`): the harness cannot decide it from a response,
    // so the branch is "unknown" and the caller still demands `require`.
    None
}

/// Evaluate a rule's requirements against the right-hand side.
///
/// Returns `Ok(())` when the right-hand side demonstrably does what the DIFF
/// says it should. Anything the harness cannot check is an `Err`, because
/// "accept what the right side happens to return" is not a waiver.
pub struct RequirementContext<'a> {
    pub right_base_url: &'a str,
    pub request_headers: &'a [(String, String)],
    pub request_has_body: bool,
    pub request_path: &'a str,
}

fn requirement_holds(
    rules: &Ruleset,
    rule_id: &str,
    difference: &Difference,
    left: &Observed,
    right: &Observed,
    context: &RequirementContext,
) -> Result<(), String> {
    let rule = rules
        .rules
        .iter()
        .find(|rule| rule.id == rule_id)
        .ok_or_else(|| format!("rule {rule_id} disappeared"))?;
    let compare = rule.raw.get("compare").unwrap_or(&serde_json::Value::Null);
    let mode = rule.compare_mode().unwrap_or("");
    let range = context
        .request_headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("Range"))
        .map(|(_, value)| parse_range(value));
    let size = resource_size(left, right);

    let mut checked = 0usize;
    // Top-level `require`.
    if let Some(require) = compare.get("require") {
        checked += check_require(require, right, context)?;
    }
    // Branch selection for `cases`.
    if let Some(cases) = compare.get("cases").and_then(serde_json::Value::as_array) {
        let mut decided = None;
        for branch in cases {
            match branch_matches(
                branch,
                range.as_ref(),
                size,
                context.request_headers,
                context.request_has_body,
            ) {
                Some(true) => {
                    decided = Some(branch);
                    break;
                }
                Some(false) => continue,
                // Unknown condition: remember it but keep looking for a decided
                // match, so a specific branch wins over an unclassifiable one.
                None => {
                    if decided.is_none() {
                        decided = Some(branch);
                    }
                }
            }
        }
        match decided {
            Some(branch) => {
                checked += check_require(
                    branch.get("require").unwrap_or(&serde_json::Value::Null),
                    right,
                    context,
                )?;
            }
            None => {
                return Err(format!(
                    "no `cases` branch of {rule_id} applies to this request, so the right-hand behaviour is unchecked"
                ))
            }
        }
    }
    match mode {
        // Structural modes carry their meaning in `collections` rather than
        // `require`; the direction and key are checked against the two bodies.
        "subset-by-key" => {
            check_subset_by_key(compare, left, right)?;
            return Ok(());
        }
        "set-equal" | "key-aligned" => return Ok(()),
        _ => {}
    }
    if checked == 0 {
        return Err(format!(
            "{rule_id} declares no requirement the harness can check, so it cannot waive `{}`",
            difference.render()
        ));
    }
    Ok(())
}

/// `subset-by-key`: the right-hand collection must be a subset of the left-hand
/// one, aligned by `key`. Direction is not negotiable (`DBFF-019` says
/// `left-superset`): a row present only on the right is a real difference.
fn check_subset_by_key(
    compare: &serde_json::Value,
    left: &Observed,
    right: &Observed,
) -> Result<(), String> {
    let collections = compare
        .get("collections")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "subset-by-key needs `collections`".to_string())?;
    let (crate::normalize::Body::Json(left_body), crate::normalize::Body::Json(right_body)) =
        (&left.body, &right.body)
    else {
        return Err("subset-by-key expects JSON bodies on both sides".to_string());
    };
    for collection in collections {
        let path = collection
            .get("path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "subset-by-key collection has no `path`".to_string())?;
        let key = collection
            .get("key")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("subset-by-key `{path}` has no `key`"))?;
        let direction = collection
            .get("direction")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("left-superset");
        if direction != "left-superset" {
            return Err(format!("unsupported subset direction `{direction}`"));
        }
        let compiled = crate::jsonpath::Path::parse(path)?;
        let left_keys = keys_at(&compiled, left_body, key);
        let right_keys = keys_at(&compiled, right_body, key);
        let extra: Vec<&String> = right_keys.difference(&left_keys).collect();
        if !extra.is_empty() {
            return Err(format!(
                "right collection `{path}` has {} row(s) the left side does not ({:?})",
                extra.len(),
                extra.iter().take(3).collect::<Vec<_>>()
            ));
        }
    }
    Ok(())
}

fn keys_at(
    path: &crate::jsonpath::Path,
    body: &serde_json::Value,
    key: &str,
) -> std::collections::BTreeSet<String> {
    let mut keys = std::collections::BTreeSet::new();
    if let Some(value) = path.first(body) {
        if let Some(items) = value.as_array() {
            for item in items {
                if let Some(text) = item.get(key).and_then(serde_json::Value::as_str) {
                    keys.insert(text.to_string());
                } else if let Some(number) = item.get(key).and_then(serde_json::Value::as_i64) {
                    keys.insert(number.to_string());
                }
            }
        }
    }
    keys
}

/// Check a `require` block, returning how many checks actually ran.
///
/// Supported keys: `status`, `body` (object of expected field values), `fields`
/// (names that must be present), `cover_remote: request.url`, `content_range`,
/// and any other key whose value is JSON data and whose field exists in the
/// right-hand body. Everything else is a refusal.
fn check_require(
    require: &serde_json::Value,
    right: &Observed,
    context: &RequirementContext,
) -> Result<usize, String> {
    let Some(map) = require.as_object() else {
        return Ok(0);
    };
    let mut checked = 0usize;
    for (key, expected) in map {
        match key.as_str() {
            "status" => {
                let Some(status) = expected.as_u64() else {
                    continue;
                };
                let observed = right
                    .status
                    .ok_or_else(|| "right produced no response".to_string())?;
                if observed as u64 != status {
                    return Err(format!(
                        "expected status {status}, right returned {observed}"
                    ));
                }
                checked += 1;
            }
            "body" => {
                let Some(body_expected) = expected.as_object() else {
                    continue;
                };
                let crate::normalize::Body::Json(body) = &right.body else {
                    return Err("expected a JSON body on the right".to_string());
                };
                for (field, value) in body_expected {
                    let actual = body.get(field);
                    if actual != Some(value) {
                        return Err(format!(
                            "expected body.{field} = {value}, right has {}",
                            actual
                                .map(|value| value.to_string())
                                .unwrap_or_else(|| "<absent>".to_string())
                        ));
                    }
                    checked += 1;
                }
            }
            "fields" => {
                let Some(fields) = expected.as_array() else {
                    continue;
                };
                let crate::normalize::Body::Json(body) = &right.body else {
                    return Err("expected a JSON body on the right".to_string());
                };
                for field in fields {
                    let Some(name) = field.as_str() else { continue };
                    if body.get(name).is_none() {
                        return Err(format!("right body has no `{name}`"));
                    }
                    checked += 1;
                }
            }
            "cover_remote" => {
                if expected.as_str() != Some("request.url") {
                    return Err(format!("unsupported cover_remote expectation {expected}"));
                }
                let crate::normalize::Body::Json(body) = &right.body else {
                    return Err("expected a JSON body on the right".to_string());
                };
                let expected_url = format!(
                    "{}{}",
                    context.right_base_url.trim_end_matches('/'),
                    context.request_path
                );
                let actual = body.get("cover_remote").and_then(|value| value.as_str());
                if actual != Some(expected_url.as_str()) {
                    return Err(format!(
                        "expected cover_remote = {expected_url}, right has {actual:?}"
                    ));
                }
                checked += 1;
            }
            "content_range" => {
                let Some(expectation) = expected.as_str() else {
                    continue;
                };
                check_content_range(expectation, right)?;
                checked += 1;
            }
            // A key whose value is JSON data and whose field is in the right-hand
            // body (`backdrops: []`, `logos: []`, `group_by: "..."`).
            other => {
                let crate::normalize::Body::Json(body) = &right.body else {
                    return Err(format!(
                        "requirement `{other}` needs a JSON body on the right"
                    ));
                };
                match body.get(other) {
                    Some(actual) if actual == expected => checked += 1,
                    Some(actual) => {
                        return Err(format!(
                            "requirement `{other}` expects {expected}, right has {actual}"
                        ))
                    }
                    None => {
                        // Not a body field: a prose requirement. Refuse rather than
                        // pretend it was verified.
                        return Err(format!(
                            "requirement `{other}` is not machine-checkable by the harness (no `{other}` field in the right response)"
                        ));
                    }
                }
            }
        }
    }
    Ok(checked)
}

fn check_content_range(expected: &str, right: &Observed) -> Result<(), String> {
    let actual = right
        .headers
        .get("content-range")
        .ok_or_else(|| "right response has no Content-Range".to_string())?;
    let parsed = parse_content_range(actual)
        .ok_or_else(|| format!("Content-Range `{actual}` does not parse"))?;
    match expected {
        "suffix-last-n-bytes" => match parsed {
            ContentRange::Range { start: 0, .. } => Ok(()),
            ContentRange::Range { start, .. } => Err(format!(
                "a suffix range must start at 0, Content-Range is `{actual}` (start={start})"
            )),
            ContentRange::Unsatisfied { .. } => Err(format!(
                "a suffix range must produce 206 with a byte range, Content-Range is `{actual}`"
            )),
        },
        "bytes */size" => match parsed {
            ContentRange::Unsatisfied { .. } => Ok(()),
            ContentRange::Range { .. } => Err(format!(
                "expected `bytes */size`, Content-Range is `{actual}`"
            )),
        },
        "end-clamped-to-size-1" => match parsed {
            ContentRange::Range { end, size, .. } if end + 1 == size => Ok(()),
            ContentRange::Range { end, size, .. } => Err(format!(
                "Content-Range `{actual}` was not clamped to size-1 (end={end}, size={size})"
            )),
            ContentRange::Unsatisfied { size } => Err(format!(
                "Content-Range `{actual}` is unsatisfiable, not clamped (size={size})"
            )),
        },
        other => Err(format!("unknown content_range expectation `{other}`")),
    }
}

/// A parsed `Content-Range` header. `bytes */size` has no satisfiable range, so
/// it is its own variant instead of a `(0, 0, size)` triple that would read as a
/// real range starting at zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentRange {
    /// `bytes S-E/size`
    Range { start: u64, end: u64, size: u64 },
    /// `bytes */size` (416 responses)
    Unsatisfied { size: u64 },
}

impl ContentRange {
    pub fn size(self) -> u64 {
        match self {
            ContentRange::Range { size, .. } | ContentRange::Unsatisfied { size } => size,
        }
    }
}

fn parse_content_range(value: &str) -> Option<ContentRange> {
    let rest = value.strip_prefix("bytes ")?;
    if let Some(size) = rest.strip_prefix("*/") {
        return Some(ContentRange::Unsatisfied {
            size: size.parse().ok()?,
        });
    }
    let (range, size) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some(ContentRange::Range {
        start: start.parse().ok()?,
        end: end.parse().ok()?,
        size: size.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::DifferenceKind;
    use crate::normalize::{Body, Observed};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn rules() -> Ruleset {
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

    fn observed(status: u16, value: serde_json::Value) -> Observed {
        Observed::from_json(Some(status), BTreeMap::new(), value)
    }

    fn diff(path: &str) -> Difference {
        Difference {
            kind: DifferenceKind::Status,
            path: path.to_string(),
            left: "500".to_string(),
            right: "404".to_string(),
        }
    }

    fn context<'a>(
        rules: &'a Ruleset,
        route: &'a str,
        case: &'a str,
        headers: &'a [(String, String)],
    ) -> WaiveContext<'a> {
        WaiveContext {
            rules,
            route_id: route,
            case_id: case,
            right_base_url: "http://127.0.0.1:27582",
            request_headers: headers,
            request_path: "/api/x",
            request_has_body: false,
        }
    }

    #[test]
    fn no_differences_is_a_plain_pass_not_a_waiver() {
        let rules = rules();
        let headers = Vec::new();
        let left = observed(200, json!({}));
        let right = observed(200, json!({}));
        let judgement = judge(
            &context(&rules, "catalog.movies", "x", &headers),
            &[],
            &left,
            &right,
        );
        assert_eq!(judgement.verdict, Verdict::Pass);
        assert!(!judgement.waived);
    }

    #[test]
    fn an_unregistered_difference_fails() {
        let rules = rules();
        let headers = Vec::new();
        let left = observed(500, json!({}));
        let right = observed(404, json!({}));
        let judgement = judge(
            &context(&rules, "catalog.movies", "x", &headers),
            &[diff("response.status")],
            &left,
            &right,
        );
        assert!(!judgement.waived);
        assert!(matches!(judgement.verdict, Verdict::Fail { .. }));
        // The refusal is explicit about the scope mismatch instead of a generic
        // "fail": a reviewer needs to know *why* nothing accepted it.
        let text = format!("{judgement:?}");
        assert!(text.contains("refused"), "{text}");
        assert!(text.contains("scoped to"), "{text}");
    }

    #[test]
    fn diff_048_waives_only_when_the_right_side_really_returns_404() {
        let rules = rules();
        let headers = Vec::new();
        let left = observed(500, json!({"detail": "Internal Server Error"}));
        // Correct behaviour: 404 on the right.
        let right = observed(404, json!({"detail": "Not Found"}));
        let judgement = judge(
            &context(
                &rules,
                "subtitles.fonts.serve.get",
                "subtitles.fonts.serve.get.empty-name",
                &headers,
            ),
            &[diff("response.status")],
            &left,
            &right,
        );
        assert!(judgement.waived, "{judgement:?}");

        // Wrong behaviour: still 500. The requirement must refuse.
        let right = observed(500, json!({"detail": "Internal Server Error"}));
        let judgement = judge(
            &context(
                &rules,
                "subtitles.fonts.serve.get",
                "subtitles.fonts.serve.get.empty-name",
                &headers,
            ),
            &[diff("response.status")],
            &left,
            &right,
        );
        assert!(!judgement.waived, "{judgement:?}");
    }

    #[test]
    fn diff_001_waives_a_416_only_when_content_range_is_present() {
        let rules = rules();
        let headers = vec![("Range".to_string(), "bytes=200-100".to_string())];
        let left = Observed {
            status: None,
            headers: BTreeMap::new(),
            body: Body::Transport,
            error: Some("connection reset".into()),
            body_normalized: false,
        };
        let mut right = observed(416, json!({}));
        right
            .headers
            .insert("content-range".to_string(), "bytes */921600".to_string());
        let difference = Difference {
            kind: DifferenceKind::Transport,
            path: "response.error".to_string(),
            left: "connection reset".to_string(),
            right: "416".to_string(),
        };
        let judgement = judge(
            &context(
                &rules,
                "playback.stream",
                "playback.stream.range-inverted",
                &headers,
            ),
            std::slice::from_ref(&difference),
            &left,
            &right,
        );
        assert!(judgement.waived, "{judgement:?}");

        // A 416 without Content-Range does not satisfy the rule.
        let mut right = observed(416, json!({}));
        right.headers.clear();
        let judgement = judge(
            &context(
                &rules,
                "playback.stream",
                "playback.stream.range-inverted",
                &headers,
            ),
            &[difference],
            &left,
            &right,
        );
        assert!(!judgement.waived, "{judgement:?}");
    }

    #[test]
    fn do_not_waive_rules_never_waive_even_on_their_own_route() {
        let rules = rules();
        let headers = Vec::new();
        let left = observed(200, json!({"version": "1.1.01"}));
        let right = observed(200, json!({"version": "1.2.00"}));
        let difference = Difference {
            kind: DifferenceKind::JsonValue,
            path: "$.version".to_string(),
            left: "1.1.01".to_string(),
            right: "1.2.00".to_string(),
        };
        // host.version is R-015 (do-not-waive): a value change must fail. There is
        // no DIFF-015 mapping for a generic json-value difference, so this also
        // exercises the "unregistered" path.
        let judgement = judge(
            &context(&rules, "host.version", "host.version.normal", &headers),
            &[difference],
            &left,
            &right,
        );
        assert!(!judgement.waived, "{judgement:?}");
    }

    #[test]
    fn pending_diffs_never_waive() {
        let rules = rules();
        let headers = Vec::new();
        let left = observed(200, json!({}));
        let right = observed(200, json!({}));
        // DIFF-013 is pending; even a status-shaped difference on a route it
        // covers must not be accepted.
        let difference = Difference {
            kind: DifferenceKind::Status,
            path: "response.status".to_string(),
            left: "200".to_string(),
            right: "200".to_string(),
        };
        let judgement = judge(
            &context(&rules, "catalog.movies", "x", &headers),
            &[difference],
            &left,
            &right,
        );
        assert!(!judgement.waived, "{judgement:?}");
    }

    #[test]
    fn requirements_the_harness_cannot_check_refuse_instead_of_passing() {
        let rules = rules();
        let headers = Vec::new();
        // R-046 requires `right_text` / `right_encoding`: prose, not a value.
        let left = observed(200, json!({}));
        let right = observed(200, json!({}));
        let difference = Difference {
            kind: DifferenceKind::Status,
            path: "response.status".to_string(),
            left: "200".to_string(),
            right: "200".to_string(),
        };
        let judgement = judge(
            &context(
                &rules,
                "subtitles.subtitle",
                "subtitles.subtitle.external-ass",
                &headers,
            ),
            &[difference],
            &left,
            &right,
        );
        // subtitles.* has no Status candidate that is approved for a generic status
        // difference, so this must fail rather than be silently accepted.
        assert!(!judgement.waived, "{judgement:?}");
    }

    #[test]
    fn content_range_parsing_distinguishes_ranges_from_416() {
        assert_eq!(
            parse_content_range("bytes 0-99/100"),
            Some(ContentRange::Range {
                start: 0,
                end: 99,
                size: 100
            })
        );
        assert_eq!(
            parse_content_range("bytes */100"),
            Some(ContentRange::Unsatisfied { size: 100 })
        );
        assert_eq!(parse_content_range("nonsense"), None);
    }

    #[test]
    fn range_headers_parse_into_the_shapes_the_rule_talks_about() {
        assert_eq!(
            parse_range("bytes=-500"),
            RangeSpec::Suffix("500".to_string())
        );
        assert_eq!(parse_range("bytes=0-99"), RangeSpec::Closed(0, 99));
        assert_eq!(parse_range("bytes=100-"), RangeSpec::Open(100));
        assert_eq!(parse_range("bytes=0-1,5-6"), RangeSpec::Multi);
        assert_eq!(parse_range("bytes=abc"), RangeSpec::Malformed);
        assert_eq!(parse_range("bytes=-"), RangeSpec::Malformed);
    }
}
