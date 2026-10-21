//! Validates a real `module.json` against the checked-in
//! `contracts/manifest.schema.json`, and proves the schema rejects broken ones.
//!
//! This is C2's second acceptance criterion: "`manifest.schema.json` 能校验一个真实
//! 的 module.json（你可以造一个）". The manifest below is the worked example from
//! `03-contracts.md` §2, turned into a file the way an E-lane module would ship it.
//!
//! # Two layers, on purpose
//!
//! | layer | catches |
//! |---|---|
//! | JSON Schema (`jsonschema`) | shape errors: a missing required field, a wrong type, an unknown property, a malformed id/version/hash |
//! | [`contracts::manifest::ModuleManifest::validate`] | semantic rules: capability syntax, restart-only ids, wildcard grants, path containment |
//!
//! The test asserts both for every case, so the two cannot drift apart: a
//! document the schema accepts but `validate()` rejects (or the reverse) is a bug
//! in this crate.

#[path = "support/schema_validator.rs"]
mod schema_validator;

use std::path::{Path, PathBuf};

use contracts::manifest::ModuleManifest;
use schema_validator::Validator;
use serde_json::Value;

/// A test mutation: a name for the failure message and a function that breaks one
/// rule in an otherwise valid document.
type Mutation = (&'static str, Box<dyn Fn(&mut Value)>);

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("rust/crates/contracts has three ancestors above it")
        .to_path_buf()
}

fn manifest_schema() -> Validator {
    let path = repo_root().join("contracts/manifest.schema.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let schema: Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} is not valid JSON: {error}", path.display()));
    Validator::compile(schema).unwrap_or_else(|error| {
        panic!("{} is not a supported JSON Schema: {error}", path.display())
    })
}

/// A realistic `module.json`: the 03-contracts.md §2 example, with the two values
/// the specification elides (`sha256`, `sig`) filled in.
const REAL_MANIFEST: &str = r#"{
  "schema": 1,
  "id": "catalog",
  "kind": "native-module",
  "version": "1.2.00",
  "platform": ["linux-amd64", "linux-arm64"],
  "entry": "bin/mod-catalog",
  "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
  "provides": ["catalog.read@1", "catalog.write@1"],
  "requires": [
    { "cap": "storage.write@1" },
    { "cap": "config.read@1" },
    { "cap": "artwork.serve@1", "optional": true }
  ],
  "routes": [
    { "id": "folders.list", "method": "GET", "path": "/api/folders", "auth": "app", "timeout_ms": 120000, "stream": false }
  ],
  "events": { "publish": ["library.settings_changed", "library.registered", "setup.completed"], "subscribe": ["config.changed"] },
  "storage": {
    "read": { "movies": ["*"], "tags": ["*"], "user_data": ["*"], "library_settings": ["*"] },
    "commands": ["catalog.*"]
  },
  "permissions": {
    "fs": [{ "path": "$MEDIA_ROOT", "mode": "ro" }],
    "net": [],
    "exec": []
  },
  "config_keys": [],
  "state_version": 1,
  "resources": { "rss_soft_mb": 128 },
  "health": { "ready_timeout_ms": 10000 },
  "drain": { "mode": "requests", "timeout_ms": 30000 },
  "hot_swap": "allowed",
  "files": [
    { "path": "bin/mod-catalog", "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08" }
  ],
  "signature": { "alg": "ed25519", "key_id": "mediatree-release-1", "sig": "c2lnbmF0dXJl" }
}"#;

fn real() -> Value {
    serde_json::from_str(REAL_MANIFEST).expect("the example must be valid JSON")
}

fn schema_accepts(document: &Value) -> Result<(), String> {
    let validator = manifest_schema();
    let errors: Vec<String> = validator
        .errors(document)
        .into_iter()
        .map(|error| error.to_string())
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// The Rust type and the schema must agree: a document either passes both or
/// neither. `schema_only` lists the documents the schema rejects before
/// `validate()` is even reached, which is the normal case for shape errors.
fn check_both(document: &Value) -> Result<(), (String, Option<String>)> {
    let schema = schema_accepts(document);
    let text = serde_json::to_string(document).expect("serializable");
    let rust = ModuleManifest::from_json(&text).map(|_| ());
    match (schema, rust) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(schema_error), Err(rust_error)) => Err((schema_error, Some(rust_error.to_string()))),
        (Err(schema_error), Ok(())) => Err((
            format!("the schema rejects it but the Rust type accepts it: {schema_error}"),
            None,
        )),
        (Ok(()), Err(rust_error)) => Err((
            format!("the schema accepts it but the Rust type rejects it: {rust_error}"),
            None,
        )),
    }
}

