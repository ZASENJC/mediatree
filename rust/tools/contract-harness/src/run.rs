//! The run: replay, normalize, compare, waive, report.
//!
//! 08-verification.md section 2 fixes the order and the pairing:
//!
//! ```
//! contract-harness run \
//!   --left  http://127.0.0.1:27581 \
//!   --right http://127.0.0.1:27582 \
//!   --corpus fixtures/http-corpus/ \
//!   --rules contracts/diff-rules.yaml \
//!   --db-left data-a/browser.db --db-right data-b/browser.db \
//!   --report out/harness/
//! ```
//!
//! The two sides are replayed **case by case, in `seq` order**: the corpus contains
//! write requests, so a case's observable behaviour depends on every earlier write.
//! Sending left-then-right for each case means both servers see the same request
//! sequence, which is what makes the comparison meaningful (the alternative —
//! all-left then all-right — would still work here, but interleaving keeps a
//! failure attributable to one case).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::compare::{compare, headers_from_pairs};
use crate::corpus::Corpus;
use crate::dbexport::{self, compare_databases, DatabaseReport};
use crate::http::Client;
use crate::normalize::{Body, NormalizationRules, Normalizer, Observed};
use crate::report::{body_kind, excerpt, CaseResult, Report, RunMeta};
use crate::rules::Ruleset;
use crate::timeutil::format_iso_datetime;
use crate::waive::{judge, WaiveContext};

/// A database mutation hook: given the right-hand database path, return a note
/// describing what it changed.
pub type DatabaseHook = fn(&Path) -> Result<String, String>;

pub struct RunOptions {
    pub left: String,
    pub right: String,
    pub corpus: PathBuf,
    pub rules: PathBuf,
    pub registry: PathBuf,
    pub db_left: PathBuf,
    pub db_right: PathBuf,
    pub report_dir: PathBuf,
    pub left_data_dir: PathBuf,
    pub right_data_dir: PathBuf,
    pub baseline_commit: String,
    pub verbose: bool,
    /// Both sides are the Python version.
    pub same_program: bool,
    /// Extra hardware notes to put in the report (mock injectors, bootstrap).
    pub notes: Vec<String>,
    /// Optional database mutation, used by `selftest` to prove the database stage is
    /// not a no-op. `None` in a normal run.
    ///
    /// Run **after** `after_seq` rather than at the end of the corpus, because the
    /// row to mutate may be deleted by a later case
    /// (`metadata.scraper_plugins.delete.normal` removes `corpus_probe`), and a hook
    /// that finds no row would silently pass.
    ///
    /// A plain function pointer (not a closure) so the hook cannot smuggle mutable
    /// state into the run.
    pub after_replay: Option<DatabaseHook>,
    /// Take the database snapshot / run the hook after this `seq`. `None` runs it at
    /// the very end.
    pub after_seq: Option<u64>,
}

/// What actually happened for one case, before and after normalization.
struct CaseObservation {
    left: Observed,
    right: Observed,
    left_raw: RawResponse,
    right_raw: RawResponse,
}

#[derive(Debug, Clone)]
struct RawResponse {
    status: Option<u16>,
    content_type: String,
    elapsed_ms: f64,
    /// sha256 of the body bytes, so "byte-identical" can be reported honestly
    /// (structural JSON equality is *not* byte equality: key order and whitespace
    /// are ignored by the comparison stage).
    sha256: String,
    length: usize,
}

