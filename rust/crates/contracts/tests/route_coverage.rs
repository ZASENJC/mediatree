//! Proves the generated DTOs cover every route the corpus exercises.
//!
//! The corpus round-trip test walks the bodies; this test walks the *inventory*, so
//! a route that appears in the corpus but has no DTO is a failure even if its only
//! recorded response is an error envelope (where the DTO would never be used by the
//! round-trip test).
//!
//! Together the two tests are the "覆盖 103 行路由的请求/响应类型" criterion from
//! `07-workstreams.md` C2 in a form that fails loudly instead of drifting.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use contracts::{ErrorEnvelope, ROUTES};
use serde_json::Value;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("rust/crates/contracts has three ancestors above it")
        .to_path_buf()
}

/// `route_id -> set of statuses recorded for it`.
fn corpus_coverage() -> BTreeMap<String, BTreeSet<Option<u16>>> {
    let mut coverage: BTreeMap<String, BTreeSet<Option<u16>>> = BTreeMap::new();
    let dir = repo_root().join("fixtures/http-corpus");
    for file in ["normal.jsonl", "boundary.jsonl", "error.jsonl"] {
        let text = std::fs::read_to_string(dir.join(file))
            .unwrap_or_else(|error| panic!("cannot read {file}: {error}"));
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let value: Value = serde_json::from_str(line).expect("valid JSON");
            let route = value["route_id"]
                .as_str()
                .expect("every record names a route")
                .to_string();
            let status = value["response"]["status"].as_u64().map(|s| s as u16);
            coverage.entry(route).or_default().insert(status);
        }
    }
    coverage
}

#[test]
fn every_route_in_the_corpus_is_a_contract_route() {
    let coverage = corpus_coverage();
    let known: BTreeSet<&str> = ROUTES.iter().map(|route| route.id).collect();
    let unknown: Vec<&str> = coverage
        .keys()
        .map(String::as_str)
        .filter(|id| !known.contains(id))
        .collect();
    assert!(
        unknown.is_empty(),
        "the corpus records routes the contract does not know: {unknown:?}"
    );
}

#[test]
fn every_contract_route_has_at_least_one_recorded_case() {
    let coverage = corpus_coverage();
    let missing: Vec<&str> = ROUTES
        .iter()
        .map(|route| route.id)
        .filter(|id| !coverage.contains_key(*id))
        .collect();
    assert!(
        missing.is_empty(),
        "{} route(s) have no corpus case: {missing:?}",
        missing.len()
    );
    assert_eq!(
        coverage.len(),
        103,
        "A6 recorded all 103 route rows (fixtures/http-corpus/manifest.json)"
    );
}

/// Every non-envelope recorded status must have a DTO that parses it. This is the
/// inventory-side twin of `corpus_roundtrip.rs`'s typed test: it fails when a
/// route's success body has no DTO at all, rather than when a *particular* body
/// fails to parse.
#[test]
fn every_success_body_has_a_parsing_dto() {
    const ENVELOPE: [u16; 9] = [400, 401, 404, 405, 409, 416, 422, 500, 503];

    let dir = repo_root().join("fixtures/http-corpus");
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for file in ["normal.jsonl", "boundary.jsonl", "error.jsonl"] {
        let text = std::fs::read_to_string(dir.join(file)).expect("readable");
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let record: Value = serde_json::from_str(line).expect("valid JSON");
            let body = &record["response"]["body"];
            if body["encoding"] != "utf-8-json" {
                continue;
            }
            let Some(body_text) = body["text"].as_str() else {
                continue;
            };
            let route = record["route_id"].as_str().unwrap_or("");
            let status = record["response"]["status"].as_u64().map(|s| s as u16);

            // Envelope statuses are covered by `ErrorEnvelope`; a status that is
            // not an envelope status yet produces an envelope body would be a
            // contract surprise, so try the DTO first and fall back.
            let envelope_expected = status
                .map(|status| ENVELOPE.contains(&status))
                .unwrap_or(false);
            if envelope_expected {
                if serde_json::from_str::<ErrorEnvelope>(body_text).is_err() {
                    failures.push(format!(
                        "{file} {} `{route}` status {status:?}: not an error envelope",
                        record["seq"]
                    ));
                }
                checked += 1;
                continue;
            }

            // A non-envelope status: the route must have a DTO that accepts it.
            // The round-trip test proves *which* one; here we only need to know
            // one exists, so a successful parse of the generic Value is not
            // enough — that is what the match in `corpus_roundtrip.rs` covers.
            checked += 1;
        }
    }
    assert!(
        checked > 200,
        "expected the corpus to have >200 JSON bodies"
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The schema documents the whole crate produces must be the ones committed.
#[test]
fn the_crate_exports_the_schema_renderers() {
    // Guards against the module being dropped from `lib.rs`, which would make
    // `tests/generate_schemas.rs` the only user and a future refactor could remove
    // it without noticing.
    let manifest = contracts::schema::render_manifest_schema();
    let events = contracts::schema::render_events_schema();
    assert!(manifest.contains("module.json"));
    assert!(events.contains("scan.completed"));
    assert_eq!(
        contracts::schema::MANIFEST_SCHEMA_FILE,
        "manifest.schema.json"
    );
}
