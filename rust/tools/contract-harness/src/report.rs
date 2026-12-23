//! The report: JSON for CI and HTML for people.
//!
//! `report` in `contracts/diff-rules.yaml` fixes the contract:
//!
//! * `run`: started_at, finished_at, baseline_commit, left/right base_url, corpus,
//!   rules_sha256
//! * `summary`: requests, passed, failed, waived, unregistered, rules_applied
//! * `entries`: request, left, right, normalized, differences, matched_rules,
//!   verdict (enum pass / waived / fail)
//! * `gate.unregistered_differences_must_be_zero` and
//!   `waived_differences_listed_separately`, both reproduced in the HTML.
//!
//! The HTML is written by hand rather than with a template engine: it is one
//! document with a handful of tables, and a template engine would be a dependency
//! whose escaping rules the security reviewer then has to audit. Every dynamic
//! value goes through [`escape`].

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::{json, Value};

use crate::compare::Difference;
use crate::dbexport::TableSummary;
use crate::normalize::{Body, NormalizationRecord, Observed};

/// One replayed case.
pub struct CaseResult {
    pub seq: u64,
    pub case_id: String,
    pub route_id: String,
    pub class: String,
    pub method: String,
    pub path: String,
    pub verdict: &'static str,
    pub left_status: Option<u16>,
    pub right_status: Option<u16>,
    pub differences: Vec<Difference>,
    pub normalized: Vec<NormalizationRecord>,
    pub matched_rules: Vec<String>,
    pub diff_ids: Vec<String>,
    /// Titles of the DIFFs the corpus declared for this case, so a waived entry
    /// reads as "DIFF-048 · 空字体名 500 -> 404" instead of only a number.
    pub diff_titles: Vec<String>,
    pub reason: String,
    pub left_body_kind: String,
    pub right_body_kind: String,
    pub left_excerpt: String,
    pub right_excerpt: String,
}

pub struct RunMeta {
    pub started_at: String,
    pub finished_at: String,
    pub left_base_url: String,
    pub right_base_url: String,
    pub corpus: String,
    pub rules_path: String,
    pub rules_sha256: String,
    pub rules_entries: usize,
    pub baseline_commit: String,
    pub left_db: String,
    pub right_db: String,
    pub normalizations_rules: usize,
    pub normalizations_corpus: usize,
    /// Rows compared across every database snapshot pair.
    pub db_rows: u64,
    /// Cell comparisons: rows times columns, summed over snapshots.
    pub db_columns: u64,
    /// How many state-changing boundaries were sampled.
    pub db_snapshots: usize,
}

pub struct Report {
    pub meta: RunMeta,
    pub cases: Vec<CaseResult>,
    pub tables: Vec<TableSummary>,
    pub db_differences: Vec<crate::dbexport::TableDifference>,
    pub db_skipped: Vec<String>,
    pub db_uncovered: Vec<String>,
    /// Rows compared across every snapshot (a row that existed for ten requests
    /// counts once per snapshot it appeared in). See `RunMeta` for the peak.
    pub db_rows: u64,
    pub db_columns: u64,
    /// How many state-changing boundaries were sampled.
    pub db_snapshots: usize,
    /// Harness-level notes (mock server injectors, bootstrap actions).
    pub notes: Vec<String>,
}

impl Report {
    pub fn passed(&self) -> usize {
        self.cases
            .iter()
            .filter(|case| case.verdict == "pass")
            .count()
    }

    pub fn waived(&self) -> usize {
        self.cases
            .iter()
            .filter(|case| case.verdict == "waived")
            .count()
    }

    pub fn failed(&self) -> usize {
        self.cases
            .iter()
            .filter(|case| case.verdict == "fail")
            .count()
    }

    /// A failed case with no matched rule is an *unregistered* difference. The
    /// gate is zero (`report.gate.unregistered_differences_must_be_zero`).
    pub fn unregistered(&self) -> usize {
        self.cases
            .iter()
            .filter(|case| case.verdict == "fail" && case.matched_rules.is_empty())
            .count()
    }

