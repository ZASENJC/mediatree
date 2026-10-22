//! The module manifest: the in-memory document the SDK verifies against, plus the
//! `module.json` shipped next to the binary.
//!
//! # Two consumers, one source
//!
//! [`catalog_manifest_json`] renders the document from [`crate::routes::ROUTES`], so a
//! route added to that table cannot be forgotten here. Two consumers read it:
//!
//! * `sdk::verify_routes` (03-contracts.md §1) compares the registered handlers against
//!   the manifest it parses at mount time — a missing row is a mount failure, not a 404
//!   in production;
//! * `cargo xtask check-routes` reads the **file on disk** and compares it with
//!   `contracts/routes.yaml` in both directions, so a row the contract assigns to
//!   `catalog` and the manifest omits is a build failure.
//!
//! `tests/manifest_file.rs` closes the loop: it asserts that
//! `rust/modules/catalog/module.json` is byte-identical to [`catalog_manifest_json`],
//! which is the only way the on-disk file can be guaranteed to describe the code that is
//! actually mounted.
//!
//! # Why the routes carry `timeout_ms: 120000` and `stream: false`
//!
//! Both are contract values: every catalog row is `timeout_ms: 120000` and
//! `stream: false` in `contracts/routes.yaml`, and
//! `services/host/src/hotswap/staging.rs`'s `check_routes` compares them field by field —
//! a manifest that guessed `0` for "no timeout" would be refused by the hot-swap engine
//! even though `cargo xtask check-routes` (which compares method and path) accepted it.
//!
//! # What is deliberately *not* declared
//!
//! `permissions.fs` / `.net` / `.exec` stay empty: the root list arrives in the config
//! snapshot, `/api/media-roots`' label is derived from the path string, and no catalog
//! route spawns a process or makes an outbound call. `admin.*` is granted because
//! `catalog.folder.delete` needs `lease.*` and a future maintenance window is a
//! `storaged`-owned surface; the narrow `catalog.*` prefix is what bounds the column
//! group (ADR-006).

use contracts::ModuleManifest;

use crate::routes::{Route, ROUTES};

/// The module id, equal to the directory name and `routes.yaml`'s `owner`.
pub const MODULE_ID: &str = "catalog";

/// The config keys this module reads.
///
/// * `media_root` — the base directory the library list is derived from, and the
///   synthetic `/api/media-roots` item's path;
/// * `data_dir` — where `browser.db` lives (ADR-013's layout);
/// * `enable_builtin_scraper_plugins` — `_valid_scraper`'s first input (`config.py:55`),
///   which decides whether a built-in name survives normalisation.
///
/// Deliberately absent: `tmdb_access_token` (sensitive; the write path forwards it to
/// storaged rather than reading it) and every scraper cache TTL (internal policy, not a
/// library input).
pub const CONFIG_KEYS: [&str; 3] = ["media_root", "data_dir", "enable_builtin_scraper_plugins"];

/// The `storage.read` grant: every table the read path touches.
///
/// It is [`crate::db::READ_TABLES`], and the builder below iterates it, so the grant, the
/// authorizer and the status file cannot disagree.
pub const READ_TABLES: [&str; 8] = crate::db::READ_TABLES;

/// The `storage.commands` grant: every storaged command prefix this module calls.
///
/// `catalog.*` covers all sixteen write commands, and `lease.*` is separate because
/// `03 §4.1` makes leases a `storaged`-owned surface rather than a column group —
/// `catalog.folder.delete` cannot be implemented without acquiring one.
pub const COMMAND_GRANTS: [&str; 2] = ["catalog.*", "lease.*"];

/// Builds the document the SDK validates and the mount verifies against.
///
/// # Panics
///
/// Only if this crate's own generated JSON stops being a valid manifest, which the unit
/// test `generated_manifest_is_valid` turns into a build failure.
#[must_use]
pub fn catalog_manifest() -> ModuleManifest {
    ModuleManifest::from_json(&catalog_manifest_json())
        .expect("the catalog manifest this crate generates is valid (03-contracts.md section 2)")
}