pub fn run(options: &RunOptions) -> Result<Report, String> {
    let started_at = format_iso_datetime(now_epoch());
    let rules = Ruleset::load(&options.rules, &options.registry)?;
    let rules_sha256 = crate::bootstrap::sha256_file(&options.rules)?;
    let normalization_rules = NormalizationRules::from_ruleset(&rules, now_epoch())?;
    let corpus = Corpus::load(&options.corpus)?;

    // Resolve both data directories: `/api/restore` compares `Path.resolve()`
    // results, so a side started with `/tmp/...` must be addressed as
    // `/private/tmp/...` or its own backup file looks like it lives outside its own
    // data directory. See `bootstrap::Bootstrap::resolved_data_dir`.
    let left_data_dir = crate::bootstrap::Bootstrap::resolved_data_dir(&options.left_data_dir)?;
    let right_data_dir = crate::bootstrap::Bootstrap::resolved_data_dir(&options.right_data_dir)?;
    for (label, dir) in [
        ("left data dir", &left_data_dir),
        ("right data dir", &right_data_dir),
    ] {
        if !dir.is_dir() {
            return Err(format!("{label} does not exist: {}", dir.display()));
        }
    }

    let left_client = Client::new(
        &options.left,
        &left_data_dir.to_string_lossy(),
        &options.corpus,
    );
    let right_client = Client::new(
        &options.right,
        &right_data_dir.to_string_lossy(),
        &options.corpus,
    );
    let normalizer = Normalizer {
        rules: &normalization_rules,
        self_origins: [options.left.clone(), options.right.clone()],
    };

    let mut cases = Vec::with_capacity(corpus.cases.len());
    let mut rules_applied = 0usize;
    let mut rules_normalizations = 0usize;
    let mut corpus_normalizations = 0usize;
    let mut identical_cases = 0usize;
    let mut notes = options.notes.clone();
    // Baseline drift: the left side *is* the frozen Python that recorded the
    // corpus, so its status codes and content types must still match the
    // recording. A mismatch means the fixtures, the data directory or the
    // credentials changed underneath the corpus, and every later comparison would
    // silently rest on a different world. Bodies are not compared here: A6's
    // volatile declarations exist precisely because a replay reproduces them only
    // after normalization, which happens later in this loop.
    let mut drift: Vec<String> = Vec::new();
    let mut slowest_case = (0u64, String::new(), 0.0f64);
    // Database snapshots, taken after every state-changing case. See
    // `dbexport::snapshot_database` for why a single end-of-run comparison is not
    // enough: the corpus itself empties the tables it started with.
    let snapshot_dir = options.report_dir.join("snapshots");
    let mut snapshots: Vec<(String, dbexport::Snapshot, dbexport::Snapshot)> = Vec::new();
    // Each side runs on its own data directory (it must: they need separate copies
    // of `browser.db`), so any column that records an absolute path under that
    // directory differs for a reason that is a parameter of the run, not a
    // behaviour of the implementation. Substituted per side, like `self_origins`.
    let db_prefixes = dbexport::SidePrefixes::new(
        &left_data_dir.to_string_lossy(),
        &right_data_dir.to_string_lossy(),
    );

    let compare_snapshots = |left: &Path, right: &Path| {
        compare_databases(
            &rules,
            left,
            right,
            normalization_rules.window,
            &normalization_rules.identifier_patterns,
            &db_prefixes,
        )
    };
    // Differences already present at the previous write boundary.
    let mut known: BTreeSet<String> = BTreeSet::new();
    let mut late_writes: Vec<String> = Vec::new();

    for case in &corpus.cases {
        if case.route_id.starts_with("backup.restore") {
            dbexport::empty_wal(&options.db_left)?;
            if options.same_program {
                dbexport::empty_wal(&options.db_right)?;
            }
        }
        let observation = observe(
            case,
            &left_client,
            &right_client,
            &left_data_dir,
            &right_data_dir,
        )?;
        let mut left = observation.left.clone();
        let mut right = observation.right.clone();
        let normalized = normalizer.normalize(case, &mut left, &mut right);
        for record in &normalized {
            match record.layer {
                crate::normalize::Layer::Rules => rules_normalizations += 1,
                crate::normalize::Layer::Corpus => corpus_normalizations += 1,
            }
        }
        if observation.left_raw.status != case.response.status {
            drift.push(format!(
                "[{}] {} 左状态 {} 与录制值 {:?} 不同",
                case.seq,
                case.case_id,
                describe_status(observation.left_raw.status),
                case.response.status
            ));
        } else if let Some(body) = case.response.body.as_ref() {
            if !observation.left_raw.content_type.is_empty()
                && !body.content_type.is_empty()
                && observation.left_raw.content_type != body.content_type
            {
                drift.push(format!(
                    "[{}] {} 左 Content-Type `{}` 与录制值 `{}` 不同",
                    case.seq, case.case_id, observation.left_raw.content_type, body.content_type
                ));
            }
        }
        if observation.left_raw.elapsed_ms > slowest_case.2 {
            slowest_case = (
                case.seq,
                case.case_id.clone(),
                observation.left_raw.elapsed_ms,
            );
        }

        // A6 records a transport-level drop as `status: null` + an error string. When
        // the corpus recorded that outcome, both sides dropping is the correct
        // reproduction (see `compare::compare`), not a "nothing was compared" pass.
        let expect_transport_failure =
            case.response.status.is_none() && case.response.body.is_none();
        let differences = compare(
            &rules,
            &case.route_id,
            &left,
            &right,
            expect_transport_failure,
        );

        if options.after_seq == Some(case.seq) {
            if let Some(hook) = options.after_replay {
                match hook(&options.db_right) {
                    Ok(note) => {
                        notes.push(format!("注入（右侧数据库，seq {} 之后）：{note}", case.seq))
                    }
                    Err(error) => notes.push(format!("注入（右侧数据库）失败：{error}")),
                }
            }
        }

        if is_state_changing(case) {
            let label = format!("{:03}-{}", case.seq, case.case_id);
            if STARTS_BACKGROUND_SCAN.contains(&case.route_id.as_str()) {
                wait_for_scans(&left_client, case)?;
                wait_for_scans(&right_client, case)?;
            }
            let settled =
                settled_snapshots(options, &snapshot_dir, &label, &known, &compare_snapshots)?;
            if settled.waited {
                late_writes.push(label.clone());
            }
            known = settled.differences;
            snapshots.push((label, settled.left, settled.right));
        }

        // "Byte-identical" means: same status, same whitelisted headers after the
        // *header* normalization, and the same body bytes. That is the subset of
        // passing cases where nothing had to be normalized away.
        let byte_identical = observation.left_raw.status == observation.right_raw.status
            && observation.left_raw.sha256 == observation.right_raw.sha256
            && observation.left_raw.length == observation.right_raw.length
            && left.headers == right.headers
            && normalized.is_empty();

        let context = WaiveContext {
            rules: &rules,
            route_id: &case.route_id,
            case_id: &case.case_id,
            right_base_url: &options.right,
            request_headers: &case.request.headers,
            request_path: &case.request.path,
            request_has_body: !matches!(case.request.body, crate::corpus::Body::None),
        };
        let judgement = judge(&context, &differences, &left, &right);
        let verdict = judgement.verdict.as_str();
        if judgement.waived {
            rules_applied += 1;
        }
        // `Judgement` carries the typed verdict; use it rather than the string so a
        // new variant cannot silently be counted as a pass.
        if !judgement.verdict.is_failure() && verdict == "pass" && byte_identical {
            identical_cases += 1;
        }

        let matched_rules: Vec<String> = match &judgement.verdict {
            crate::rules::Verdict::Waived { rule, .. } => vec![rule.clone()],
            _ => Vec::new(),
        };
        // Two sources of DIFF ids, both kept and labelled in the report: what A6
        // declared for the case, and what the rules file has in scope for the
        // route. They can differ (A9-G3: routes.yaml is missing 19 route/DIFF
        // pairs), and the rules file is the authoritative one.
        let mut diff_ids: Vec<String> = case.diffs.clone();
        for diff in rules.diffs_for_route(&case.route_id) {
            if !diff_ids.iter().any(|existing| existing == diff) {
                diff_ids.push(diff.to_string());
            }
        }
        let diff_titles: Vec<String> = diff_ids
            .iter()
            .filter_map(|diff| rules.title(diff).map(|title| format!("{diff} {}", title)))
            .collect();

        if options.verbose && verdict != "pass" {
            println!(
                "  ! {} {} -> {} ({} difference(s))",
                case.seq,
                case.case_id,
                verdict,
                differences.len()
            );
            for difference in &differences {
                println!("      {}", difference.render());
            }
        }

        cases.push(CaseResult {
            seq: case.seq,
            case_id: case.case_id.clone(),
            route_id: case.route_id.clone(),
            class: case.class.clone(),
            method: case.request.method.clone(),
            path: case.request.path.clone(),
            verdict,
            left_status: left.status,
            right_status: right.status,
            differences,
            normalized: normalized.clone(),
            matched_rules,
            diff_ids,
            diff_titles,
            reason: describe_reason(&judgement, &case.notes),
            left_body_kind: body_kind(&left),
            right_body_kind: body_kind(&right),
            left_excerpt: excerpt(&left),
            right_excerpt: excerpt(&right),
        });
    }

    if let Some(hook) = options.after_replay {
        // The hook mutates the right-hand database on purpose: `notes` records what
        // it did so the report cannot be read as a clean run of the real server.
        match hook(&options.db_right) {
            Ok(note) => notes.push(format!("注入（右侧数据库）：{note}")),
            Err(error) => notes.push(format!("注入（右侧数据库）失败：{error}")),
        }
    }

    // Compare each snapshot pair. `db_skipped` / `db_uncovered` are only kept from
    // the final comparison: they describe which *tables* the rules file covers, and
    // repeating them per snapshot would just be noise.
    let mut database = DatabaseReport::default();
    let mut snapshots_compared = 0usize;
    let mut peak_rows = 0u64;
    let mut rows_observed = 0u64;
    let mut columns_observed = 0u64;
    let mut table_hits: std::collections::BTreeMap<String, (usize, usize)> =
        std::collections::BTreeMap::new();
    for (_, left_snapshot, right_snapshot) in &snapshots {
        let label = &left_snapshot.label;
        let report = compare_snapshots(&left_snapshot.path, &right_snapshot.path)?;
        snapshots_compared += 1;
        peak_rows = peak_rows.max(report.rows_compared());
        // Rows are counted per snapshot, because the point of sampling at write
        // boundaries is that the rows *exist* at some point: a run that ends with an
        // empty database (this corpus does exactly that) still compared 24 movies,
        // 5 user_data rows and 8 tags along the way.
        for table in &report.tables {
            let rows = table.left_rows.max(table.right_rows);
            rows_observed += rows as u64;
            columns_observed += (rows as u64) * (table.columns as u64);
            let entry = table_hits.entry(table.table.clone()).or_default();
            entry.0 = entry.0.max(rows);
            entry.1 = entry.1.max(table.columns);
        }
        for difference in report.differences {
            database.differences.push(dbexport::TableDifference {
                key: format!("{} @ {}", difference.key, label),
                ..difference
            });
        }
        database.tables = report.tables;
        database.skipped = report.skipped;
        database.uncovered = report.uncovered;
    }
    let final_report = compare_snapshots(&options.db_left, &options.db_right)?;
    if snapshots.is_empty() {
        database = final_report;
        peak_rows = database.rows_compared();
        rows_observed = database.rows_compared();
        columns_observed = database.columns_compared();
        for table in &database.tables {
            let rows = table.left_rows.max(table.right_rows);
            let entry = table_hits.entry(table.table.clone()).or_default();
            entry.0 = entry.0.max(rows);
            entry.1 = entry.1.max(table.columns);
        }
    } else {
        // The end state is compared too: a snapshot can miss a row that was
        // re-inserted by a later case, and the final state is what a shadow
        // rollout would hand over.
        for difference in &final_report.differences {
            if !database.differences.iter().any(|existing| {
                existing.table == difference.table
                    && existing.key == difference.key
                    && existing.column == difference.column
                    && existing.left == difference.left
                    && existing.right == difference.right
            }) {
                database.differences.push(dbexport::TableDifference {
                    key: format!("{} @ final", difference.key),
                    ..difference.clone()
                });
            }
        }
        database.tables = final_report.tables;
        database.skipped = final_report.skipped;
        database.uncovered = final_report.uncovered;
    }

    if !late_writes.is_empty() {
        notes.push(format!(
            "等后台写入落库后才比较的快照 {} 个：{}",
            late_writes.len(),
            late_writes.join("、")
        ));
    }
    let meta = RunMeta {
        started_at,
        finished_at: format_iso_datetime(now_epoch()),
        left_base_url: options.left.clone(),
        right_base_url: options.right.clone(),
        corpus: display_path(&options.corpus),
        rules_path: display_path(&options.rules),
        rules_sha256,
        rules_entries: rules.rules.len(),
        baseline_commit: options.baseline_commit.clone(),
        left_db: display_path(&options.db_left),
        right_db: display_path(&options.db_right),
        normalizations_rules: rules_normalizations,
        normalizations_corpus: corpus_normalizations,
        db_rows: rows_observed,
        db_columns: columns_observed,
        db_snapshots: snapshots_compared,
    };
    notes.push(format!(
        "逐字节相同的用例（状态码 + 白名单响应头 + 正文摘要都一致，且没有任何归一化触发）：{identical_cases} / {}",
        cases.len()
    ));
    notes.push(format!(
        "语料占位符：只有 ${{DATA_DIR}}，已替换为两侧各自的 data 目录（{} / {}）",
        left_data_dir.display(),
        right_data_dir.display()
    ));
    notes.push(
        "传输层断开（response.status = null）是真实的观测值，两侧都断开才算相同；语料里只有 playback.stream.range-inverted 一条"
            .to_string(),
    );
    if rules_applied > 0 {
        notes.push(format!(
            "放行的用例 {rules_applied} 条；每条都要求右侧满足规则声明的 require（见 HTML 的「已放行」表）"
        ));
    }
    notes.push(
        "未登记差异门槛：unregistered 必须为 0（policy.unregistered_difference: fail），不接受百分比容错"
            .to_string(),
    );
    // A recorded status that depends on leftover WAL state cannot be reproduced by
    // any harness: `backup.restore_upload.corrupts-database` (A6's F-06 sample)
    // fails only while the *previous* restore left the old `-wal` file behind, and
    // that file's contents depend on the exact page set the previous restore wrote.
    // The corpus does not declare it (A6 recorded it as an `error` case, not
    // `environment_dependent`), so it is listed explicitly here instead of being
    // silently accepted: see A10-G3.
    const STATE_DEPENDENT_CASES: &[&str] = &["backup.restore_upload.corrupts-database"];
    let (explained, unexplained): (Vec<&String>, Vec<&String>) = drift
        .iter()
        .partition(|line| STATE_DEPENDENT_CASES.iter().any(|case| line.contains(case)));
    if drift.is_empty() {
        notes.push(format!(
            "基线漂移：0（左侧 {} 条响应的状态码与 Content-Type 仍与 A6 录制一致）",
            corpus.cases.len()
        ));
    } else {
        notes.push(format!(
            "基线漂移：{} 条（左侧响应与 A6 录制不一致；本次对比仍按实际响应进行）",
            drift.len()
        ));
        for line in &unexplained {
            notes.push(format!("  漂移 {line}"));
        }
        for line in &explained {
            notes.push(format!(
                "  已知状态依赖（不计为配置漂移）{line}：该用例的结果取决于上一次恢复留在 -wal 里的页，任何回放都无法逐字节复现；A6 未在语料里声明"
            ));
        }
        if !unexplained.is_empty() {
            notes.push(
                "未解释的漂移意味着夹具、数据目录或凭据与录制时不同：先修环境，再读对比结论"
                    .to_string(),
            );
        }
    }
    let harness_counts = rules.harness_counts();
    notes.push(format!(
        "规则覆盖：共 {} 条，其中 harness 可观察 {}；真正能授予放行的 {} 条（其它由金标/行为测试验证）",
        rules.rules.len(),
        harness_counts
            .iter()
            .filter(|(kind, _)| *kind == "applicable" || *kind == "partial")
            .map(|(_, count)| *count)
            .sum::<usize>(),
        rules.waiving_rules().len()
    ));
    notes.push(format!(
        "DIFF 登记表：{} 条（pending 一律 refuse-pass，不放行）",
        rules.registry.len()
    ));
    notes.push(format!(
        "归一化时间窗：now={}（{}），now_window_seconds={}，window_days={}（超出窗口的时间戳按原文比较）",
        normalization_rules.window.now,
        crate::timeutil::format_sqlite_datetime(normalization_rules.window.now),
        normalization_rules.window.now_window_seconds,
        normalization_rules.window.window_days
    ));
    notes.push(format!(
        "数据库对比：{snapshots_compared} 个写请求边界快照 + 最终状态；累计比较 {rows_observed} 行 / {columns_observed} 个单元格，单次快照最多 {peak_rows} 行（语料自己的 library/clear 与 folder/delete 会把表清空，只在最后比较等于什么都没比）"
    ));
    let coverage: Vec<String> = table_hits
        .iter()
        .filter(|(_, (rows, _))| *rows > 0)
        .map(|(table, (rows, columns))| format!("{table}={rows}行/{columns}列"))
        .collect();
    notes.push(format!(
        "有数据的表（快照峰值）：{}",
        if coverage.is_empty() {
            "无".to_string()
        } else {
            coverage.join("、")
        }
    ));
    if db_prefixes.applied.get() > 0 {
        notes.push(format!(
            "数据库里 {} 个列值把本侧 data 目录前缀替换成 <data_dir>（两侧必须各用一份数据目录，这是运行参数而不是实现行为；前缀之外的路径仍然逐字比较）",
            db_prefixes.applied.get()
        ));
    }
    notes.push(format!(
        "最慢的一条是 [{}] {}：{:.1} ms（单侧）",
        slowest_case.0, slowest_case.1, slowest_case.2
    ));

    write_reports(options, &database, &meta, cases, notes)
}

