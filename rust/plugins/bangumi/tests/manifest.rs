//! `plugin.json` must be a manifest E6's `plugin-runner` actually accepts.
//!
//! The runner owns the schema (`rust/services/plugin-runner/src/manifest.rs`), and this
//! card may not depend on that crate (red line 2: a plugin depends only on the contract
//! crates and the `mt-*` libraries). So the checks are restated here against the
//! documented rules, and each one names the runner rule it mirrors. A manifest the host
//! rejects would make the plugin unloadable while every unit test stayed green, which is
//! exactly the failure this file exists to prevent.

use plugin_bangumi::api::{ACCEPT, CACHE_TTL_SECS, HTTP_TIMEOUT_MS, SEARCH_HOSTS, USER_AGENT};
use serde_json::Value;
use std::path::Path;

fn manifest() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text).expect("plugin.json is valid JSON")
}

#[test]
fn the_manifest_passes_the_runners_validation_rules() {
    let manifest = manifest();

    // `Manifest::validate`: schema, id, entry, kind, permissions.
    assert_eq!(manifest["schema"], 1, "only schema=1 is understood");
    assert_eq!(manifest["id"], "bangumi");
    assert_eq!(manifest["kind"], "wasm-plugin", "a Wasm plugin, not native");
    let entry = manifest["entry"].as_str().expect("entry");
    assert!(!entry.is_empty());
    // `ManifestError::EscapingEntry`: no `..`, no absolute path, no backslash.
    assert!(!entry.contains(".."));
    assert!(!entry.starts_with('/'));
    assert!(!entry.contains('\\'));
    assert!(
        entry.ends_with(".wasm"),
        "the entry is the compiled component"
    );

    // `ManifestError::DeclaredFsOrExec`: ADR-008 gives a Wasm plugin no filesystem or
    // process import, so those grants must be absent or empty.
    let permissions = &manifest["permissions"];
    for capability in ["fs", "exec"] {
        match permissions.get(capability) {
            None => {}
            Some(value) => assert_eq!(
                value.as_array().map(Vec::len),
                Some(0),
                "{capability} must not be granted"
            ),
        }
    }

    // `ManifestError::EmptyNetHost`: every host must normalise to something.
    let net: Vec<String> = permissions["net"]
        .as_array()
        .expect("net is an array")
        .iter()
        .map(|item| item.as_str().expect("host string").to_string())
        .collect();
    assert_eq!(
        net, SEARCH_HOSTS,
        "the allowlist is exactly the hosts `src/api.rs` requests"
    );
    for host in &net {
        assert!(!host.trim().is_empty());
        assert!(
            !host.contains('/') && !host.contains(':'),
            "the runner parses hosts, not URLs: {host}"
        );
    }
}

#[test]
fn the_net_allowlist_covers_every_host_the_plugin_requests() {
    // The only URLs the plugin builds are these two builders, so checking them is
    // equivalent to checking every request the code can issue.
    let manifest = manifest();
    let allowed: Vec<String> = manifest["permissions"]["net"]
        .as_array()
        .expect("net")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect();
    for url in [
        plugin_bangumi::api::search_url("攻壳机动队", None),
        plugin_bangumi::api::search_url("x", Some("6")),
        plugin_bangumi::api::detail_url("8"),
    ] {
        let host = url
            .strip_prefix("https://")
            .expect("https")
            .split('/')
            .next()
            .expect("host");
        assert!(
            allowed.iter().any(|entry| entry == host),
            "{host} must be in permissions.net"
        );
    }
    // `bgm.tv` itself is never in the allowlist: Q7 says it is display-only, so
    // granting it would silently widen the plugin's reach. `api.bgm.tv` contains the
    // substring, hence the exact-host comparison.
    assert!(
        !allowed
            .iter()
            .any(|entry| entry == "bgm.tv" || entry == "bangumi.tv" || entry == "img.bgm.tv"),
        "bgm.tv / bangumi.tv must not be reachable: {allowed:?}"
    );
}

#[test]
fn cache_and_net_policies_match_the_internal_policy_values() {
    let manifest = manifest();
    // `bangumi_cache_hours` = 168 h = 604800 s (`constants.json.effective`), and the
    // host truncates a caller TTL to this value (03-contracts.md §8).
    assert_eq!(
        manifest["cache"]["max_ttl_secs"].as_u64(),
        Some(u64::from(CACHE_TTL_SECS))
    );
    // `scraper_http_timeout` = 10 s; the host clamps the per-request budget to it.
    assert_eq!(
        manifest["net"]["timeout_ms"].as_u64(),
        Some(u64::from(HTTP_TIMEOUT_MS))
    );
    // Bangumi has no request-interval policy (only Javdatabase does, at 3000 ms).
    assert_eq!(manifest["net"]["min_interval_ms"].as_u64(), Some(0));
    // The 8 MiB body cap is the host's default (02-architecture.md section 7).
    assert_eq!(
        manifest["net"]["max_response_bytes"].as_u64(),
        Some(8 * 1024 * 1024)
    );
    // No config keys: Bangumi needs no credentials and no user-tunable value
    // (`requires_api_key: false`; `javdb_base_url` is Javdatabase-only).
    assert_eq!(manifest["config_keys"].as_array().map(Vec::len), Some(0));
}

#[test]
fn the_headers_the_plugin_sends_are_recorded_constants() {
    // These are what the A7 recordings were made with; changing either could change
    // what the upstream returns (Bangumi does not branch on UA today, but the golden
    // `constants.json.headers` pins both).
    assert_eq!(USER_AGENT, "MediaTree/1.5 (https://github.com/mediatree)");
    assert_eq!(ACCEPT, "application/json");
}

/// The crate must not contain a *second* implementation of SQL or process spawning: a
/// plugin that could reach SQLite would violate red line 3, and one that could spawn a
/// process would violate red line 5. Neither is expressible over WIT, so the check is
/// that the dependency list stays empty of those crates.
#[test]
fn the_dependency_list_has_no_storage_or_process_crates() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let text = std::fs::read_to_string(&path).expect("readable");
    // Only the `[dependencies]`/`[dev-dependencies]` sections are inspected: the
    // manifest's comments explain *why* these crates are absent, and a comment that
    // names a forbidden crate is documentation, not a dependency.
    let dependency_lines: Vec<&str> = {
        let mut inside = false;
        let mut lines = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                inside = trimmed.starts_with("[dependencies")
                    || trimmed.starts_with("[dev-dependencies")
                    || trimmed.starts_with("[target.");
                continue;
            }
            if inside && !trimmed.is_empty() && !trimmed.starts_with('#') {
                lines.push(trimmed);
            }
        }
        lines
    };
    for forbidden in [
        "rusqlite",
        "libsqlite3-sys",
        "tokio",
        "reqwest",
        "std::process",
        "mt-store",
    ] {
        assert!(
            !dependency_lines.iter().any(|line| line.contains(forbidden)),
            "`{forbidden}` must not be a dependency: a plugin has no database, process \
             or socket capability (ADR-008, red lines 3 and 5)"
        );
    }
    // `regex` is the engine ADR-004 mandates; `fancy-regex` is forbidden.
    assert!(!dependency_lines
        .iter()
        .any(|line| line.contains("fancy-regex")));
}
