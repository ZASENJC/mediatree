//! `contract-harness` — the A10 dual-run comparison tool.
//!
//! 08-verification.md section 2 fixes the shape of the main command:
//!
//! ```text
//! contract-harness run \
//!   --left  http://127.0.0.1:27581 \
//!   --right http://127.0.0.1:27582 \
//!   --corpus fixtures/http-corpus/ \
//!   --rules contracts/diff-rules.yaml \
//!   --db-left data-a/browser.db --db-right data-b/browser.db \
//!   --report out/harness/
//! ```
//!
//! Two companion subcommands exist because a comparison is only meaningful when
//! its inputs are reproducible and the tool is known to detect differences:
//!
//! * `bootstrap` — build the data directory a side must start from, byte-compatible
//!   with A6's `prepare_data_dir()`;
//! * `selftest` — replay through a proxy that injects known differences and assert
//!   every one of them is refused, then replay through a pass-through proxy and
//!   assert zero differences.
//!
//! Exit codes: `0` pass, `1` differences (the CI gate), `2` the harness could not
//! run (bad arguments, unreadable rules, . . .). `1` and `2` are deliberately
//! distinct: "the implementations differ" and "the harness is broken" need
//! different reactions from CI and from a reviewer.

use std::path::PathBuf;

use crate::{bootstrap, inject, report, run};

const USAGE: &str = "\
contract-harness — 08-verification.md 第 2 节的契约对比工具

用法：
  contract-harness run --left <URL> --right <URL> [选项]
  contract-harness bootstrap --data-dir <目录> [选项]
  contract-harness selftest --left <URL> --right <URL> [选项]

run 的选项：
  --left <URL>              左侧（Python 冻结基线）base URL
  --right <URL>             右侧（Rust 候选）base URL
  --corpus <目录>           语料目录（默认 fixtures/http-corpus/）
  --rules <文件>            规则文件（默认 contracts/diff-rules.yaml）
  --registry <文件>         DIFF 登记表（默认 docs/rust-refactor/09-diff-registry.md）
  --db-left <文件>          左侧数据库副本
  --db-right <文件>         右侧数据库副本
  --left-data-dir <目录>    左侧 data 目录（替换语料里的 ${DATA_DIR}）
  --right-data-dir <目录>   右侧 data 目录
  --report <目录>           报告输出目录（默认 out/contract-harness/）
  --baseline-commit <sha>   写进报告的基线 commit
  --verbose                 逐条打印差异
  --same-program            两侧都是 Python 版，用来检查工具自身

bootstrap 的选项：
  --data-dir <目录>         要生成的数据目录（会被清空）
  --golden-db <文件>        金标库（默认 fixtures/db/user-state.db）
  --repo-root <目录>        含 fixtures/ 的目录（默认是仓库根）

selftest 的选项：与 run 相同，另外还有
  --expect <数量>           至少应检测出的注入用例数（默认 5）

