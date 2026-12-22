//! `xtask` - the workspace task runner (task card C1).
//!
//! Invoked as `cargo xtask <subcommand>` through the alias in `rust/.cargo/config.toml`
//! (equivalently `cargo run -p xtask --`). CI (G4) runs the same entry points, so
//! a developer never has to remember a second command list.
//!
//! Subcommands:
//!   check-deps     red line 2 - modules/plugins may not depend on each other
//!   check-sql      red line 3 - rusqlite + SQL only in storaged / mt-store / host
//!   check-owners   red line 1 (+6) - lane ownership, workspace members, forbid(unsafe)
//!   check-globals  red line 4 - no mutable process globals (`// allow-global: <reason>`)
//!   check-public   the frozen public allowlist vs contracts/routes.yaml
//!   check-routes   module manifests vs contracts/routes.yaml, ADR-013 counts
//!   check-all      everything above, in the order a reviewer would run it
//!   bundle, archive, release-manifest, keygen, sign   packaging, see `pack.rs`
//!
//! Exit codes: 0 = pass, 1 = findings, 2 = bad usage or packaging error.

mod checks;
mod pack;
mod routes;
mod support;
mod yaml;

use std::path::PathBuf;
use std::process::ExitCode;

use support::Report;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("xtask: {message}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<u8, String> {
    let Some(command) = args.first().map(String::as_str) else {
        print_usage();
        return Ok(2);
    };
    let rest = &args[1..];

    let root = match support::repo_root() {
        Ok(root) => root,
        Err(error) => {
            eprintln!("xtask: {error}");
            return Ok(2);
        }
    };

    match command {
        "check-deps" => Ok(exit(checks::check_deps(&root))),
        "check-sql" => Ok(exit(checks::check_sql(&root))),
        "check-owners" => Ok(exit(checks::check_owners(&root))),
        "check-globals" => Ok(exit(checks::check_globals(&root))),
        "check-public" => Ok(exit(checks::check_public(&root))),
        "check-routes" => Ok(exit(checks::check_routes(&root))),
        "check-all" => Ok(check_all(&root)),
        "bundle" | "archive" | "release-manifest" | "keygen" | "sign" => {
            package(command, rest, &root).map(|message| {
                println!("{message}");
                0
            })
        }
        "help" | "--help" | "-h" => {
            print_usage();
            Ok(0)
        }
        other => {
            eprintln!("xtask: unknown subcommand `{other}`");
            print_usage();
            Ok(2)
        }
    }
}

fn package(command: &str, args: &[String], root: &std::path::Path) -> Result<String, String> {
    let need = |flag: &str| {
        parse_flag(args, flag).ok_or_else(|| format!("{command} needs {flag} <value>"))
    };
    let path = |flag: &str| need(flag).map(PathBuf::from);
    match command {
        "bundle" => {
            let input = pack::BundleInput {
                out: path("--out")?,
                bin_dir: path("--bin-dir")?,
                wasm_dir: path("--wasm-dir")?,
                frontend: path("--frontend")?,
                platform: need("--platform")?,
            };
            let version = pack::bundle(root, &input)?;
            Ok(format!("{version} -> {}", input.out.display()))
        }
        "archive" => {
            let file = pack::archive(&path("--dir")?, &path("--out")?)?;
            Ok(file.display().to_string())
        }
        "release-manifest" => {
            let requires_image = need("--requires-image")? == "true";
            let reason = need("--reason")?;
            let file = pack::release_manifest(
                &path("--dir")?,
                &need("--version")?,
                requires_image,
                &reason,
            )?;
            Ok(file.display().to_string())
        }
        "keygen" => {
            let dir = path("--out")?;
            pack::keygen(&dir, &need("--key-id")?)?;
            Ok(format!("key written to {}", dir.display()))
        }
        _ => {
            let file = pack::sign(&path("--manifest")?, &path("--key")?)?;
            Ok(file.display().to_string())
        }
    }
}

/// Signature of a red-line check, so `check-all` can hold them in a table.
type Check = fn(&std::path::Path) -> Report;