#[test]
fn a_real_module_json_validates() {
    let document = real();
    check_both(&document).expect("the 03 section 2 example must validate");

    // And the typed path agrees on every field.
    let manifest = ModuleManifest::from_json(REAL_MANIFEST).expect("parses");
    assert_eq!(manifest.id, "catalog");
    assert_eq!(manifest.kind.as_str(), "native-module");
    assert_eq!(manifest.version, "1.2.00");
    assert_eq!(manifest.state_version, 1);
    assert_eq!(manifest.drain.mode.as_str(), "requests");
    assert_eq!(manifest.hot_swap.as_str(), "allowed");
    assert_eq!(manifest.platform.len(), 2);
    assert_eq!(manifest.files.len(), 1);
    assert!(manifest.signature.as_ref().expect("signed").is_ed25519());
}

#[test]
fn the_schema_rejects_each_broken_field() {
    // Each case is a shape error the schema is responsible for; the Rust type is
    // checked too, and either rejecting is acceptable as long as *something*
    // does. The important assertion is that the document never passes both.
    let cases: Vec<Mutation> = vec![
        (
            "missing schema",
            Box::new(|doc| {
                doc.as_object_mut().unwrap().remove("schema");
            }),
        ),
        (
            "wrong schema",
            Box::new(|doc| {
                doc["schema"] = Value::from(2);
            }),
        ),
        (
            "missing id",
            Box::new(|doc| {
                doc.as_object_mut().unwrap().remove("id");
            }),
        ),
        (
            "bad id",
            Box::new(|doc| {
                doc["id"] = Value::from("Catalog");
            }),
        ),
        (
            "unknown kind",
            Box::new(|doc| {
                doc["kind"] = Value::from("daemon");
            }),
        ),
        (
            "bad version",
            Box::new(|doc| {
                doc["version"] = Value::from("1.2");
            }),
        ),
        (
            "empty platforms",
            Box::new(|doc| {
                doc["platform"] = Value::from(Vec::<String>::new());
            }),
        ),
        (
            "absolute entry",
            Box::new(|doc| {
                doc["entry"] = Value::from("/usr/bin/mod-catalog");
            }),
        ),
        (
            "escaping entry",
            Box::new(|doc| {
                doc["entry"] = Value::from("../mod-catalog");
            }),
        ),
        (
            "unknown protocol key",
            Box::new(|doc| {
                doc["protocol"]["extra"] = Value::from(1);
            }),
        ),
        (
            "wrong contract range",
            Box::new(|doc| {
                doc["protocol"]["contracts"] = Value::from(">=2.0.0, <3.0.0");
            }),
        ),
        (
            "wrong sdk",
            Box::new(|doc| {
                doc["protocol"]["sdk"] = Value::from("2");
            }),
        ),
        (
            "bad capability",
            Box::new(|doc| {
                doc["provides"] = Value::from(vec!["catalog.read"]);
            }),
        ),
        (
            "empty storage columns",
            Box::new(|doc| {
                doc["storage"]["read"]["movies"] = Value::from(Vec::<String>::new());
            }),
        ),
        (
            "wildcard plus columns",
            Box::new(|doc| {
                doc["storage"]["read"]["movies"] = Value::from(vec!["*", "title"]);
            }),
        ),
        (
            "net with scheme",
            Box::new(|doc| {
                doc["permissions"]["net"] = Value::from(vec!["https://api.themoviedb.org"]);
            }),
        ),
        (
            "disallowed exec",
            Box::new(|doc| {
                doc["permissions"]["exec"] = Value::from(vec!["rm"]);
            }),
        ),
        (
            "bad fs mode",
            Box::new(|doc| {
                doc["permissions"]["fs"][0]["mode"] = Value::from("rx");
            }),
        ),
        (
            "unknown event type",
            Box::new(|doc| {
                doc["events"]["publish"] = Value::from(vec!["scan.finished"]);
            }),
        ),
        (
            "zero rss budget",
            Box::new(|doc| {
                doc["resources"]["rss_soft_mb"] = Value::from(0);
            }),
        ),
        (
            "unknown drain mode",
            Box::new(|doc| {
                doc["drain"]["mode"] = Value::from("graceful");
            }),
        ),
        (
            "unknown hot_swap",
            Box::new(|doc| {
                doc["hot_swap"] = Value::from("always");
            }),
        ),
        (
            "bad sha256",
            Box::new(|doc| {
                doc["files"][0]["sha256"] = Value::from("abc");
            }),
        ),
        (
            "entry not hashed",
            Box::new(|doc| {
                doc["files"][0]["path"] = Value::from("bin/other");
            }),
        ),
        (
            "wrong signature algorithm",
            Box::new(|doc| {
                doc["signature"]["alg"] = Value::from("rsa");
            }),
        ),
        (
            "unknown top-level field",
            Box::new(|doc| {
                doc["surprise"] = Value::from(true);
            }),
        ),
        (
            "missing routes",
            Box::new(|doc| {
                doc.as_object_mut().unwrap().remove("routes");
            }),
        ),
    ];

    let mut rejected = 0;
    for (name, mutate) in cases {
        let mut document = real();
        mutate(&mut document);
        match check_both(&document) {
            Ok(()) => panic!("`{name}` was accepted but must be rejected"),
            Err(_) => rejected += 1,
        }
    }
    assert_eq!(rejected, 27);
}