退出码：0 通过｜1 存在差异｜2 工具无法运行
";

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("run") => command_run(&args[1..]),
        Some("bootstrap") => command_bootstrap(&args[1..]),
        Some("selftest") => command_selftest(&args[1..]),
        Some("-h" | "--help" | "help") | None => {
            print!("{USAGE}");
            0
        }
        Some(other) => {
            eprintln!("未知子命令 `{other}`\n\n{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

fn repo_root() -> Option<PathBuf> {
    // The crate lives at <root>/rust/tools/contract-harness.
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest.ancestors().nth(3).map(PathBuf::from)
}

struct Args {
    pairs: Vec<(String, String)>,
    flags: Vec<String>,
}

impl Args {
    fn parse(raw: &[String]) -> Result<Self, String> {
        let mut pairs = Vec::new();
        let mut flags = Vec::new();
        let mut index = 0;
        while index < raw.len() {
            let item = &raw[index];
            let Some(name) = item.strip_prefix("--") else {
                return Err(format!("unexpected positional argument `{item}`"));
            };
            let (name, inline) = match name.split_once('=') {
                Some((name, value)) => (name.to_string(), Some(value.to_string())),
                None => (name.to_string(), None),
            };
            match inline {
                Some(value) => pairs.push((name, value)),
                None => {
                    // A flag (no value) is one this parser knows about; everything
                    // else takes the next argument as its value.
                    if matches!(
                        name.as_str(),
                        "verbose" | "quiet" | "database" | "baseline" | "same-program"
                    ) {
                        flags.push(name);
                    } else {
                        let value = raw
                            .get(index + 1)
                            .ok_or_else(|| format!("`--{name}` needs a value"))?;
                        if value.starts_with("--") {
                            return Err(format!("`--{name}` needs a value"));
                        }
                        pairs.push((name, value.clone()));
                        index += 1;
                    }
                }
            }
            index += 1;
        }
        Ok(Args { pairs, flags })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn required(&self, name: &str) -> Result<&str, String> {
        self.get(name)
            .ok_or_else(|| format!("缺少必填参数 `--{name}`\n\n{USAGE}"))
    }

    fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|flag| flag == name)
    }

    /// Reject unknown options instead of silently ignoring them: a typo in CI would
    /// otherwise run a comparison with a default the caller did not intend.
    fn reject_unknown(&self, allowed: &[&str]) -> Result<(), String> {
        for (name, _) in &self.pairs {
            if !allowed.contains(&name.as_str()) {
                return Err(format!("未知参数 `--{name}`\n\n{USAGE}"));
            }
        }
        for flag in &self.flags {
            if !allowed.contains(&flag.as_str()) {
                return Err(format!("未知参数 `--{flag}`\n\n{USAGE}"));
            }
        }
        Ok(())
    }
}

fn command_run(raw: &[String]) -> i32 {
    let args = match Args::parse(raw) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    if let Err(error) = args.reject_unknown(&[
        "left",
        "right",
        "corpus",
        "rules",
        "registry",
        "db-left",
        "db-right",
        "left-data-dir",
        "right-data-dir",
        "report",
        "baseline-commit",
        "verbose",
        "same-program",
    ]) {
        eprintln!("{error}");
        return 2;
    }
    let root = match repo_root() {
        Some(root) => root,
        None => {
            eprintln!("无法推断仓库根目录");
            return 2;
        }
    };
    let options = match build_options(&args, &root) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    run_and_report(&options)
}

fn build_options(args: &Args, root: &std::path::Path) -> Result<run::RunOptions, String> {
    let left = args.required("left")?.to_string();
    let right = args.required("right")?.to_string();
    let corpus = resolve(args.get("corpus"), root.join("fixtures/http-corpus"));
    let rules = resolve(args.get("rules"), root.join("contracts/diff-rules.yaml"));
    let registry = resolve(
        args.get("registry"),
        root.join("docs/rust-refactor/09-diff-registry.md"),
    );
    let db_left = PathBuf::from(args.required("db-left")?);
    let db_right = PathBuf::from(args.required("db-right")?);
    for (label, path) in [("--db-left", &db_left), ("--db-right", &db_right)] {
        if !path.is_file() {
            return Err(format!("{label} 指向的文件不存在：{}", path.display()));
        }
    }
    let left_data_dir = PathBuf::from(
        args.get("left-data-dir")
            .ok_or("缺少 `--left-data-dir`（语料里的 ${DATA_DIR} 要替换成它）")?,
    );
    let right_data_dir = PathBuf::from(
        args.get("right-data-dir")
            .ok_or("缺少 `--right-data-dir`（语料里的 ${DATA_DIR} 要替换成它）")?,
    );
    let report_dir = resolve(
        args.get("report"),
        std::env::current_dir()
            .map_err(|error| format!("无法读取当前目录：{error}"))?
            .join("out/contract-harness"),
    );
    let baseline_commit = args
        .get("baseline-commit")
        .unwrap_or("7975fff6be395f3505728a189ac67b1c86ff1b74")
        .to_string();
    Ok(run::RunOptions {
        left,
        right,
        corpus,
        rules,
        registry,
        db_left,
        db_right,
        report_dir,
        left_data_dir,
        right_data_dir,
        baseline_commit,
        verbose: args.has("verbose"),
        same_program: args.has("same-program"),
        notes: Vec::new(),
        after_replay: None,
        after_seq: None,
    })
}

fn resolve(explicit: Option<&str>, default: PathBuf) -> PathBuf {
    match explicit {
        Some(value) => PathBuf::from(value),
        None => default,
    }
}

fn run_and_report(options: &run::RunOptions) -> i32 {
    let report = match run::run(options) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("harness 无法完成对比：{error}");
            return 2;
        }
    };
    print!("{}", run::summarize(&report));
    if !report.ok() {
        println!("\n差异明细：");
        for line in run::failures(&report) {
            println!("  {line}");
        }
        println!(
            "\n报告：{} 与 {}",
            options.report_dir.join("report.json").display(),
            options.report_dir.join("report.html").display()
        );
        return 1;
    }
    println!(
        "报告：{} 与 {}",
        options.report_dir.join("report.json").display(),
        options.report_dir.join("report.html").display()
    );
    0
}

