//! Acceptance helper: run the Rust migration on a database and dump its schema.
//!
//! The dump format is defined in [`mt_store::schema::dump_schema`] and shared
//! with `tools/dump_schema.py`, so the two outputs can be compared with `cmp`.
//!
//! ```text
//! cargo run --example dump_schema -- <db path> [--runs N] [--source label]
//! ```
//!
//! `--runs N` executes [`mt_store::migrate`] N times on the same connection
//! before dumping, which is how the "run it 3 times, the schema does not change"
//! acceptance item is verified.

use std::process::ExitCode;

use mt_store::migrate::{configure_connection, migrate, open_and_migrate};
use mt_store::schema::dump_schema;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: dump_schema <db path> [--runs N] [--source label]");
        return ExitCode::from(2);
    };
    let mut runs = 1_usize;
    let mut source = "rust".to_owned();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--runs" => match args.next().and_then(|value| value.parse().ok()) {
                Some(value) => runs = value,
                None => {
                    eprintln!("--runs needs a positive integer");
                    return ExitCode::from(2);
                }
            },
            "--source" => match args.next() {
                Some(value) => source = value,
                None => {
                    eprintln!("--source needs a value");
                    return ExitCode::from(2);
                }
            },
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let (conn, first) = match open_and_migrate(std::path::Path::new(&path)) {
        Ok(pair) => pair,
        Err(error) => {
            eprintln!("migration failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "run 1: applied={} tolerated={}",
        first.applied, first.tolerated
    );
    for run in 2..=runs {
        match migrate(&conn) {
            Ok(report) => eprintln!(
                "run {run}: applied={} tolerated={}",
                report.applied, report.tolerated
            ),
            Err(error) => {
                eprintln!("migration run {run} failed: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    if let Err(error) = configure_connection(&conn) {
        eprintln!("pragma check failed: {error}");
        return ExitCode::FAILURE;
    }

    match dump_schema(&conn, &source) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("dump failed: {error}");
            ExitCode::FAILURE
        }
    }
}