/// Requests that return while a scan is still running.
const STARTS_BACKGROUND_SCAN: &[&str] = &["catalog.setup_save", "scan.run"];
const POLL: Duration = Duration::from_millis(250);

/// Wait until `/api/scan/status` has reported no running library for two seconds.
/// Two seconds, because scraping starts a moment after the scan ends.
fn wait_for_scans(client: &Client, case: &crate::corpus::Case) -> Result<(), String> {
    let request = crate::corpus::Request {
        method: "GET".to_string(),
        path: "/api/scan/status".to_string(),
        query: Vec::new(),
        headers: Vec::new(),
        auth: case.request.auth.clone(),
        body: crate::corpus::Body::None,
    };
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut idle_since = Instant::now();
    while idle_since.elapsed() < Duration::from_secs(2) {
        if Instant::now() > deadline {
            return Err(format!("scans still run 180 s after {}", case.case_id));
        }
        std::thread::sleep(POLL);
        let answer: serde_json::Value =
            serde_json::from_slice(&client.send(&request).body).unwrap_or_default();
        let roots = answer["roots"].as_object().ok_or("no scan status")?;
        let is_running = |state: &serde_json::Value| {
            matches!(
                state["status"].as_str(),
                Some("scanning" | "scanned" | "scraping")
            )
        };
        if roots.values().any(is_running) {
            idle_since = Instant::now();
        }
    }
    Ok(())
}

