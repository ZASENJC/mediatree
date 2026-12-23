//! Regenerates the checked-in JSON Schema documents.
//!
//! `contracts/manifest.schema.json` and `contracts/events.schema.json` are
//! committed so CI can validate a `module.json` without building Rust first
//! (03-contracts.md §2). This test is the generator for them and, when run
//! without `--ignored`, the freshness check.
//!
//! ```text
//! # regenerate after changing a manifest or event type
//! cargo test -p contracts --test generate_schemas -- --ignored --nocapture
//! # the check CI runs
//! cargo test -p contracts --test generate_schemas
//! ```

use std::path::{Path, PathBuf};

use contracts::schema;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("rust/crates/contracts has three ancestors above it")
        .to_path_buf()
}

fn schema_path(file: &str) -> PathBuf {
    repo_root().join(schema::SCHEMA_DIR).join(file)
}

/// Writes both documents. Ignored by default so `cargo test` never modifies the
/// working tree; run it explicitly when a type changes.
#[test]
#[ignore = "generator: run with --ignored to rewrite contracts/*.schema.json"]
fn write_schemas() {
    let manifest = schema::render_manifest_schema();
    let events = schema::render_events_schema();
    for (file, text) in [
        (schema::MANIFEST_SCHEMA_FILE, &manifest),
        (schema::EVENTS_SCHEMA_FILE, &events),
    ] {
        let path = schema_path(file);
        std::fs::write(&path, text)
            .unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()));
        println!("wrote {} ({} bytes)", path.display(), text.len());
    }
}

/// Fails when a checked-in schema differs from what the Rust types produce, so a
/// contract change cannot leave the document stale.
#[test]
fn checked_in_schemas_are_current() {
    for (file, rendered) in [
        (
            schema::MANIFEST_SCHEMA_FILE,
            schema::render_manifest_schema(),
        ),
        (schema::EVENTS_SCHEMA_FILE, schema::render_events_schema()),
    ] {
        let path = schema_path(file);
        let actual = std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!(
                "cannot read {}: {error}\nrun `cargo test -p contracts --test generate_schemas -- --ignored` to create it",
                path.display()
            )
        });
        assert_eq!(
            actual,
            rendered,
            "{} is stale: re-run `cargo test -p contracts --test generate_schemas -- --ignored`",
            path.display()
        );
    }
}

/// The documents are valid JSON and declare the draft version we target.
#[test]
fn schemas_parse_and_declare_draft_2020_12() {
    for file in [schema::MANIFEST_SCHEMA_FILE, schema::EVENTS_SCHEMA_FILE] {
        let path = schema_path(file);
        let text = std::fs::read_to_string(&path).expect("readable");
        let value: serde_json::Value =
            serde_json::from_str(&text).unwrap_or_else(|error| panic!("{file}: {error}"));
        assert_eq!(
            value["$schema"], "https://json-schema.org/draft/2020-12/schema",
            "{file} must declare draft 2020-12"
        );
        assert!(value["$id"].is_string(), "{file} must have an $id");
        assert!(value["title"].is_string(), "{file} must have a title");
    }
}