fn command_bootstrap(raw: &[String]) -> i32 {
    let args = match Args::parse(raw) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    if let Err(error) = args.reject_unknown(&["data-dir", "golden-db", "repo-root"]) {
        eprintln!("{error}");
        return 2;
    }
    let Some(root) = args.get("repo-root").map(PathBuf::from).or_else(repo_root) else {
        eprintln!("无法推断仓库根目录");
        return 2;
    };
    let data_dir = match args.get("data-dir") {
        Some(value) => PathBuf::from(value),
        None => {
            eprintln!("缺少必填参数 `--data-dir`\n\n{USAGE}");
            return 2;
        }
    };
    let golden_db = resolve(
        args.get("golden-db"),
        root.join("fixtures/db/user-state.db"),
    );
    let asset = root.join("fixtures/http-corpus/assets/cover.jpg");
    let tiny_jpeg = match std::fs::read(&asset) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("无法读取夹具图片 {}：{error}", asset.display());
            return 2;
        }
    };
    let bootstrap = bootstrap::Bootstrap { tiny_jpeg };
    match bootstrap.prepare(&root, &data_dir, &golden_db) {
        Ok(notes) => {
            // Print the *resolved* path: it is the one that must be passed to
            // `--data-dir` / `--left-data-dir`, because the server compares
            // resolved paths when it validates a backup restore.
            let resolved = bootstrap::Bootstrap::resolved_data_dir(&data_dir)
                .unwrap_or_else(|_| data_dir.clone());
            println!("数据目录已生成：{}", resolved.display());
            for note in notes {
                println!("  {note}");
            }
            println!(
                "启动一侧时必须清空 AUTH_* / MEDIATREE_* 环境变量，并把 DATA_DIR 指向本目录、MEDIA_ROOT=fixtures（见 README）"
            );
            0
        }
        Err(error) => {
            eprintln!("生成数据目录失败：{error}");
            2
        }
    }
}