struct Settled {
    left: dbexport::Snapshot,
    right: dbexport::Snapshot,
    differences: BTreeSet<String>,
    waited: bool,
}

/// Snapshot both databases. The Rust side stores covers after it has answered, so new
/// differences get up to three quiet seconds to disappear.
fn settled_snapshots(
    options: &RunOptions,
    dir: &Path,
    label: &str,
    known: &BTreeSet<String>,
    compare: &dyn Fn(&Path, &Path) -> Result<DatabaseReport, String>,
) -> Result<Settled, String> {
    let take = || -> Result<Settled, String> {
        let side = |name: &str, source: &Path| {
            let target = dir.join(format!("{name}-{label}.db"));
            dbexport::snapshot_database(source, &target, label)
        };
        let left = side("left", &options.db_left)?;
        let right = side("right", &options.db_right)?;
        let differences = compare(&left.path, &right.path)?.differences;
        Ok(Settled {
            left,
            right,
            differences: differences.iter().map(|found| found.render()).collect(),
            waited: false,
        })
    };
    let mut settled = take()?;
    let mut unchanged_since = Instant::now();
    while !settled.differences.is_subset(known)
        && unchanged_since.elapsed() < Duration::from_secs(3)
    {
        std::thread::sleep(POLL);
        let next = take()?;
        if next.differences != settled.differences {
            unchanged_since = Instant::now();
            settled = Settled {
                waited: true,
                ..next
            };
        }
    }
    Ok(settled)
}