    pub fn rules_applied(&self) -> usize {
        let mut rules: std::collections::BTreeSet<&String> = std::collections::BTreeSet::new();
        for case in &self.cases {
            for rule in &case.matched_rules {
                rules.insert(rule);
            }
        }
        rules.len()
    }

    pub fn ok(&self) -> bool {
        self.failed() == 0 && self.db_differences.is_empty() && self.unregistered() == 0
    }

    pub fn to_json(&self) -> Value {
        let entries: Vec<Value> = self
            .cases
            .iter()
            .map(|case| {
                json!({
                    "seq": case.seq,
                    "case_id": case.case_id,
                    "route_id": case.route_id,
                    "class": case.class,
                    "request": {"method": case.method, "path": case.path},
                    "left": {"status": case.left_status, "body": case.left_body_kind, "excerpt": case.left_excerpt},
                    "right": {"status": case.right_status, "body": case.right_body_kind, "excerpt": case.right_excerpt},
                    "normalized": case.normalized.iter().map(|record| json!({
                        "layer": record.layer.as_str(),
                        "kind": record.kind,
                        "path": record.path,
                        "side": record.side,
                    })).collect::<Vec<_>>(),
                    "differences": case.differences.iter().map(|difference| json!({
                        "kind": difference.kind.as_str(),
                        "path": difference.path,
                        "left": difference.left,
                        "right": difference.right,
                    })).collect::<Vec<_>>(),
                    "matched_rules": case.matched_rules,
                    "diff_ids": case.diff_ids,
                    "diff_titles": case.diff_titles,
                    "verdict": case.verdict,
                    "reason": case.reason,
                })
            })
            .collect();

        let tables: Vec<Value> = self
            .tables
            .iter()
            .map(|table| {
                json!({
                    "table": table.table,
                    "align": table.align,
                    "left_rows": table.left_rows,
                    "right_rows": table.right_rows,
                    "left_orphans": table.left_orphans,
                    "right_orphans": table.right_orphans,
                    "columns": table.columns,
                })
            })
            .collect();

        let db_differences: Vec<Value> = self
            .db_differences
            .iter()
            .map(|difference| {
                json!({
                    "table": difference.table,
                    "kind": difference.kind,
                    "key": difference.key,
                    "column": difference.column,
                    "left": difference.left,
                    "right": difference.right,
                })
            })
            .collect();

        // Count the normalizations by layer: this is the number a reviewer needs in
        // order to judge what "zero differences" actually rests on.
        let mut normalization_counts: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        for case in &self.cases {
            for record in &case.normalized {
                let entry = normalization_counts
                    .entry(record.layer.as_str().to_string())
                    .or_default()
                    .entry(record.kind.clone())
                    .or_default();
                *entry += 1;
            }
        }

        json!({
            "schema": 1,
            "run": {
                "started_at": self.meta.started_at,
                "finished_at": self.meta.finished_at,
                "baseline_commit": self.meta.baseline_commit,
                "left_base_url": self.meta.left_base_url,
                "right_base_url": self.meta.right_base_url,
                "corpus": self.meta.corpus,
                "rules": self.meta.rules_path,
                "rules_sha256": self.meta.rules_sha256,
                "rules_entries": self.meta.rules_entries,
                "left_db": self.meta.left_db,
                "right_db": self.meta.right_db,
            },
            "summary": {
                "requests": self.cases.len(),
                "passed": self.passed(),
                "failed": self.failed(),
                "waived": self.waived(),
                "unregistered": self.unregistered(),
                "rules_applied": self.rules_applied(),
                "ok": self.ok(),
            },
            "normalization": {
                "rules_layer_applications": self.meta.normalizations_rules,
                "corpus_layer_applications": self.meta.normalizations_corpus,
                "by_layer_and_kind": normalization_counts,
            },
            "database": {
                "rows_compared": self.db_rows,
                "columns_compared": self.db_columns,
                "snapshots": self.db_snapshots,
                "tables": tables,
                "differences": db_differences,
                "skipped_tables": self.db_skipped,
                "uncovered_tables": self.db_uncovered,
            },
            "entries": entries,
            "notes": self.notes,
        })
    }

