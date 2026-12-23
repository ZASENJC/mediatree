//! The rules reader: `contracts/diff-rules.yaml` + `09-diff-registry.md`.
//!
//! This is the `harness_api` of 08-verification.md section 2 implemented in Rust,
//! mirroring the reference reader in `tools/golden/validate_diff_rules.py`
//! (`Ruleset.verdict_for`). The nine decision branches are copied one for one,
//! in the same order, so a reviewer can diff the two side by side.
//!
//! Fail-closed is the whole point: every branch that is not explicitly "approved
//! DIFF + `enforcement: waive` + route in scope" yields `Fail`. Nothing here can
//! waive a difference on its own; `waive.rs` additionally has to prove that the
//! rule's `require` block actually holds on the right-hand response.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::yaml;

/// A table row of `09-diff-registry.md`.
#[derive(Debug, Clone)]
pub struct RegistryEntry {
    pub diff: String,
    pub title: String,
    pub status: String,
}

impl RegistryEntry {
    pub fn status_kind(&self) -> StatusKind {
        if self.status.starts_with("已批准") {
            StatusKind::Approved
        } else if self.status == "待批准" {
            StatusKind::Pending
        } else {
            StatusKind::Unknown
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Approved,
    Pending,
    Unknown,
}

/// One `diff_rules` entry, with the fields the harness actually reads lifted out.
#[derive(Debug, Clone)]
pub struct Rule {
    pub id: String,
    pub diff: String,
    pub registry_status: String,
    pub harness: String,
    pub enforcement: String,
    pub scope_routes: Vec<String>,
    pub scope_kind: String,
    pub reason: String,
    /// The untouched rule node: `waive.rs` evaluates `compare` / `when` from it.
    pub raw: Value,
}

impl Rule {
    pub fn grants_waiver(&self) -> bool {
        self.enforcement == "waive"
    }

    pub fn compare_mode(&self) -> Option<&str> {
        self.raw
            .get("compare")
            .and_then(|node| node.get("mode"))
            .and_then(Value::as_str)
            // `pending` rules carry `would_compare` instead of `compare`.
            .or_else(|| {
                self.raw
                    .get("would_compare")
                    .and_then(|node| node.get("mode"))
                    .and_then(Value::as_str)
            })
    }
}

#[derive(Debug, Clone)]
pub struct Ruleset {
    pub document: Value,
    pub rules: Vec<Rule>,
    pub by_diff: BTreeMap<String, usize>,
    pub registry: BTreeMap<String, RegistryEntry>,
}

/// The verdict for one observed difference (or for "no difference").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Waived {
        rule: String,
        diff: String,
        reason: String,
    },
    Fail {
        reason: String,
        rule: Option<String>,
    },
}

impl Verdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Verdict::Pass => "pass",
            Verdict::Waived { .. } => "waived",
            Verdict::Fail { .. } => "fail",
        }
    }

    pub fn is_failure(&self) -> bool {
        matches!(self, Verdict::Fail { .. })
    }
}

