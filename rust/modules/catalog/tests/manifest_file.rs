//! The shipped `module.json` must describe the code, not a memory of it.
//!
//! # Why a byte-for-byte comparison and not a parsed one
//!
//! Three checkers read this file, and each reads a different thing:
//!
//! * `cargo xtask check-routes` compares `routes[]` against `contracts/routes.yaml` in
//!   both directions (method and path), so a missing or extra row is a finding;
//! * `services/host/src/hotswap/staging.rs`'s `check_routes` additionally compares
//!   `auth`, `timeout_ms` and `stream`, so a manifest that guessed a timeout is refused
//!   even when the route set is right;
//! * `sdk::verify_routes` compares the *registered* handlers against
//!   `ModuleManifest::from_json` of this document at mount time.
//!
//! A parsed comparison (route sets equal, fields equal) would leave formatting free to
//! drift; a byte comparison makes `module.json` a build artefact of
//! [`catalog::manifest::catalog_manifest_json`], which is what the crate actually mounts.
//! The alternative — hand-editing the file — is exactly how a manifest and its code
//! diverge while every checker stays green.

use std::path::{Path, PathBuf};

fn module_json_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("module.json")
}

#[test]
fn the_shipped_manifest_is_the_generated_document() {
    let shipped = std::fs::read_to_string(module_json_path())
        .expect("rust/modules/catalog/module.json must be committed next to the crate");
    let generated = catalog::manifest::catalog_manifest_json();
    assert_eq!(
        shipped, generated,
        "module.json drifted from manifest::catalog_manifest_json(); regenerate it with \
         `cargo run -p catalog --example dump_manifest > modules/catalog/module.json`"
    );
}

#[test]
fn the_shipped_manifest_declares_the_contract_total() {
    let manifest = catalog::manifest::catalog_manifest();
    assert_eq!(manifest.routes.len(), 29);
    assert_eq!(manifest.routes.len(), catalog::routes::CONTRACT_ROUTE_COUNT);
    assert_eq!(manifest.id, "catalog");
    assert_eq!(manifest.kind.as_str(), "native-module");
    assert_eq!(manifest.entry, "bin/mod-catalog");
    // ADR-009: a module carries the app version, not a version of its own.
    assert_eq!(manifest.version, "0.0.0");
    // `02-architecture.md` §2.2: catalog *provides* both halves and *requires* the
    // storage write capability, because every write goes through storaged.
    assert!(manifest.provides.iter().any(|cap| cap == "catalog.read@1"));
    assert!(manifest.provides.iter().any(|cap| cap == "catalog.write@1"));
    assert!(manifest
        .requires
        .iter()
        .any(|required| required.cap == "storage.write@1"));
}

/// The write paths this crate implements are exactly the ones the manifest grants.
#[test]
fn every_write_route_has_a_granted_command() {
    let manifest = catalog::manifest::catalog_manifest();
    for route in catalog::routes::WRITE_ROUTES {
        assert!(
            manifest.may_call_command("catalog."),
            "`{}` needs the `catalog.*` command grant",
            route.id
        );
    }
    // The lease commands are `storaged`-owned and separately granted.
    assert!(manifest.may_call_command("lease.acquire"));
    assert!(manifest.may_call_command("lease.release"));
}