/// Run every check in the order a reviewer would, then print one summary table.
fn check_all(root: &std::path::Path) -> u8 {
    // Ordered so the cheapest, most structural checks come first: a broken
    // workspace fails in check-owners before anything tries `cargo metadata`.
    let checks: [(&str, Check); 6] = [
        ("check-owners", checks::check_owners),
        ("check-deps", checks::check_deps),
        ("check-sql", checks::check_sql),
        ("check-globals", checks::check_globals),
        ("check-routes", checks::check_routes),
        ("check-public", checks::check_public),
    ];

    println!("cargo xtask check-all");
    println!(
        "workspace: {}",
        support::display_path(&support::rust_dir(root))
    );
    println!();

    let mut results: Vec<(String, Report)> = Vec::new();
    for (name, check) in checks {
        let report = check(root);
        let status = if report.is_ok() { "ok" } else { "FAIL" };
        println!("== {name} [{status}] ==");
        for note in &report.notes {
            println!("  . {note}");
        }
        print_warnings(&report);
        if !report.is_ok() {
            println!("  findings:");
            print!("{}", support::render_findings(&report.findings, 40));
        }
        println!();
        results.push((name.to_string(), report));
    }

    // Summary table.
    let name_width = results
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0);
    println!("== summary ==");
    for (name, report) in &results {
        let status = if report.is_ok() { "ok" } else { "FAIL" };
        let warning_suffix = if report.warnings.is_empty() {
            String::new()
        } else {
            format!(", {} warning(s)", report.warnings.len())
        };
        println!(
            "  {name:<name_width$}  {status:<4}  {} item(s) inspected, {} finding(s){warning_suffix}",
            report.scanned,
            report.findings.len()
        );
    }
    let failed: Vec<&str> = results
        .iter()
        .filter(|(_, report)| !report.is_ok())
        .map(|(name, _)| name.as_str())
        .collect();
    if failed.is_empty() {
        println!();
        println!(
            "all {} checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match \
             contracts/routes.yaml.",
            results.len()
        );
        0
    } else {
        println!();
        println!("{} check(s) failed: {}", failed.len(), failed.join(", "));
        // Explicit reminder of what the codes mean, so a reader of CI logs does
        // not have to open 06-collaboration.md.
        println!("see docs/rust-refactor/06-collaboration.md section 3 for the red lines behind each finding.");
        1
    }
}

/// Print a report and return the exit code for it.
fn exit(report: Report) -> u8 {
    println!(
        "== {} [{}] ==",
        report.name,
        if report.is_ok() { "ok" } else { "FAIL" }
    );
    for note in &report.notes {
        println!("  . {note}");
    }
    print_warnings(&report);
    if report.is_ok() {
        let warning_suffix = if report.warnings.is_empty() {
            String::new()
        } else {
            format!(", {} warning(s)", report.warnings.len())
        };
        println!(
            "  {} item(s) inspected, no findings{warning_suffix}",
            report.scanned
        );
        0
    } else {
        println!("  findings:");
        print!("{}", support::render_findings(&report.findings, 40));
        1
    }
}

/// Print non-blocking warnings. They never change the exit code: each one is a
/// defect in a file this card does not own, reported so it stays visible.
fn print_warnings(report: &Report) {
    if report.warnings.is_empty() {
        return;
    }
    println!(
        "  warnings ({} - not caused by this workspace, non-blocking):",
        report.warnings.len()
    );
    print!("{}", support::render_findings(&report.warnings, 40));
}

/// `--flag value` lookup. Unknown flags are ignored on purpose: the checks take
/// no options today, and a strict parser here would fail CI on a typo before the
/// check itself ever ran.
fn parse_flag(args: &[String], flag: &str) -> Option<String> {
    let position = args.iter().position(|argument| argument == flag)?;
    args.get(position + 1).cloned()
}

fn print_usage() {
    println!(
        "MediaTree Rust workspace tasks (task card C1)

usage: cargo xtask <subcommand>

  check-all      run every check below and print a summary
  check-deps     red line 2: modules/plugins may not depend on modules/plugins
  check-sql      red line 3: rusqlite and SQL only in services/storaged,
                 crates/mt-store, services/host
  check-owners   red line 1 + 6: lane ownership, workspace membership,
                 #![forbid(unsafe_code)] on module/plugin crate roots
  check-globals  red line 4: no mutable process globals
                 (escape hatch: `// allow-global: <reason>`)
  check-public   frozen public allowlist vs contracts/routes.yaml
  check-routes   module.json routes vs contracts/routes.yaml + ADR-013 counts
  bundle         --out --bin-dir --wasm-dir --frontend --platform
                 lay out the application directory
  archive        --dir --out: pack that directory reproducibly
  release-manifest  --dir --version --requires-image true|false --reason
  keygen         --out --key-id: create a release signing key
  sign           --manifest --key: write <manifest>.sig

exit codes: 0 pass, 1 findings, 2 usage or packaging error"
    );
}
