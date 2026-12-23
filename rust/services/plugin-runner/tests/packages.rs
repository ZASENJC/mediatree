//! Which plugins are accepted, and with which limits.

mod support;

use std::path::Path;
use std::sync::Arc;

use plugin_runner::{Manifest, ManifestError, PluginRunner};
use serde_json::{json, Value};
use support::{config, hello, Upstream};

fn manifest(changes: Value) -> Result<Manifest, ManifestError> {
    let mut manifest = json!({ "id": "p", "kind": "wasm-plugin", "entry": "p.wasm" });
    for (key, value) in changes.as_object().unwrap() {
        manifest[key] = value.clone();
    }
    Manifest::from_json(manifest.to_string().as_bytes())
}

#[tokio::test]
async fn a_plugin_that_cannot_serve_a_call_does_not_load() {
    for wasm in [&b"(component)"[..], b"(module)", b"not wasm"] {
        let mut config = config(Arc::new(Upstream::default()));
        config.wasm = wasm.to_vec();
        let error = PluginRunner::load(config).await.unwrap_err();
        assert_eq!(error.code(), "load", "{error}");
    }
    let mut config = config(Arc::new(Upstream::default()));
    config.manifest.resources.memory_bytes = 64 * 1024;
    let error = PluginRunner::load(config).await.unwrap_err();
    assert!(error.message().contains("内存超过上限"), "{error}");
}

#[tokio::test]
async fn a_manifest_cannot_raise_the_hosts_ceilings() {
    let mut config = config(Arc::new(Upstream::default()));
    config.manifest = manifest(json!({
        "cache": { "max_ttl_secs": u64::MAX },
        "net": {
            "min_interval_ms": u64::MAX,
            "timeout_ms": u64::MAX,
            "max_response_bytes": u64::MAX,
            "max_redirects": u32::MAX,
        },
        "resources": {
            "memory_bytes": u64::MAX,
            "call_timeout_ms": u64::MAX,
            "max_concurrency": u32::MAX,
        },
    }))
    .unwrap();
    assert_eq!(config.manifest.net.max_response_bytes, mt_net::MAX_BODY);
    assert_eq!(config.manifest.net.timeout_ms, 60_000);
    assert_eq!(config.manifest.net.max_redirects, 20);
    let effective = PluginRunner::load(config).await.unwrap().describe();
    assert_eq!(effective.memory_limit_bytes, 256 * 1024 * 1024);
    assert_eq!(effective.call_timeout_ms, 120_000);
    assert_eq!(effective.max_concurrency, 16);
    assert_eq!(effective.min_interval_ms, 60_000);
    assert_eq!(effective.max_cache_ttl_secs, 30 * 24 * 60 * 60);
}

#[test]
fn manifests_asking_for_the_wrong_things_are_refused() {
    let refused = |changes| manifest(changes).unwrap_err();
    assert_eq!(refused(json!({"schema": 2})), ManifestError::Schema(2));
    for id in ["", "../x", "a/b", "A", "1a", "a b", &"a".repeat(65)] {
        assert_eq!(refused(json!({"id": id})), ManifestError::Id(id.into()));
    }
    assert_eq!(
        refused(json!({"kind": "python"})),
        ManifestError::Kind("python".into())
    );
    for permissions in [json!({"fs": ["/"]}), json!({"exec": ["sh"]})] {
        let refusal = refused(json!({ "permissions": permissions }));
        assert_eq!(refusal, ManifestError::FsOrExec);
    }
    for host in ["https://a.example/", "com", "co.uk"] {
        let refusal = refused(json!({ "permissions": { "net": [host] } }));
        assert_eq!(refusal, ManifestError::NetHost(host.into()));
    }
    let undeclared = json!({ "permissions": { "net_from_config": ["k"] }, "config_keys": ["j"] });
    assert_eq!(
        refused(undeclared),
        ManifestError::NetFromConfig("k".into())
    );
    assert!(matches!(
        Manifest::from_json(b"{"),
        Err(ManifestError::Json(_))
    ));
}

#[test]
fn a_component_outside_the_plugin_directory_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let plugin = directory.path().join("plugin");
    std::fs::create_dir(&plugin).unwrap();
    std::fs::write(directory.path().join("outside.wasm"), "x").unwrap();
    std::os::unix::fs::symlink("../outside.wasm", plugin.join("link.wasm")).unwrap();
    std::fs::write(plugin.join("inside.wasm"), "x").unwrap();

    let open = |entry: &str| {
        let manifest = json!({ "id": "p", "entry": entry }).to_string();
        std::fs::write(plugin.join("plugin.json"), manifest).unwrap();
        Manifest::open(&plugin.join("plugin.json"), None)
    };
    assert_eq!(open("inside.wasm").unwrap().1, b"x");
    let absolute = directory.path().join("outside.wasm");
    for entry in [
        "../outside.wasm",
        "link.wasm",
        "missing.wasm",
        absolute.to_str().unwrap(),
    ] {
        let refusal = open(entry).unwrap_err();
        assert_eq!(refusal, ManifestError::Entry(entry.to_string()));
    }

    let (_, component) = hello();
    let missing = Manifest::open(Path::new("/nonexistent/plugin.json"), Some(&component));
    assert!(matches!(missing, Err(ManifestError::Read(_))));
}