    pub fn to_html(&self) -> String {
        let mut out = String::new();
        let ok_text = if self.ok() { "通过" } else { "失败" };
        let ok_class = if self.ok() { "ok" } else { "bad" };
        let _ = write!(
            out,
            "<!doctype html>\n<html lang=\"zh-CN\"><head><meta charset=\"utf-8\">\
             <title>contract-harness · {ok_text}</title>\n<style>{style}</style></head><body>\n",
            style = STYLE
        );
        let _ = writeln!(
            out,
            "<h1>contract-harness 报告 <span class=\"badge {ok_class}\">{ok_text}</span></h1>"
        );
        let _ = writeln!(
            out,
            "<table class=\"meta\">\
             <tr><th>开始</th><td>{}</td><th>结束</th><td>{}</td></tr>\
             <tr><th>左（基线）</th><td>{}</td><th>右（候选）</th><td>{}</td></tr>\
             <tr><th>语料</th><td colspan=\"3\">{}</td></tr>\
             <tr><th>规则</th><td colspan=\"3\">{}（sha256 <code>{}</code>，{} 条）</td></tr>\
             <tr><th>基线 commit</th><td colspan=\"3\"><code>{}</code></td></tr>\
             <tr><th>左数据库</th><td>{}</td><th>右数据库</th><td>{}</td></tr>\
             </table>",
            escape(&self.meta.started_at),
            escape(&self.meta.finished_at),
            escape(&self.meta.left_base_url),
            escape(&self.meta.right_base_url),
            escape(&self.meta.corpus),
            escape(&self.meta.rules_path),
            escape(&self.meta.rules_sha256),
            self.meta.rules_entries,
            escape(&self.meta.baseline_commit),
            escape(&self.meta.left_db),
            escape(&self.meta.right_db),
        );

        // ---- summary ------------------------------------------------------- //
        let _ = writeln!(
            out,
            "<h2>汇总</h2><table class=\"summary\"><tr>\
             <th>请求</th><th>通过（零差异）</th><th>放行（已批准 DIFF）</th><th>失败</th>\
             <th>未登记差异</th><th>命中规则</th></tr><tr>\
             <td>{}</td><td class=\"ok\">{}</td><td class=\"warn\">{}</td><td class=\"{}\">{}</td>\
             <td class=\"{}\">{}</td><td>{}</td></tr></table>",
            self.cases.len(),
            self.passed(),
            self.waived(),
            if self.failed() == 0 { "ok" } else { "bad" },
            self.failed(),
            if self.unregistered() == 0 {
                "ok"
            } else {
                "bad"
            },
            self.unregistered(),
            self.rules_applied(),
        );

        // ---- normalization accounting -------------------------------------- //
        let _ = writeln!(
            out,
            "<h2>归一化放行 vs 真正字节相同</h2>\
             <p>「零差异」分两种：两侧原始字节完全一致，或差异被归一化/已批准 DIFF 解释了。\
             下表按来源分层统计，规则层来自 <code>contracts/diff-rules.yaml</code>，\
             语料层来自 A6 每条记录的 <code>volatile</code> / <code>environment_dependent</code> 声明。</p>"
        );
        let mut by_layer: BTreeMap<&str, BTreeMap<&str, usize>> = BTreeMap::new();
        for case in &self.cases {
            for record in &case.normalized {
                *by_layer
                    .entry(record.layer.as_str())
                    .or_default()
                    .entry(record.kind.as_str())
                    .or_default() += 1;
            }
        }
        let _ = writeln!(
            out,
            "<table class=\"summary\"><tr><th>层</th><th>种类</th><th>触发次数</th></tr>"
        );
        for (layer, kinds) in &by_layer {
            for (kind, count) in kinds {
                let _ = writeln!(
                    out,
                    "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
                    escape(layer),
                    escape(kind),
                    count
                );
            }
        }
        let _ = writeln!(
            out,
            "<tr><th>合计</th><th>规则层 {} / 语料层 {}</th><th>{}</th></tr></table>",
            self.meta.normalizations_rules,
            self.meta.normalizations_corpus,
            self.meta.normalizations_rules + self.meta.normalizations_corpus
        );
        let untouched = self
            .cases
            .iter()
            .filter(|case| case.normalized.is_empty())
            .count();
        let _ = writeln!(
            out,
            "<p>没有任何归一化参与、逐字节相同的用例：<b>{untouched}</b> / {}。</p>",
            self.cases.len()
        );

        // ---- differences --------------------------------------------------- //
        let failed: Vec<&CaseResult> = self
            .cases
            .iter()
            .filter(|case| case.verdict == "fail")
            .collect();
        if !failed.is_empty() {
            let _ = writeln!(out, "<h2>失败用例（{}）</h2>", failed.len());
            for case in failed {
                let _ = write!(
                    out,
                    "<section class=\"case fail\"><h3>[{}] {} <code>{}</code></h3>\
                     <table class=\"case\"><tr><th>路由</th><td>{}</td><th>类别</th><td>{}</td></tr>\
                     <tr><th>请求</th><td colspan=\"3\"><code>{} {}</code></td></tr>\
                     <tr><th>左状态</th><td>{}</td><th>右状态</th><td>{}</td></tr>\
                     <tr><th>判定</th><td colspan=\"3\">{}</td></tr></table>",
                    case.seq,
                    escape(&case.case_id),
                    escape(case.verdict),
                    escape(&case.route_id),
                    escape(&case.class),
                    escape(&case.method),
                    escape(&case.path),
                    describe_status(case.left_status),
                    describe_status(case.right_status),
                    escape(&case.reason),
                );
                let _ = write!(
                    out,
                    "<h4>差异（{}）</h4><table class=\"diff\"><tr><th>类型</th><th>路径</th><th>左</th><th>右</th></tr>",
                    case.differences.len()
                );
                for difference in &case.differences {
                    let _ = write!(
                        out,
                        "<tr><td>{}</td><td><code>{}</code></td><td class=\"left\">{}</td><td class=\"right\">{}</td></tr>",
                        escape(difference.kind.as_str()),
                        escape(&difference.path),
                        escape(&difference.left),
                        escape(&difference.right)
                    );
                }
                let _ = write!(out, "</table>");
                if !case.matched_rules.is_empty() || !case.diff_ids.is_empty() {
                    let _ = write!(
                        out,
                        "<p>命中规则：{}；DIFF：{}</p>",
                        escape(&case.matched_rules.join(", ")),
                        escape(&case.diff_ids.join(", "))
                    );
                }
                let _ = writeln!(
                    out,
                    "<details><summary>左右响应对照</summary>\
                     <table class=\"compare\"><tr><th>左</th><th>右</th></tr>\
                     <tr><td><pre>{}</pre></td><td><pre>{}</pre></td></tr></table></details></section>",
                    escape(&case.left_excerpt),
                    escape(&case.right_excerpt)
                );
            }
        }

        // ---- waived, listed separately ------------------------------------- //
        let waived: Vec<&CaseResult> = self
            .cases
            .iter()
            .filter(|case| case.verdict == "waived")
            .collect();
        if !waived.is_empty() {
            let _ = writeln!(
                out,
                "<h2>已放行（{}）</h2>\
                 <p>这些差异由 <code>09-diff-registry.md</code> 中<b>已批准</b>的 DIFF 解释，\
                 并且规则声明的 <code>require</code> 在右侧成立。放行不等于忽略：逐条列在这里。</p>\
                 <table class=\"diff\"><tr><th>#</th><th>用例</th><th>路由</th><th>DIFF / 规则</th>\
                 <th>DIFF 标题</th><th>左</th><th>右</th><th>说明</th></tr>",
                waived.len()
            );
            for case in waived {
                let _ = writeln!(
                    out,
                    "<tr><td>{}</td><td><code>{}</code></td><td>{}</td><td>{} / {}</td>\
                     <td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                    case.seq,
                    escape(&case.case_id),
                    escape(&case.route_id),
                    escape(&case.diff_ids.join(", ")),
                    escape(&case.matched_rules.join(", ")),
                    escape(&case.diff_titles.join(" / ")),
                    describe_status(case.left_status),
                    describe_status(case.right_status),
                    escape(&case.reason)
                );
            }
            let _ = writeln!(out, "</table>");
        }

        // ---- database ------------------------------------------------------ //
        let _ = writeln!(
            out,
            "<h2>数据库导出比较</h2><p>比较了 {} 张表、{} 行、{} 列。\
             按自然键对齐（<code>movies</code> 用 <code>path</code>，<code>user_data</code> 用 \
             <code>(user_id, item_path)</code>），不按 <code>id</code>。</p>",
            self.tables.len(),
            self.db_rows,
            self.db_columns
        );
        let _ = writeln!(
            out,
            "<table class=\"summary\"><tr><th>表</th><th>对齐键</th><th>左行</th><th>右行</th>\
             <th>左孤儿</th><th>右孤儿</th><th>列数</th></tr>"
        );
        for table in &self.tables {
            let _ = writeln!(
                out,
                "<tr><td>{}</td><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                escape(&table.table),
                escape(&table.align),
                table.left_rows,
                table.right_rows,
                table.left_orphans,
                table.right_orphans,
                table.columns
            );
        }
        let _ = writeln!(out, "</table>");
        if !self.db_differences.is_empty() {
            let _ = writeln!(
                out,
                "<h3 class=\"bad\">数据库差异（{}）</h3>\
                 <table class=\"diff\"><tr><th>表</th><th>类型</th><th>行</th><th>列</th><th>左</th><th>右</th></tr>",
                self.db_differences.len()
            );
            for difference in &self.db_differences {
                let _ = writeln!(
                    out,
                    "<tr><td>{}</td><td>{}</td><td><code>{}</code></td><td>{}</td>\
                     <td class=\"left\">{}</td><td class=\"right\">{}</td></tr>",
                    escape(&difference.table),
                    escape(&difference.kind),
                    escape(&difference.key),
                    escape(&difference.column),
                    escape(&difference.left),
                    escape(&difference.right)
                );
            }
            let _ = writeln!(out, "</table>");
        } else {
            let _ = writeln!(out, "<p class=\"ok\">数据库导出零差异。</p>");
        }
        if !self.db_skipped.is_empty() || !self.db_uncovered.is_empty() {
            let _ = writeln!(
                out,
                "<p class=\"warn\">未比较的表：{}（两侧都不存在）。未被规则覆盖但两侧都存在的表：{}。</p>",
                escape(&self.db_skipped.join(", ")),
                escape(&self.db_uncovered.join(", "))
            );
        }

        if !self.notes.is_empty() {
            let _ = writeln!(out, "<h2>运行说明</h2><ul>");
            for note in &self.notes {
                let _ = writeln!(out, "<li>{}</li>", escape(note));
            }
            let _ = writeln!(out, "</ul>");
        }

        out.push_str("</body></html>\n");
        out
    }
}