fn observe(
    case: &crate::corpus::Case,
    left_client: &Client,
    right_client: &Client,
    left_data_dir: &std::path::Path,
    right_data_dir: &std::path::Path,
) -> Result<CaseObservation, String> {
    // A6 retried a GET/HEAD once after 0.2s when the transport failed (uvicorn drops
    // a keep-alive connection after an unhandled 500). Mirror that so the one
    // recorded transport error is deterministic instead of flaky, and apply it to
    // both sides identically.
    let retries = matches!(case.request.method.as_str(), "GET" | "HEAD");
    let mut right_response = right_client.send(&case.request);
    if retries && right_response.status.is_none() {
        std::thread::sleep(std::time::Duration::from_millis(200));
        right_response = right_client.send(&case.request);
    }
    let mut left_response = left_client.send(&case.request);
    if retries && left_response.status.is_none() {
        std::thread::sleep(std::time::Duration::from_millis(200));
        left_response = left_client.send(&case.request);
    }

    // A6's `save_body_to`: the recorded response becomes an input for a later case
    // ("自产自销" — `GET /api/backup` -> `POST /api/restore/upload`). Both sides need
    // their *own* copy, because each restore reads its own data directory.
    if let Some(target) = &case.save_body_to {
        persist_body(target, left_data_dir, &left_response)?;
        persist_body(target, right_data_dir, &right_response)?;
    }

    let left_raw = raw_of(&left_response);
    let right_raw = raw_of(&right_response);
    Ok(CaseObservation {
        left: classify(left_response),
        right: classify(right_response),
        left_raw,
        right_raw,
    })
}

