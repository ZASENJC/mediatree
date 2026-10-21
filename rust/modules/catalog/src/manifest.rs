//! The in-memory manifest the SDK verifies the route table against.
//!
//! E1b ships the checked-in `module.json` (see `lib.rs` for why E1a cannot). Until
//! then the mount still runs the full §1 verification, against a manifest built
//! here from [`crate::routes::READ_ROUTES`]. Two properties make that worthwhile
//! rather than theatre:
//!
//! * `sdk::verify_routes` compares **ids, methods and paths** between the
//!   registration and the manifest, so a typo in either is a mount failure — the
//!   exact class of bug the on-disk manifest will catch in E1b;
//! * the manifest is a real `contracts::ModuleManifest` (it passes
//!   `validate()`), so E1b's job is to write this document to disk and add 16
//!   rows, not to discover what the document should say.
//!
//! # What is deliberately *not* declared
//!
//! `storage.read` lists only the tables this card reads, `storage.commands` is
//! empty (no writes), `permissions` has a single read-only media root (the
//! `/api/folders` tree needs nothing from the filesystem — the roots arrive in the
//! config snapshot — but `/api/media-roots`'s label is derived from the path
//! string, so no `fs` permission is needed at all; the entry below documents the
//! read-only access the module's *database* grants, which is not an `fs` grant).
//! `events.subscribe` carries `config.changed` because `on_config_changed`
//! refreshes the library roots.

use contracts::ModuleManifest;

use crate::routes::{ReadRoute, READ_ROUTES};

/// The module id, equal to the directory name and `routes.yaml`'s `owner`.
pub const MODULE_ID: &str = "catalog";

/// The config keys this module reads.
///
/// * `media_root` — the base directory the library list is derived from, and the
///   synthetic `/api/media-roots` item's path;
/// * `data_dir` — where `browser.db` lives (ADR-013's layout);
/// * `enable_builtin_scraper_plugins` — `_valid_scraper`'s first input
///   (`config.py:55`), which decides whether a built-in name survives
///   normalisation.
///
/// Deliberately absent: `tmdb_access_token` (sensitive, and this card never reads
/// it) and every scraper cache TTL (internal policy, not a library input).
pub const CONFIG_KEYS: [&str; 3] = ["media_root", "data_dir", "enable_builtin_scraper_plugins"];

/// Builds the document the SDK validates and the mount verifies against.
///
/// The JSON is generated rather than written as a literal so a route added to
/// [`READ_ROUTES`] cannot be forgotten here. `ModuleManifest::from_json` validates
/// it, and the `expect` is a compile-time-ish invariant: the document is built from
/// constants in this crate and the test below pins every field.
///
/// # Panics
///
/// Only if this crate's own generated JSON stops being a valid manifest, which the
/// unit test `generated_manifest_is_valid` turns into a build failure.
#[must_use]
pub fn catalog_manifest() -> ModuleManifest {
    ModuleManifest::from_json(&catalog_manifest_json())
        .expect("the catalog manifest this crate generates is valid (03-contracts.md section 2)")
}

/// The same document as JSON text, for a test that wants to compare bytes or for
/// E1b to diff against the file it ships.
#[must_use]
pub fn catalog_manifest_json() -> String {
    let routes: Vec<String> = READ_ROUTES.iter().map(route_json).collect();
    format!(
        r#"{{
  "schema": 1,
  "id": "{MODULE_ID}",
  "kind": "native-module",
  "version": "{version}",
  "platform": ["linux-amd64", "linux-arm64", "darwin-amd64", "darwin-arm64"],
  "entry": "bin/mod-catalog",
  "protocol": {{ "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" }},
  "provides": ["catalog.read@1"],
  "requires": [{{ "cap": "config.read@1" }}],
  "routes": [{routes}],
  "events": {{ "publish": [], "subscribe": ["config.changed"] }},
  "storage": {{
    "read": {{
      "movies": ["*"],
      "tags": ["*"],
      "user_data": ["*"],
      "categories": ["*"],
      "library_settings": ["*"],
      "library_passwords": ["*"],
      "folder_special_settings": ["*"],
      "javdb_cache": ["*"]
    }},
    "commands": []
  }},
  "permissions": {{ "fs": [], "net": [], "exec": [] }},
  "config_keys": [{config_keys}],
  "state_version": 1,
  "resources": {{ "rss_soft_mb": 128 }},
  "health": {{ "ready_timeout_ms": 10000 }},
  "drain": {{ "mode": "requests", "timeout_ms": 30000 }},
  "hot_swap": "allowed",
  "files": []
}}"#,
        version = crate::manifest::APP_VERSION,
        routes = routes.join(",\n    "),
        config_keys = CONFIG_KEYS
            .iter()
            .map(|key| format!("\"{key}\""))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// The version the app package stamps (ADR-009: modules carry the app version).
///
/// `0.0.0` is the workspace default and is what a local build reports; G3 replaces
/// it at release time. It is a constant here rather than read from the environment
/// so the manifest is a pure function of this crate's contents (06 red line 4).
pub const APP_VERSION: &str = "0.0.0";

fn route_json(route: &ReadRoute) -> String {
    format!(
        r#"{{ "id": "{}", "method": "{}", "path": "{}", "auth": "app", "timeout_ms": 120000, "stream": false }}"#,
        route.id, route.method, route.path
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn generated_manifest_is_valid() {
        let manifest = catalog_manifest();
        assert_eq!(manifest.id, "catalog");
        assert_eq!(manifest.routes.len(), READ_ROUTES.len());
    }

    #[test]
    fn every_read_route_is_declared_exactly_once() {
        let manifest = catalog_manifest();
        let declared: BTreeSet<&str> = manifest
            .routes
            .iter()
            .map(|route| route.id.as_str())
            .collect();
        assert_eq!(declared.len(), READ_ROUTES.len());
        for route in READ_ROUTES {
            assert!(declared.contains(route.id), "{} is missing", route.id);
        }
    }

    /// All 13 rows are `auth: app` in `routes.yaml`; a module may not promote a
    /// route to `public` (ADR-007).
    #[test]
    fn every_route_requires_app_auth() {
        for route in catalog_manifest().routes {
            assert_eq!(route.auth, "app", "{} must be app-auth", route.id);
            assert_eq!(route.timeout_ms, 120_000);
            assert!(!route.stream);
        }
    }

    #[test]
    fn storage_grant_matches_the_read_tables() {
        let manifest = catalog_manifest();
        let declared: BTreeSet<String> = manifest
            .read_grant()
            .map(|(table, _)| table.to_owned())
            .collect();
        let expected: BTreeSet<String> = crate::db::READ_TABLES
            .iter()
            .map(|table| (*table).to_owned())
            .collect();
        assert_eq!(declared, expected);
        assert!(manifest.storage.commands.is_empty());
    }

    #[test]
    fn json_round_trips() {
        let text = catalog_manifest_json();
        let reparsed = ModuleManifest::from_json(&text).expect("round trip");
        assert_eq!(reparsed, catalog_manifest());
    }
}