/// Prove the harness detects differences, then prove a pass-through proxy still
/// yields zero.
///
/// Both runs use the same real servers, the same corpus and the same rules; only
/// the proxy in front of the right-hand side changes. If the injection run
/// reported "pass" for an injected case, the harness would be a no-op — so this
/// subcommand is the direct answer to "how do you know it is not just returning
/// zero?".
/// One selftest experiment per invocation.
///
/// The corpus ends with `updater.rollback.success`, which makes the *server* exit
/// after a second, so a second experiment cannot reuse the same pair of servers. The
/// orchestration (fresh servers + fresh data directories per experiment) lives in
/// `scripts/selftest.sh`; this function does exactly one experiment and reports
/// whether the injected difference was detected.
fn command_selftest(raw: &[String]) -> i32 {
    let args = match Args::parse(raw) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    if let Err(error) = args.reject_unknown(&[
        "left",
        "right",
        "corpus",
        "rules",
        "registry",
        "db-left",
        "db-right",
        "left-data-dir",
        "right-data-dir",
        "report",
        "baseline-commit",
        "verbose",
        "same-program",
        "only",
        "database",
        "baseline",
    ]) {
        eprintln!("{error}");
        return 2;
    }
    let root = match repo_root() {
        Some(root) => root,
        None => {
            eprintln!("无法推断仓库根目录");
            return 2;
        }
    };
    let mut options = match build_options(&args, &root) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };

    // `--baseline` runs the corpus through a proxy that changes nothing. It is the
    // control for every injection: if this run were not zero-difference, the proxy
    // itself (not the injection) would be what the harness is measuring.
    if args.has("baseline") {
        return selftest_baseline(&mut options);
    }

    // `--database` selects the fourth class of injection: a row/column change that no
    // HTTP response exposes. It cannot be expressed as a proxy mutation, so it gets
    // its own mode.
    if args.has("database") {
        return selftest_database(&args, &mut options);
    }

    let only = args.get("only");
    let available: Vec<&'static str> = inject::planned()
        .iter()
        .map(|injection| injection.description)
        .collect();
    let planned = inject::planned();
    let selected: Vec<inject::Injection> = match only {
        Some(only) => {
            let filtered: Vec<inject::Injection> = planned
                .into_iter()
                .filter(|injection| injection.description.contains(only))
                .collect();
            if filtered.is_empty() {
                eprintln!(
                    "`--only {only}` 没有匹配任何注入用例；可选：{}",
                    available.join("、")
                );
                return 2;
            }
            filtered
        }
        None => planned,
    };
    let proxy = match inject::MockServer::start(options.right.clone(), selected.clone()) {
        Ok(proxy) => proxy,
        Err(error) => {
            eprintln!("无法启动注入代理：{error}");
            return 2;
        }
    };
    options.right = proxy.base_url();
    options.report_dir = options.report_dir.join("selftest-injected");
    options.notes = vec![format!(
        "selftest 注入代理：{} 条注入，覆盖右侧 {}",
        selected.len(),
        proxy.base_url()
    )];
    let injected = match run::run(&options) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("注入轮无法完成：{error}");
            return 2;
        }
    };
    let hits = proxy.hits();
    drop(proxy);

    let detected: Vec<&inject::Injection> = selected
        .iter()
        .filter(|injection| {
            injected
                .cases
                .iter()
                .any(|case| case.verdict == "fail" && anchors_on(injection, case, &hits))
        })
        .collect();

    println!(
        "注入轮：requests={} fail={} waived={} unregistered={}",
        injected.cases.len(),
        injected.failed(),
        injected.waived(),
        injected.unregistered()
    );
    for injection in &selected {
        let ok = detected.contains(&injection);
        println!(
            "  {} {} = {}（锚点 `{}`）",
            if ok { "检测到" } else { "漏检！" },
            injection.description,
            injection.kind.label(),
            injection.matches.trim()
        );
    }
    if detected.len() == selected.len() {
        println!(
            "结果：{}/{} 条注入被检测并拒绝",
            detected.len(),
            selected.len()
        );
        0
    } else {
        eprintln!(
            "结果：只检测到 {}/{} 条注入",
            detected.len(),
            selected.len()
        );
        1
    }
}

