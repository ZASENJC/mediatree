//! `contract-harness` — the A10 dual-run comparison tool.
//!
//! A binary crate (not a library): every module is private to this tool, and the
//! C1 workspace deliberately does not list it (see `Cargo.toml`), so nothing else
//! can depend on the harness and accidentally make the checker part of the thing
//! being checked.
//!
//! The CLI itself lives in `cli.rs`; `main` only wires the modules up.

mod bootstrap;
mod cli;
mod compare;
mod corpus;
mod dbexport;
mod http;
mod inject;
mod jsonpath;
mod normalize;
mod report;
mod rules;
mod run;
mod timeutil;
mod waive;
mod yaml;

fn main() {
    cli::main();
}