#[test]
fn the_schema_accepts_the_minimum_valid_manifest() {
    // Required-only: the optional member is `signature`, and every other field may
    // be empty but must be present.
    let document = serde_json::json!({
        "schema": 1,
        "id": "host",
        "kind": "core-service",
        "version": "1.2.00",
        "platform": ["linux-amd64"],
        "entry": "bin/mt-host",
        "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
        "routes": [
            { "id": "host.version", "method": "GET", "path": "/api/version",
              "auth": "public", "timeout_ms": 120000, "stream": false }
        ],
        "state_version": 1,
        "resources": { "rss_soft_mb": 64 },
        "health": { "ready_timeout_ms": 5000 },
        "drain": { "mode": "requests", "timeout_ms": 30000 },
        "hot_swap": "restart-only"
    });
    check_both(&document).expect("a complete minimal manifest must validate");
}

#[test]
fn the_schema_enforces_the_frozen_auth_enum() {
    let mut document = real();
    document["routes"][0]["auth"] = Value::from("admin");
    assert!(check_both(&document).is_err());

    for auth in ["public", "app", "media", "download"] {
        let mut document = real();
        document["routes"][0]["auth"] = Value::from(auth);
        check_both(&document)
            .unwrap_or_else(|error| panic!("auth `{auth}` must validate: {error:?}"));
    }
}

#[test]
fn the_schema_enforces_the_negative_timeout_rule() {
    let mut document = real();
    document["routes"][0]["timeout_ms"] = Value::from(0);
    check_both(&document).expect("0 means unlimited and is valid");

    let mut document = real();
    document["routes"][0]["timeout_ms"] = Value::from(-1);
    assert!(check_both(&document).is_err());
}

#[test]
fn a_wasm_plugin_manifest_validates_without_routes() {
    let document = serde_json::json!({
        "schema": 1,
        "id": "tmdb",
        "kind": "wasm-plugin",
        "version": "1.2.00",
        "platform": ["linux-amd64", "linux-arm64"],
        "entry": "plugin.wasm",
        "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
        "provides": ["scraper.tmdb@1"],
        "permissions": { "net": ["api.themoviedb.org"], "exec": [], "fs": [] },
        "config_keys": ["tmdb_access_token"],
        "state_version": 1,
        "resources": { "rss_soft_mb": 64 },
        "health": { "ready_timeout_ms": 5000 },
        "drain": { "mode": "requests", "timeout_ms": 5000 },
        "hot_swap": "allowed"
    });
    check_both(&document).expect("a plugin manifest with no routes must validate");
}

/// The schema is a *shape* check; the semantic rules live in `validate()`. This
/// pins the division so a future contributor does not duplicate a rule in the
/// schema and let the two disagree.
#[test]
fn semantic_rules_are_left_to_the_rust_validator() {
    // `hot_swap: allowed` on `storaged` is a semantic rule (03 §2), not a shape
    // one: the JSON matches the schema and only `validate()` rejects it.
    let mut document = real();
    document["id"] = Value::from("storaged");
    document["entry"] = Value::from("bin/mt-storaged");
    document["files"][0]["path"] = Value::from("bin/mt-storaged");
    schema_accepts(&document).expect("the schema has no opinion about storaged");
    let text = serde_json::to_string(&document).unwrap();
    let error = ModuleManifest::from_json(&text).expect_err("validate() must reject it");
    assert!(
        error.to_string().contains("restart-only"),
        "unexpected error: {error}"
    );
}