/// The control run: everything goes through a proxy, nothing is modified.
fn selftest_baseline(options: &mut run::RunOptions) -> i32 {
    let proxy = match inject::MockServer::start(options.right.clone(), Vec::new()) {
        Ok(proxy) => proxy,
        Err(error) => {
            eprintln!("无法启动直通代理：{error}");
            return 2;
        }
    };
    let real_right = options.right.clone();
    options.right = proxy.base_url();
    options.report_dir = options.report_dir.join("selftest-baseline");
    options.notes =
        vec!["selftest 基线：所有请求经直通代理转发，不修改任何响应；这一轮必须零差异".to_string()];
    let report = match run::run(options) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("基线轮无法完成：{error}");
            return 2;
        }
    };
    drop(proxy);
    println!(
        "基线轮：requests={} fail={} waived={} unregistered={}（右侧经代理转发到 {}）",
        report.cases.len(),
        report.failed(),
        report.waived(),
        report.unregistered(),
        real_right
    );
    if report.ok() {
        println!("结果：零差异（代理本身没有引入差异）");
        0
    } else {
        for line in run::failures(&report) {
            eprintln!("  {line}");
        }
        eprintln!(
            "结果：基线轮不是零差异，代理或环境有问题；报告 {}",
            options.report_dir.display()
        );
        1
    }
}

/// The database experiment: mutate one column of one row on the right, and require the
/// database export stage to report it.
///
/// The mutation happens right after `metadata.scraper_plugins.install.normal` (seq
/// 209) because the later `delete.normal` (seq 215) removes the row: a hook that runs
/// at the end of the corpus would find nothing and silently "pass".
fn selftest_database(args: &Args, options: &mut run::RunOptions) -> i32 {
    let _ = args;
    options.report_dir = options.report_dir.join("selftest-database");
    options.notes = vec![format!(
        "selftest 数据库注入：回放 seq 209 之后把右侧 scraper_plugins 的 corpus_probe.label 改写（{}）",
        DATABASE_INJECTION_LABEL
    )];
    options.after_replay = Some(mutate_right_database);
    options.after_seq = Some(209);
    let injected = match run::run(options) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("数据库注入轮无法完成：{error}");
            return 2;
        }
    };
    let caught = injected
        .db_differences
        .iter()
        .any(|difference| difference.table == "scraper_plugins" && difference.column == "label");
    println!(
        "数据库注入轮：requests={} fail={} db_differences={}",
        injected.cases.len(),
        injected.failed(),
        injected.db_differences.len()
    );
    for difference in &injected.db_differences {
        println!("  {}", difference.render());
    }
    println!(
        "  {} 数据库列变化（scraper_plugins.label）",
        if caught { "检测到" } else { "漏检！" }
    );
    if caught {
        0
    } else {
        eprintln!(
            "结果：数据库列变化未被检测到；报告 {}",
            options.report_dir.display()
        );
        1
    }
}

/// The label `--only` / `--database` uses for the database injection.
const DATABASE_INJECTION_LABEL: &str = "数据库列变化";

/// Rewrite one column of one row in the right-hand database.
fn mutate_right_database(path: &std::path::Path) -> Result<String, String> {
    let connection = rusqlite::Connection::open(path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let updated = connection
        .execute(
            "UPDATE scraper_plugins SET label = label || ' (injected)' WHERE name = 'corpus_probe'",
            [],
        )
        .map_err(|error| format!("cannot update scraper_plugins: {error}"))?;
    if updated == 0 {
        return Err("scraper_plugins has no `corpus_probe` row to mutate".to_string());
    }
    Ok(format!(
        "scraper_plugins.label += ' (injected)'（{updated} 行）"
    ))
}

/// Does a failed case correspond to the request this injection anchored on?
fn anchors_on(injection: &inject::Injection, case: &report::CaseResult, hits: &[String]) -> bool {
    let case_line = format!("{} {} ", case.method, case.path);
    if case_line.starts_with(&injection.matches) {
        return true;
    }
    hits.iter().any(|line| {
        line.starts_with(&injection.matches)
            && case_line.starts_with(injection.matches.split('?').next().unwrap_or(""))
    })
}