/// The same document as JSON text: what `module.json` must contain.
///
/// Hand-formatted rather than `serde_json::to_string_pretty` so the file's shape is a
/// reviewed decision instead of a serialiser's. Field order follows 03 §2's example.
#[must_use]
pub fn catalog_manifest_json() -> String {
    let routes: Vec<String> = ROUTES.iter().map(route_json).collect();
    let read_grant: Vec<String> = READ_TABLES
        .iter()
        .map(|table| format!("      \"{table}\": [\"*\"]"))
        .collect();
    let commands: Vec<String> = COMMAND_GRANTS
        .iter()
        .map(|command| format!("\"{command}\""))
        .collect();
    let config_keys: Vec<String> = CONFIG_KEYS.iter().map(|key| format!("\"{key}\"")).collect();
    format!(
        r#"{{
  "schema": 1,
  "id": "{MODULE_ID}",
  "kind": "native-module",
  "version": "{version}",
  "platform": ["linux-amd64", "linux-arm64", "darwin-amd64", "darwin-arm64"],
  "entry": "bin/mod-catalog",
  "protocol": {{ "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" }},
  "provides": ["catalog.read@1", "catalog.write@1"],
  "requires": [
    {{ "cap": "config.read@1" }},
    {{ "cap": "storage.write@1" }}
  ],
  "routes": [
    {routes}
  ],
  "events": {{ "publish": ["setup.completed", "library.settings_changed"], "subscribe": ["config.changed"] }},
  "storage": {{
    "read": {{
{read_grant}
    }},
    "commands": [{commands}]
  }},
  "permissions": {{ "fs": [], "net": [], "exec": [] }},
  "config_keys": [{config_keys}],
  "state_version": 1,
  "resources": {{ "rss_soft_mb": 128 }},
  "health": {{ "ready_timeout_ms": 10000 }},
  "drain": {{ "mode": "requests", "timeout_ms": 30000 }},
  "hot_swap": "allowed",
  "files": []
}}
"#,
        version = APP_VERSION,
        routes = routes.join(",\n    "),
        read_grant = read_grant.join(",\n"),
        commands = commands.join(", "),
        config_keys = config_keys.join(", "),
    )
}

/// The version the app package stamps (ADR-009: modules carry the app version).
///
/// `0.0.0` is the workspace default and is what a local build reports; G3 replaces it at
/// release time. It is a constant here rather than read from the environment so the
/// manifest is a pure function of this crate's contents (06 red line 4).
pub const APP_VERSION: &str = "0.0.0";

fn route_json(route: &Route) -> String {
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
        assert_eq!(manifest.routes.len(), ROUTES.len());
        assert_eq!(manifest.routes.len(), 29);
    }

    #[test]
    fn every_route_is_declared_exactly_once() {
        let manifest = catalog_manifest();
        let declared: BTreeSet<&str> = manifest
            .routes
            .iter()
            .map(|route| route.id.as_str())
            .collect();
        assert_eq!(declared.len(), ROUTES.len());
        for route in ROUTES {
            assert!(declared.contains(route.id), "{} is missing", route.id);
        }
    }

    /// All 29 rows are `auth: app` in `routes.yaml`; a module may not promote a route to
    /// `public` (ADR-007).
    #[test]
    fn every_route_requires_app_auth() {
        for route in catalog_manifest().routes {
            assert_eq!(route.auth, "app", "{} must be app-auth", route.id);
            assert_eq!(route.timeout_ms, 120_000, "{} timeout", route.id);
            assert!(!route.stream, "{} must not be streamed", route.id);
        }
    }

    #[test]
    fn storage_grant_matches_the_tables_and_commands() {
        let manifest = catalog_manifest();
        let declared: BTreeSet<String> = manifest
            .read_grant()
            .map(|(table, _)| table.to_owned())
            .collect();
        let expected: BTreeSet<String> = READ_TABLES
            .iter()
            .map(|table| (*table).to_owned())
            .collect();
        assert_eq!(declared, expected);
        for grant in COMMAND_GRANTS {
            assert!(
                manifest.may_call_command(grant.trim_end_matches(".*")),
                "manifest must grant `{grant}`"
            );
        }
        // The one command the module genuinely cannot work without.
        assert!(manifest.may_call_command("catalog.folder.delete"));
        assert!(manifest.may_call_command("lease.acquire"));
        // And it must not have been handed another column group by accident.
        assert!(!manifest.may_call_command("scan.upsert_movies"));
        assert!(!manifest.may_call_command("metadata.apply_scraped"));
        assert!(!manifest.may_call_command("admin.restore"));
    }

    #[test]
    fn the_manifest_announces_the_events_it_publishes() {
        let manifest = catalog_manifest();
        assert_eq!(
            manifest.events.publish,
            ["setup.completed", "library.settings_changed"]
        );
        assert_eq!(manifest.events.subscribe, ["config.changed"]);
    }

    #[test]
    fn json_round_trips() {
        let text = catalog_manifest_json();
        let reparsed = ModuleManifest::from_json(&text).expect("round trip");
        assert_eq!(reparsed, catalog_manifest());
    }
}