/// Write a response body into a side's data directory (`${DATA_DIR}/...`).
fn persist_body(
    recorded_path: &str,
    data_dir: &std::path::Path,
    response: &crate::http::Response,
) -> Result<(), String> {
    if response.body.is_empty() || response.status.map(|status| status >= 400).unwrap_or(true) {
        return Ok(());
    }
    let relative = recorded_path.trim_start_matches("${DATA_DIR}/");
    let target = data_dir.join(relative);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    std::fs::write(&target, &response.body)
        .map_err(|error| format!("cannot write {}: {error}", target.display()))?;
    Ok(())
}

fn raw_of(response: &crate::http::Response) -> RawResponse {
    RawResponse {
        status: response.status,
        content_type: response
            .header("content-type")
            .unwrap_or_default()
            .to_string(),
        elapsed_ms: response.elapsed_ms,
        sha256: sha256_hex(&response.body),
        length: response.body.len(),
    }
}

/// Turn raw bytes into a comparable body: JSON when it parses, otherwise text, and
/// a digest when it is not UTF-8-decodable (an image, a video range, a tar.gz).
///
/// Parsing JSON is what lets the comparison stage distinguish `int` from `float`
/// and `null` from an absent key; for a body that does not parse, the digest plus
/// length is the strongest honest statement (08 section 2: "字节流比较 sha256 和
/// 长度").
fn classify(response: crate::http::Response) -> Observed {
    let headers = headers_from_pairs(&response.headers);
    let content_type = headers
        .get("content-type")
        .cloned()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let error = response.error.clone();
    if response.status.is_none() {
        return Observed {
            status: None,
            headers,
            body: Body::Transport,
            error,
            body_normalized: false,
        };
    }
    let decoded = std::str::from_utf8(&response.body).ok();
    let looks_json = content_type.contains("json") || content_type.contains("javascript");
    if let (true, Some(text)) = (looks_json, decoded) {
        match serde_json::from_str::<serde_json::Value>(text) {
            Ok(value) => {
                return Observed {
                    status: response.status,
                    headers,
                    body: Body::Json(value),
                    error,
                    body_normalized: false,
                }
            }
            Err(_) => {
                return Observed {
                    status: response.status,
                    headers,
                    body: Body::Text(text.to_string()),
                    error,
                    body_normalized: false,
                }
            }
        }
    }
    // Text-ish content types are compared as text when they decode, so a report
    // shows the m3u8 / vtt difference instead of two digests.
    let looks_text = content_type.starts_with("text/")
        || content_type.contains("x-mpegurl")
        || content_type.contains("x-subrip")
        || content_type.contains("xml");
    if let (true, Some(text)) = (looks_text, decoded) {
        return Observed {
            status: response.status,
            headers,
            body: Body::Text(text.to_string()),
            error,
            body_normalized: false,
        };
    }
    Observed {
        status: response.status,
        headers,
        body: Body::Digest {
            sha256: sha256_hex(&response.body),
            length: response.body.len() as u64,
        },
        error,
        body_normalized: false,
    }
}