impl Ruleset {
    /// Count the rules by `harness` classification, for the report header. A
    /// reviewer needs to know how much of the registry this tool can see at all
    /// (A9: 16 applicable + 6 partial = 22 of 50; the rest is verified elsewhere).
    pub fn harness_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for rule in &self.rules {
            *counts.entry(rule.harness.clone()).or_insert(0) += 1;
        }
        counts
    }

    /// Rules that can actually waive (`enforcement: waive` on an approved DIFF).
    pub fn waiving_rules(&self) -> Vec<&Rule> {
        self.rules
            .iter()
            .filter(|rule| rule.grants_waiver() && rule.registry_status == "approved")
            .collect()
    }

    pub fn load(
        rules_path: &std::path::Path,
        registry_path: &std::path::Path,
    ) -> Result<Self, String> {
        let text = std::fs::read_to_string(rules_path)
            .map_err(|error| format!("cannot read {}: {error}", rules_path.display()))?;
        let document = yaml::parse(&text, &rules_path.display().to_string())?;
        let registry_text = std::fs::read_to_string(registry_path)
            .map_err(|error| format!("cannot read {}: {error}", registry_path.display()))?;
        let registry = parse_registry(&registry_text);
        let mut rules = Vec::new();
        let mut by_diff = BTreeMap::new();
        let raw_rules = document
            .get("diff_rules")
            .and_then(Value::as_array)
            .ok_or_else(|| "diff-rules.yaml has no `diff_rules` sequence".to_string())?;
        for (index, raw) in raw_rules.iter().enumerate() {
            let id = string_field(raw, "id")
                .ok_or_else(|| format!("diff_rules[{index}] has no `id`"))?;
            let diff = string_field(raw, "diff").ok_or_else(|| format!("{id} has no `diff`"))?;
            let scope = raw.get("scope").cloned().unwrap_or(Value::Null);
            let scope_routes = scope
                .get("routes")
                .and_then(Value::as_array)
                .map(|routes| {
                    routes
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let rule = Rule {
                id,
                diff: diff.clone(),
                registry_status: string_field(raw, "registry_status").unwrap_or_default(),
                harness: string_field(raw, "harness").unwrap_or_default(),
                enforcement: string_field(raw, "enforcement").unwrap_or_default(),
                scope_routes,
                scope_kind: string_field(&scope, "kind").unwrap_or_default(),
                reason: string_field(raw, "reason").unwrap_or_default(),
                raw: raw.clone(),
            };
            by_diff.insert(diff, rules.len());
            rules.push(rule);
        }
        Ok(Ruleset {
            document,
            rules,
            by_diff,
            registry,
        })
    }

    pub fn rule(&self, diff: &str) -> Option<&Rule> {
        self.by_diff.get(diff).map(|index| &self.rules[*index])
    }

    /// The registered title of a DIFF, for the report (`09-diff-registry.md`).
    ///
    /// `RegistryEntry.diff` is the key the table was built with; the lookup below
    /// returns the entry for it, so the two cannot disagree.
    pub fn title(&self, diff: &str) -> Option<&str> {
        self.registry
            .get(diff)
            .filter(|entry| entry.diff == diff)
            .map(|entry| entry.title.as_str())
    }

    /// DIFF ids that a rule waives for this route, in rule order.
    pub fn diffs_for_route(&self, route_id: &str) -> Vec<&str> {
        self.rules_for_route(route_id)
            .into_iter()
            .filter(|rule| rule.grants_waiver() && rule.registry_status == "approved")
            .map(|rule| rule.diff.as_str())
            .collect()
    }

    /// Every rule whose route scope mentions `route_id`.
    pub fn rules_for_route(&self, route_id: &str) -> Vec<&Rule> {
        self.rules
            .iter()
            .filter(|rule| rule.scope_routes.iter().any(|route| route == route_id))
            .collect()
    }

    /// The nine decision branches of `harness_api.decisions`, in order.
    pub fn verdict_for(
        &self,
        diff: Option<&str>,
        route_id: Option<&str>,
        difference: bool,
    ) -> Verdict {
        if !difference {
            return Verdict::Pass;
        }
        let Some(diff) = diff else {
            return Verdict::Fail {
                reason: "unregistered difference".to_string(),
                rule: None,
            };
        };
        let Some(registered) = self.registry.get(diff) else {
            return Verdict::Fail {
                reason: format!("{diff} is not in 09-diff-registry.md"),
                rule: None,
            };
        };
        if registered.status_kind() != StatusKind::Approved {
            return Verdict::Fail {
                reason: format!(
                    "{diff} is {}; a pending DIFF never waives",
                    registered.status
                ),
                rule: None,
            };
        }
        let Some(rule) = self.rule(diff) else {
            return Verdict::Fail {
                reason: format!("{diff} has no rule in diff-rules.yaml"),
                rule: None,
            };
        };
        if rule.enforcement != "waive" {
            return Verdict::Fail {
                reason: format!(
                    "{} does not grant a waiver (enforcement: {})",
                    rule.id, rule.enforcement
                ),
                rule: Some(rule.id.clone()),
            };
        }
        if rule.registry_status != "approved" {
            return Verdict::Fail {
                reason: format!(
                    "{} declares registry_status={}, but the registry says approved",
                    rule.id, rule.registry_status
                ),
                rule: Some(rule.id.clone()),
            };
        }
        if !rule.scope_routes.is_empty() {
            match route_id {
                Some(route) if rule.scope_routes.iter().any(|scoped| scoped == route) => {}
                Some(route) => {
                    return Verdict::Fail {
                        reason: format!(
                            "{} is scoped to {:?}, not to {route}",
                            rule.id, rule.scope_routes
                        ),
                        rule: Some(rule.id.clone()),
                    }
                }
                None => {
                    return Verdict::Fail {
                        reason: format!("{} is route-scoped but no route was given", rule.id),
                        rule: Some(rule.id.clone()),
                    }
                }
            }
        } else if !matches!(
            rule.scope_kind.as_str(),
            "global" | "db" | "process" | "mixed" | "pure-function"
        ) {
            return Verdict::Fail {
                reason: format!(
                    "{} has neither a route scope nor a known scope kind ({})",
                    rule.id, rule.scope_kind
                ),
                rule: Some(rule.id.clone()),
            };
        }
        Verdict::Waived {
            rule: rule.id.clone(),
            diff: diff.to_string(),
            reason: rule.reason.clone(),
        }
    }
}

fn string_field(node: &Value, key: &str) -> Option<String> {
    node.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Parse the DIFF table of `09-diff-registry.md`.
///
/// Mirrors `parse_registry` in the Python validator: only rows that start with
/// `| DIFF-` and have at least 9 cells count, and the `DIFF-0xx` template row is
/// skipped (it is documentation, not a registration).
pub fn parse_registry(text: &str) -> BTreeMap<String, RegistryEntry> {
    let mut entries = BTreeMap::new();
    for line in text.lines() {
        let stripped = line.trim();
        if !stripped.starts_with("| DIFF-") {
            continue;
        }
        let cells: Vec<&str> = stripped
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        if cells.len() < 9 {
            continue;
        }
        let diff = cells[0];
        if !is_diff_id(diff) {
            continue;
        }
        entries.insert(
            diff.to_string(),
            RegistryEntry {
                diff: diff.to_string(),
                title: cells[1].to_string(),
                status: cells[8].to_string(),
            },
        );
    }
    entries
}

/// `DIFF-` followed by exactly three digits.
fn is_diff_id(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("DIFF-") else {
        return false;
    };
    rest.len() == 3 && rest.chars().all(|ch| ch.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Column layout of 09-diff-registry.md: 编号 | 标题 | 来源 | Python 行为 |
    // Rust 行为 | 对外影响 | 对比规则 | 任务卡 | 状态 (index 8).
    const REGISTRY: &str = "\
| 编号 | 标题 | 来源 | Python 行为 | Rust 行为 | 对外影响 | 对比规则 | 任务卡 | 状态 |
|---|---|---|---|---|---|---|---|---|
| DIFF-001 | Range | K-02 | a | b | c | d | E13 | 已批准 |
| DIFF-013 | gzip | K-05 | a | b | c | d | E16 | 待批准 |
| DIFF-0xx | 模板 | - | a | b | c | d | - | 待批准 |
";

    fn ruleset(extra_rule: &str) -> Ruleset {
        let text = format!("diff_rules:\n{extra_rule}db_export:\n  tables: []\n");
        let text = if text.starts_with("diff_rules:\ndb_export:") {
            // An empty `diff_rules:` parses as null, which is not a sequence; keep
            // the document valid for the "no rules at all" tests.
            text.replace("diff_rules:\ndb_export:", "diff_rules: []\ndb_export:")
        } else {
            text
        };
        let document = yaml::parse(&text, "<test>").expect("parse");
        let mut rules = Vec::new();
        let mut by_diff = BTreeMap::new();
        for (index, raw) in document["diff_rules"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
        {
            let rule = Rule {
                id: raw["id"].as_str().unwrap().to_string(),
                diff: raw["diff"].as_str().unwrap().to_string(),
                registry_status: raw["registry_status"].as_str().unwrap().to_string(),
                harness: raw["harness"].as_str().unwrap_or("").to_string(),
                enforcement: raw["enforcement"].as_str().unwrap().to_string(),
                scope_routes: raw["scope"]["routes"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                scope_kind: raw["scope"]["kind"].as_str().unwrap_or("").to_string(),
                reason: raw["reason"].as_str().unwrap_or("").to_string(),
                raw: raw.clone(),
            };
            by_diff.insert(rule.diff.clone(), index);
            rules.push(rule);
        }
        Ruleset {
            document,
            rules,
            by_diff,
            registry: parse_registry(REGISTRY),
        }
    }

    #[test]
    fn parses_registry_rows_and_skips_the_template() {
        let registry = parse_registry(REGISTRY);
        assert_eq!(registry.len(), 2, "{registry:?}");
        assert_eq!(registry["DIFF-001"].status_kind(), StatusKind::Approved);
        assert_eq!(registry["DIFF-013"].status_kind(), StatusKind::Pending);
    }

    #[test]
    fn no_difference_is_a_pass() {
        let ruleset = ruleset("");
        assert_eq!(
            ruleset.verdict_for(Some("DIFF-001"), Some("x"), false),
            Verdict::Pass
        );
    }

    #[test]
    fn unregistered_difference_fails() {
        let ruleset = ruleset("");
        let verdict = ruleset.verdict_for(None, Some("x"), true);
        assert!(verdict.is_failure(), "{verdict:?}");
        assert_eq!(verdict.as_str(), "fail");
    }

    #[test]
    fn approved_diff_with_waiver_is_waived_only_inside_its_route_scope() {
        let ruleset = ruleset(
            "  - id: R-001\n    diff: DIFF-001\n    registry_status: approved\n    harness: applicable\n    enforcement: waive\n    scope: {kind: route, routes: [playback.stream]}\n    compare: {mode: right-authoritative}\n    reason: range\n",
        );
        assert_eq!(
            ruleset
                .verdict_for(Some("DIFF-001"), Some("playback.stream"), true)
                .as_str(),
            "waived"
        );
        let outside = ruleset.verdict_for(Some("DIFF-001"), Some("catalog.movies"), true);
        assert!(outside.is_failure(), "{outside:?}");
    }

    #[test]
    fn pending_diff_never_waives() {
        let ruleset = ruleset(
            "  - id: R-013\n    diff: DIFF-013\n    registry_status: pending\n    harness: pending\n    enforcement: refuse-pass\n    scope: {kind: global, surface: http-json}\n    reason: gzip\n",
        );
        let verdict = ruleset.verdict_for(Some("DIFF-013"), Some("catalog.movies"), true);
        assert!(verdict.is_failure(), "{verdict:?}");
        assert!(
            format!("{verdict:?}").contains("pending DIFF"),
            "{verdict:?}"
        );
    }

    #[test]
    fn do_not_waive_rules_fail_even_when_approved() {
        let ruleset = ruleset(
            "  - id: R-015\n    diff: DIFF-001\n    registry_status: approved\n    harness: applicable\n    enforcement: do-not-waive\n    scope: {kind: route, routes: [host.version]}\n    reason: identical\n",
        );
        let verdict = ruleset.verdict_for(Some("DIFF-001"), Some("host.version"), true);
        assert!(verdict.is_failure(), "{verdict:?}");
        assert!(
            format!("{verdict:?}").contains("does not grant a waiver"),
            "{verdict:?}"
        );
    }

    #[test]
    fn a_rule_whose_declared_status_drifted_fails() {
        let ruleset = ruleset(
            "  - id: R-001\n    diff: DIFF-001\n    registry_status: pending\n    harness: applicable\n    enforcement: waive\n    scope: {kind: route, routes: [playback.stream]}\n    reason: drift\n",
        );
        let verdict = ruleset.verdict_for(Some("DIFF-001"), Some("playback.stream"), true);
        assert!(verdict.is_failure(), "{verdict:?}");
        assert!(
            format!("{verdict:?}").contains("registry_status"),
            "{verdict:?}"
        );
    }

    #[test]
    fn unknown_diff_id_fails() {
        let ruleset = ruleset("");
        let verdict = ruleset.verdict_for(Some("DIFF-999"), Some("x"), true);
        assert!(verdict.is_failure(), "{verdict:?}");
        assert!(
            format!("{verdict:?}").contains("not in 09-diff-registry.md"),
            "{verdict:?}"
        );
    }
}