fn describe_status(status: Option<u16>) -> String {
    match status {
        Some(code) => code.to_string(),
        None => "<span class=\"bad\">无响应</span>".to_string(),
    }
}

/// HTML-escape a string. Every dynamic value in the report goes through this.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// A short, escaped excerpt of a response body for the HTML report. Binary bodies
/// have no text, so only the digest is shown (red line 12: no binary in the repo,
/// and no binary in the report either).
pub fn excerpt(observed: &Observed) -> String {
    match &observed.body {
        Body::Json(value) => {
            let text =
                serde_json::to_string(&crate::normalize::canonical(value)).unwrap_or_default();
            truncate(&text, 4000)
        }
        Body::Text(text) => truncate(text, 4000),
        Body::Digest { sha256, length } => {
            format!("<binary {length} bytes sha256={sha256}>")
        }
        Body::Transport => "<no response: transport error>".to_string(),
    }
}

pub fn body_kind(observed: &Observed) -> String {
    match &observed.body {
        Body::Json(_) => "json".to_string(),
        Body::Text(_) => "text".to_string(),
        Body::Digest { .. } => "bytes".to_string(),
        Body::Transport => "transport-error".to_string(),
    }
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}…(截断，共 {} 字符)", text.chars().count())
}

const STYLE: &str = "\
:root { color-scheme: light dark; }
body { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', 'PingFang SC', sans-serif;\
 margin: 2rem auto; max-width: 1200px; padding: 0 1rem; line-height: 1.5; }
h1 { font-size: 1.6rem; } h2 { margin-top: 2rem; border-bottom: 1px solid #8884; padding-bottom: .3rem; }
h3 { font-size: 1rem; margin: .2rem 0 .6rem; } h4 { margin: 1rem 0 .4rem; font-size: .9rem; }
table { border-collapse: collapse; width: 100%; margin: .6rem 0 1rem; font-size: .85rem; }
th, td { border: 1px solid #8883; padding: .35rem .5rem; vertical-align: top; text-align: left; }
th { background: #8881; font-weight: 600; white-space: nowrap; }
code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: .85em; }
pre { margin: 0; white-space: pre-wrap; word-break: break-all; max-height: 22rem; overflow: auto;\
 font-size: .78rem; }
table.meta td, table.meta th { border: none; }
table.meta { width: auto; }
.badge { font-size: .8rem; padding: .15rem .5rem; border-radius: .5rem; vertical-align: middle; }
.ok { color: #0a7a3d; } .warn { color: #9a6a00; } .bad { color: #b3261e; }
.badge.ok { background: #0a7a3d22; } .badge.bad { background: #b3261e22; }
section.case { border-left: 3px solid #b3261e; padding-left: .8rem; margin: 1.4rem 0; }
td.left { background: #b3261e0a; } td.right { background: #0a7a3d0a; }
details { margin: .4rem 0 0; } summary { cursor: pointer; font-size: .85rem; }
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::DifferenceKind;

    fn minimal_report(verdict: &'static str) -> Report {
        let case = CaseResult {
            seq: 1,
            case_id: "catalog.detail.normal".into(),
            route_id: "catalog.detail".into(),
            class: "normal".into(),
            method: "GET".into(),
            path: "/api/detail/1".into(),
            verdict,
            left_status: Some(200),
            right_status: Some(404),
            differences: vec![Difference {
                kind: DifferenceKind::Status,
                path: "response.status".into(),
                left: "200".into(),
                right: "404".into(),
            }],
            normalized: Vec::new(),
            matched_rules: Vec::new(),
            diff_ids: Vec::new(),
            diff_titles: Vec::new(),
            reason: "status mismatch".into(),
            left_body_kind: "json".into(),
            right_body_kind: "json".into(),
            left_excerpt: "{}".into(),
            right_excerpt: "{\"detail\":\"Not Found\"}".into(),
        };
        Report {
            meta: RunMeta {
                started_at: "2026-10-21T00:00:00Z".into(),
                finished_at: "2026-10-21T00:00:10Z".into(),
                left_base_url: "http://127.0.0.1:27581".into(),
                right_base_url: "http://127.0.0.1:27582".into(),
                corpus: "fixtures/http-corpus/".into(),
                rules_path: "contracts/diff-rules.yaml".into(),
                rules_sha256: "deadbeef".into(),
                rules_entries: 50,
                baseline_commit: "7975fff".into(),
                left_db: "/tmp/a/browser.db".into(),
                right_db: "/tmp/b/browser.db".into(),
                normalizations_rules: 3,
                normalizations_corpus: 1,
                db_rows: 0,
                db_columns: 0,
                db_snapshots: 0,
            },
            cases: vec![case],
            tables: vec![TableSummary {
                table: "movies".into(),
                align: "path".into(),
                left_rows: 24,
                right_rows: 24,
                left_orphans: 0,
                right_orphans: 0,
                columns: 30,
            }],
            db_differences: Vec::new(),
            db_skipped: vec!["config".into()],
            db_uncovered: Vec::new(),
            db_rows: 24,
            db_columns: 30,
            db_snapshots: 0,
            notes: vec!["note".into()],
        }
    }

    #[test]
    fn json_report_has_the_fields_the_rules_contract_names() {
        let report = minimal_report("fail");
        let json = report.to_json();
        for field in [
            "started_at",
            "finished_at",
            "baseline_commit",
            "left_base_url",
            "right_base_url",
            "corpus",
            "rules_sha256",
        ] {
            assert!(json["run"].get(field).is_some(), "run.{field} missing");
        }
        for field in [
            "requests",
            "passed",
            "failed",
            "waived",
            "unregistered",
            "rules_applied",
        ] {
            assert!(
                json["summary"].get(field).is_some(),
                "summary.{field} missing"
            );
        }
        let entry = &json["entries"][0];
        for field in [
            "request",
            "left",
            "right",
            "normalized",
            "differences",
            "matched_rules",
            "verdict",
        ] {
            assert!(entry.get(field).is_some(), "entries[].{field} missing");
        }
        assert_eq!(entry["verdict"], "fail");
        assert_eq!(json["summary"]["failed"], 1);
        assert_eq!(json["summary"]["ok"], false);
    }

    #[test]
    fn the_gate_is_failed_by_an_unregistered_difference() {
        let report = minimal_report("fail");
        assert_eq!(report.unregistered(), 1);
        assert!(!report.ok());
    }

    #[test]
    fn a_waived_case_is_not_a_failure() {
        let mut report = minimal_report("waived");
        report.cases[0].matched_rules = vec!["R-048".into()];
        assert_eq!(report.waived(), 1);
        assert_eq!(report.failed(), 0);
        assert_eq!(report.unregistered(), 0);
        assert!(report.ok(), "a waived difference must not fail the gate");
    }

    #[test]
    fn database_differences_fail_the_gate_even_when_every_http_case_passed() {
        let mut report = minimal_report("pass");
        report.cases[0].differences.clear();
        report
            .db_differences
            .push(crate::dbexport::TableDifference {
                table: "movies".into(),
                kind: "value".into(),
                key: "a/x.mkv".into(),
                column: "title".into(),
                left: "X".into(),
                right: "Y".into(),
            });
        assert!(!report.ok());
    }

    #[test]
    fn html_escapes_every_dynamic_value() {
        let mut report = minimal_report("fail");
        report.cases[0].reason = "<script>alert(1)</script>".into();
        report.cases[0].left_excerpt = "<img src=x onerror=alert(1)>".into();
        let html = report.to_html();
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "reason was not escaped"
        );
        assert!(!html.contains("<img src=x"), "excerpt was not escaped");
        assert!(
            html.contains("&lt;script&gt;"),
            "expected escaped script tag"
        );
    }

    #[test]
    fn html_lists_waived_cases_separately_from_failures() {
        let mut report = minimal_report("waived");
        report.cases[0].matched_rules = vec!["R-048".into()];
        report.cases[0].diff_ids = vec!["DIFF-048".into()];
        let html = report.to_html();
        assert!(html.contains("已放行"), "waived section missing");
        assert!(
            !html.contains("失败用例"),
            "no failure section should appear"
        );
    }

    #[test]
    fn html_reports_the_normalization_split() {
        let mut report = minimal_report("pass");
        report.cases[0].differences.clear();
        report.cases[0].normalized = vec![NormalizationRecord {
            layer: crate::normalize::Layer::Rules,
            kind: "timestamp".into(),
            path: "$.updated_at".into(),
            side: "both".into(),
            rule: None,
        }];
        let html = report.to_html();
        assert!(html.contains("归一化放行 vs 真正字节相同"), "{html}");
        assert!(html.contains("timestamp"), "{html}");
    }

    #[test]
    fn escape_covers_the_five_html_metacharacters() {
        assert_eq!(escape("<&>\"'"), "&lt;&amp;&gt;&quot;&#39;");
    }
}