/// Does this case change persistent state?
///
/// A request that writes is the only place the database can diverge, so a snapshot
/// is taken after each one. `GET`/`HEAD` cannot write (the one exception, the
/// `/api/scan` family, only *starts* work the corpus then reads back through a
/// later `GET`), so they are skipped — 250 snapshots would cost more time than the
/// whole replay without observing anything new.
///
/// `POST /api/backup` is the exception that matters: it writes a backup file into
/// the data directory (`backups/mediatree_backup_<ts>.db`), and the corpus feeds
/// one of those back into `/api/restore/upload`. It does not touch `browser.db`
/// though, so the snapshot after it is redundant but harmless.
///
/// Requests of the class `rejected` are all refused. There are hundreds of them, and the
/// next snapshot shows it if one was not.
fn is_state_changing(case: &crate::corpus::Case) -> bool {
    case.class != "rejected" && !matches!(case.request.method.as_str(), "GET" | "HEAD")
}

fn describe_status(status: Option<u16>) -> String {
    match status {
        Some(code) => code.to_string(),
        None => "<no response>".to_string(),
    }
}

fn describe_reason(judgement: &crate::waive::Judgement, notes: &[String]) -> String {
    let verdict = &judgement.verdict;
    // A6 recorded why each case sits where it does ("写请求，后面的样本依赖它").
    // On a failure that context is the difference between "the comparison is
    // wrong" and "this case's precondition did not hold", so it goes in the report.
    let context = if notes.is_empty() {
        String::new()
    } else {
        format!("（语料说明：{}）", notes.join(" / "))
    };
    match verdict {
        crate::rules::Verdict::Pass => "no difference".to_string(),
        crate::rules::Verdict::Waived { rule, diff, reason } => {
            format!("{diff} / {rule}: {reason}")
        }
        crate::rules::Verdict::Fail { reason, .. } => {
            // The refusal text and the headline reason differ: the first says which
            // rules were tried, the second is what the report leads with. Both are
            // useful, so a failure keeps them together.
            match &judgement.refusal {
                Some(refusal) if refusal != reason => {
                    format!("{reason}{context}\n拒绝理由：{refusal}")
                }
                _ => format!("{reason}{context}"),
            }
        }
    }
}

fn write_reports(
    options: &RunOptions,
    database: &DatabaseReport,
    meta: &RunMeta,
    cases: Vec<CaseResult>,
    notes: Vec<String>,
) -> Result<Report, String> {
    let report = Report {
        meta: RunMeta {
            started_at: meta.started_at.clone(),
            finished_at: meta.finished_at.clone(),
            left_base_url: meta.left_base_url.clone(),
            right_base_url: meta.right_base_url.clone(),
            corpus: meta.corpus.clone(),
            rules_path: meta.rules_path.clone(),
            rules_sha256: meta.rules_sha256.clone(),
            rules_entries: meta.rules_entries,
            baseline_commit: meta.baseline_commit.clone(),
            left_db: meta.left_db.clone(),
            right_db: meta.right_db.clone(),
            normalizations_rules: meta.normalizations_rules,
            normalizations_corpus: meta.normalizations_corpus,
            db_rows: meta.db_rows,
            db_columns: meta.db_columns,
            db_snapshots: meta.db_snapshots,
        },
        cases,
        tables: database.tables.clone(),
        db_differences: database.differences.clone(),
        db_skipped: database.skipped.clone(),
        db_uncovered: database.uncovered.clone(),
        db_rows: meta.db_rows,
        db_columns: meta.db_columns,
        db_snapshots: meta.db_snapshots,
        notes,
    };
    std::fs::create_dir_all(&options.report_dir).map_err(|error| {
        format!(
            "cannot create report directory {}: {error}",
            options.report_dir.display()
        )
    })?;
    let json_path = options.report_dir.join("report.json");
    let json = serde_json::to_string_pretty(&report.to_json())
        .map_err(|error| format!("cannot serialize the report: {error}"))?;
    std::fs::write(&json_path, format!("{json}\n"))
        .map_err(|error| format!("cannot write {}: {error}", json_path.display()))?;
    let html_path = options.report_dir.join("report.html");
    std::fs::write(&html_path, report.to_html())
        .map_err(|error| format!("cannot write {}: {error}", html_path.display()))?;
    Ok(report)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn display_path(path: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    path.strip_prefix(&cwd)
        .map(|relative| relative.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

/// A one-line summary for stdout, so a CI log is readable without opening JSON.
pub fn summarize(report: &Report) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "requests={} pass={} waived={} fail={} unregistered={} rules_applied={}\n",
        report.cases.len(),
        report.passed(),
        report.waived(),
        report.failed(),
        report.unregistered(),
        report.rules_applied()
    ));
    out.push_str(&format!(
        "normalized: rules-layer={} corpus-layer={}\n",
        report.meta.normalizations_rules, report.meta.normalizations_corpus
    ));
    out.push_str(&format!(
        "database: {} table(s), {} snapshot(s), {} row-comparisons, {} cell-comparisons, {} difference(s)\n",
        report.tables.len(),
        report.db_snapshots,
        report.db_rows,
        report.db_columns,
        report.db_differences.len()
    ));
    let mut by_table: BTreeMap<&str, usize> = BTreeMap::new();
    for difference in &report.db_differences {
        *by_table.entry(difference.table.as_str()).or_default() += 1;
    }
    for (table, count) in &by_table {
        out.push_str(&format!("  db difference in {table}: {count}\n"));
    }
    out.push_str(&format!(
        "verdict: {}\n",
        if report.ok() { "PASS" } else { "FAIL" }
    ));
    out
}

/// The failures only, for the console.
pub fn failures(report: &Report) -> Vec<String> {
    let mut out = Vec::new();
    for case in &report.cases {
        if case.verdict != "fail" {
            continue;
        }
        out.push(format!(
            "[{}] {} ({}): {}",
            case.seq, case.case_id, case.route_id, case.reason
        ));
        for difference in &case.differences {
            out.push(format!("    {}", difference.render()));
        }
    }
    for difference in &report.db_differences {
        out.push(format!("db {}", difference.render()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_parses_json_keeping_number_kinds() {
        let response = crate::http::Response {
            status: Some(200),
            headers: vec![("content-type".into(), "application/json".into())],
            body: br#"{"a":1,"b":1.0}"#.to_vec(),
            error: None,
            elapsed_ms: 1.0,
        };
        let observed = classify(response);
        match observed.body {
            Body::Json(value) => {
                assert!(value["a"].is_i64());
                assert!(value["b"].is_f64());
            }
            other => panic!("expected json, got {other:?}"),
        }
    }

    #[test]
    fn classify_keeps_binary_bodies_as_digests() {
        let response = crate::http::Response {
            status: Some(200),
            headers: vec![("content-type".into(), "application/octet-stream".into())],
            body: vec![0xff, 0x00, 0xfe],
            error: None,
            elapsed_ms: 1.0,
        };
        match classify(response).body {
            Body::Digest { length, .. } => assert_eq!(length, 3),
            other => panic!("expected digest, got {other:?}"),
        }
    }

    #[test]
    fn classify_keeps_text_bodies_readable() {
        let response = crate::http::Response {
            status: Some(200),
            headers: vec![("content-type".into(), "audio/x-mpegurl".into())],
            body: b"#EXTM3U\n".to_vec(),
            error: None,
            elapsed_ms: 1.0,
        };
        match classify(response).body {
            Body::Text(text) => assert_eq!(text, "#EXTM3U\n"),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn a_transport_failure_has_no_status_and_no_body() {
        let response = crate::http::Response {
            status: None,
            headers: Vec::new(),
            body: Vec::new(),
            error: Some("connection reset".into()),
            elapsed_ms: 1.0,
        };
        let observed = classify(response);
        assert!(observed.status.is_none());
        assert!(matches!(observed.body, Body::Transport));
    }

    #[test]
    fn a_json_content_type_with_invalid_json_is_compared_as_text() {
        let response = crate::http::Response {
            status: Some(500),
            headers: vec![("content-type".into(), "application/json".into())],
            body: b"not json".to_vec(),
            error: None,
            elapsed_ms: 1.0,
        };
        assert!(matches!(classify(response).body, Body::Text(_)));
    }

    #[test]
    fn summarize_reports_every_headline_number() {
        let report = crate::report::Report {
            meta: RunMeta {
                started_at: String::new(),
                finished_at: String::new(),
                left_base_url: String::new(),
                right_base_url: String::new(),
                corpus: String::new(),
                rules_path: String::new(),
                rules_sha256: String::new(),
                rules_entries: 50,
                baseline_commit: String::new(),
                left_db: String::new(),
                right_db: String::new(),
                normalizations_rules: 3,
                normalizations_corpus: 1,
                db_rows: 0,
                db_columns: 0,
                db_snapshots: 0,
            },
            cases: Vec::new(),
            tables: Vec::new(),
            db_differences: Vec::new(),
            db_skipped: Vec::new(),
            db_uncovered: Vec::new(),
            db_rows: 0,
            db_columns: 0,
            db_snapshots: 0,
            notes: Vec::new(),
        };
        let text = summarize(&report);
        assert!(text.contains("rules-layer=3"), "{text}");
        assert!(text.contains("PASS"), "{text}");
    }
}
