//! Unit tests for [`ModuleManifest`] and the `03-contracts.md` §2 rules.

use super::*;

/// The worked example from `03-contracts.md` §2, verbatim apart from the
/// ellipses for the hash and signature (which have to be real values to pass
/// validation).
pub const CATALOG_MANIFEST: &str = r#"{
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

fn catalog() -> ModuleManifest {
    ModuleManifest::from_json(CATALOG_MANIFEST).expect("the 03 section 2 example must be valid")
}

#[test]
fn the_specification_example_round_trips_byte_for_byte() {
    let manifest = catalog();
    let rendered = serde_json::to_string_pretty(&manifest).expect("serializable");
    let reparsed: ModuleManifest = serde_json::from_str(&rendered).expect("re-parsable");
    assert_eq!(reparsed, manifest);
    // And the compact form is stable, which is what the release signature covers.
    let compact = serde_json::to_string(&manifest).expect("serializable");
    let again: ModuleManifest = serde_json::from_str(&compact).expect("re-parsable");
    assert_eq!(serde_json::to_string(&again).unwrap(), compact);
}

#[test]
fn every_field_from_section_2_is_present_in_the_document() {
    // Guards against a field silently disappearing from the struct: the example
    // is the specification, so its key set is the contract's key set.
    let manifest = catalog();
    let value = serde_json::to_value(&manifest).expect("serializable");
    let object = value.as_object().expect("an object");
    for key in [
        "schema",
        "id",
        "kind",
        "version",
        "platform",
        "entry",
        "protocol",
        "provides",
        "requires",
        "routes",
        "events",
        "storage",
        "permissions",
        "config_keys",
        "state_version",
        "resources",
        "health",
        "drain",
        "hot_swap",
        "files",
        "signature",
    ] {
        assert!(object.contains_key(key), "manifest is missing `{key}`");
    }
}

#[test]
fn kind_spellings_match_the_contract() {
    for (kind, text) in [
        (ModuleKind::NativeModule, "native-module"),
        (ModuleKind::CoreService, "core-service"),
        (ModuleKind::WasmPlugin, "wasm-plugin"),
        (ModuleKind::FrontendFeature, "frontend-feature"),
        (ModuleKind::FrontendExtension, "frontend-extension"),
    ] {
        assert_eq!(kind.as_str(), text);
        assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{text}\""));
        let parsed: ModuleKind = serde_json::from_str(&format!("\"{text}\"")).unwrap();
        assert_eq!(parsed, kind);
    }
    assert!(ModuleKind::NativeModule.owns_routes());
    assert!(ModuleKind::CoreService.owns_routes());
    assert!(!ModuleKind::WasmPlugin.owns_routes());
    assert!(!ModuleKind::FrontendFeature.owns_routes());
    assert!(!ModuleKind::FrontendExtension.owns_routes());
}

#[test]
fn optionals_are_omitted_when_absent_not_nulled() {
    let mut manifest = catalog();
    manifest.signature = None;
    let rendered = serde_json::to_string(&manifest).unwrap();
    assert!(!rendered.contains("\"signature\""), "{rendered}");

    // `optional: false` on a requirement must not appear: §2's example only
    // writes it when it is true.
    let required = RequiredCapability::required("storage.write@1");
    assert_eq!(
        serde_json::to_string(&required).unwrap(),
        r#"{"cap":"storage.write@1"}"#
    );
    let optional = RequiredCapability::optional("artwork.serve@1");
    assert_eq!(
        serde_json::to_string(&optional).unwrap(),
        r#"{"cap":"artwork.serve@1","optional":true}"#
    );
}

#[test]
fn capability_syntax_is_name_at_major() {
    let parsed = Capability::parse("storage.write@1").expect("valid");
    assert_eq!(parsed.name, "storage.write");
    assert_eq!(parsed.major, 1);

    for bad in [
        "storage.write",
        "storage.write@",
        "@1",
        "Storage.Write@1",
        "storage.write@one",
        "storage..write@1",
        "storage.write@1.0",
        "",
        "_x@1",
        "x-y@1",
    ] {
        assert!(Capability::parse(bad).is_none(), "`{bad}` must be rejected");
    }
}

#[test]
fn required_capability_reads_its_parts() {
    let required = RequiredCapability::required("storage.write@2");
    assert_eq!(required.name(), "storage.write");
    assert_eq!(required.major(), Some(2));
    assert!(!required.optional);
}

#[test]
fn storage_grant_preserves_order_and_wildcards() {
    let manifest = catalog();
    let tables: Vec<&str> = manifest.read_grant().map(|(table, _)| table).collect();
    assert_eq!(tables, ["movies", "tags", "user_data", "library_settings"]);
    assert_eq!(
        manifest.storage.read.columns("movies"),
        Some(&["*".to_string()][..])
    );
    assert!(!manifest.storage.read.grants_table("categories"));
    assert!(!manifest.storage.read.is_empty());
    assert_eq!(manifest.storage.read.len(), 4);
}

#[test]
fn storage_wildcard_mixed_with_columns_is_rejected() {
    let mut manifest = catalog();
    manifest.storage.read = TableGrantMap::new([(
        "movies".to_string(),
        vec!["*".to_string(), "title".to_string()],
    )]);
    assert_eq!(
        manifest.validate(),
        Err(ManifestError::WildcardWithColumns {
            table: "movies".to_string()
        })
    );
}

#[test]
fn storage_empty_column_grant_is_rejected() {
    let mut manifest = catalog();
    manifest.storage.read = TableGrantMap::new([("movies".to_string(), Vec::new())]);
    assert_eq!(
        manifest.validate(),
        Err(ManifestError::EmptyColumnGrant {
            table: "movies".to_string()
        })
    );
}

#[test]
fn storage_command_prefixes_are_enforced() {
    let manifest = catalog();
    assert!(manifest.may_call_command("catalog.library_settings.save"));
    assert!(manifest.may_call_command("catalog.tags.add"));
    assert!(!manifest.may_call_command("metadata.apply_movie"));
    assert!(!manifest.may_call_command("user_state.save_progress"));
}

#[test]
fn exec_allowlist_matches_section_2() {
    let mut manifest = catalog();
    manifest.permissions.exec = vec!["ffmpeg".to_string(), "ffprobe".to_string()];
    assert!(manifest.validate().is_ok());
    assert!(manifest.may_exec("ffmpeg"));
    assert!(!manifest.may_exec("rm"));

    manifest.permissions.exec = vec!["rm".to_string()];
    assert_eq!(
        manifest.validate(),
        Err(ManifestError::DisallowedExec {
            program: "rm".to_string()
        })
    );
}

#[test]
fn net_entries_must_be_bare_hosts() {
    let mut manifest = catalog();
    for bad in ["https://api.themoviedb.org", "api.themoviedb.org/path", ""] {
        manifest.permissions.net = vec![bad.to_string()];
        assert!(
            matches!(
                manifest.validate(),
                Err(ManifestError::InvalidNetHost { .. })
            ),
            "`{bad}` must be rejected"
        );
    }
    manifest.permissions.net = vec!["api.themoviedb.org".to_string()];
    assert!(manifest.validate().is_ok());
    assert!(manifest.may_call_host("api.themoviedb.org"));
    assert!(!manifest.may_call_host("example.com"));
}

#[test]
fn sensitive_config_keys_are_not_reachable_through_a_wildcard() {
    let mut manifest = catalog();
    manifest.config_keys = vec![ConfigKey::new("*")];
    assert!(manifest.validate().is_ok(), "a bare wildcard is allowed");
    assert!(manifest.may_read_config("javdb_base_url"));
    // `03 section 2`: tmdb_access_token and auth_* must be listed explicitly.
    assert!(!manifest.may_read_config("tmdb_access_token"));
    assert!(!manifest.may_read_config("tmdb_api_key"));
    assert!(!manifest.may_read_config("auth_user"));
    assert!(!manifest.may_read_config("auth_pass"));

    // Listing a sensitive key next to a wildcard is the confusing combination
    // the rule forbids.
    manifest.config_keys = vec![ConfigKey::new("*"), ConfigKey::new("tmdb_access_token")];
    assert_eq!(
        manifest.validate(),
        Err(ManifestError::SensitiveConfigWildcard)
    );

    // Listed explicitly, without a wildcard, is the correct form.
    manifest.config_keys = vec![ConfigKey::new("tmdb_access_token")];
    assert!(manifest.validate().is_ok());
    assert!(manifest.may_read_config("tmdb_access_token"));
    assert!(!manifest.may_read_config("javdb_base_url"));

    for key in [
        "tmdb_access_token",
        "tmdb_api_key",
        "auth_user",
        "auth_password_hash",
    ] {
        assert!(ConfigKey::new(key).is_sensitive(), "{key}");
    }
    for key in ["media_root", "auth", "javdb_base_url"] {
        assert!(!ConfigKey::new(key).is_sensitive(), "{key}");
    }
}

#[test]
fn host_and_storaged_must_be_restart_only() {
    for id in ["host", "storaged"] {
        let mut manifest = catalog();
        manifest.id = id.to_string();
        assert_eq!(
            manifest.validate(),
            Err(ManifestError::HotSwapMustBeRestartOnly { id: id.to_string() }),
            "`{id}` must be restart-only"
        );
        manifest.hot_swap = HotSwap::RestartOnly;
        assert!(manifest.validate().is_ok());
    }
    // Any other module may allow hot swap.
    assert!(catalog().validate().is_ok());
}

#[test]
fn tasks_drain_is_limited_to_checkpointed_modules() {
    let mut manifest = catalog();
    manifest.drain.mode = DrainMode::Tasks;
    assert_eq!(
        manifest.validate(),
        Err(ManifestError::TasksDrainWithoutTaskKind)
    );
    for id in ["scan", "metadata", "backup", "updater"] {
        manifest.id = id.to_string();
        assert!(manifest.validate().is_ok(), "`{id}` may drain by tasks");
    }
}

#[test]
fn hot_swap_requires_an_equal_state_version() {
    let current = catalog();
    let mut next = catalog();
    assert!(current.can_hot_swap_to(&next), "identical manifests swap");

    next.state_version = current.state_version + 1;
    assert!(
        !current.can_hot_swap_to(&next),
        "03 section 2: a different state_version forbids hot swap"
    );

    let mut next = catalog();
    next.hot_swap = HotSwap::RestartOnly;
    assert!(!current.can_hot_swap_to(&next));

    let mut next = catalog();
    next.id = "other".to_string();
    assert!(!current.can_hot_swap_to(&next));

    // A new generation that drops a provided capability cannot be swapped in:
    // consumers bound to it would lose their provider.
    let mut next = catalog();
    next.provides = vec!["catalog.read@1".to_string()];
    assert!(!current.can_hot_swap_to(&next));
}

#[test]
fn schema_version_is_checked() {
    let mut manifest = catalog();
    manifest.schema = 2;
    assert_eq!(
        manifest.validate(),
        Err(ManifestError::UnsupportedSchema { found: 2 })
    );
}

#[test]
fn module_ids_must_be_safe_directory_names() {
    for bad in [
        "",
        "Catalog",
        "../catalog",
        "catalog/x",
        "-catalog",
        "ca talog",
    ] {
        let mut manifest = catalog();
        manifest.id = bad.to_string();
        assert!(
            matches!(manifest.validate(), Err(ManifestError::InvalidId { .. })),
            "`{bad}` must be rejected"
        );
    }
    for good in ["catalog", "user-state", "media_probe", "c2"] {
        let mut manifest = catalog();
        manifest.id = good.to_string();
        assert!(manifest.validate().is_ok(), "`{good}` must be accepted");
    }
}

#[test]
fn entry_and_file_paths_must_stay_inside_the_module() {
    for bad in ["/abs/path", "../escape", "a/../../b", "C:/x", ""] {
        let mut manifest = catalog();
        manifest.entry = bad.to_string();
        manifest.files.clear();
        assert!(
            matches!(manifest.validate(), Err(ManifestError::UnsafeEntry { .. })),
            "entry `{bad}` must be rejected"
        );
    }
    let mut manifest = catalog();
    manifest.files[0].path = "../../etc/passwd".to_string();
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::UnsafeFilePath { .. })
    ));
}

#[test]
fn file_hashes_must_be_sha256_and_cover_the_entry() {
    let mut manifest = catalog();
    manifest.files[0].sha256 = "ABC".to_string();
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::InvalidSha256 { .. })
    ));

    let mut manifest = catalog();
    manifest.files[0].sha256 = "A".repeat(64); // upper-case hex is not accepted
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::InvalidSha256 { .. })
    ));

    let mut manifest = catalog();
    manifest.files = vec![FileEntry {
        path: "bin/other".to_string(),
        sha256: "a".repeat(64),
    }];
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::EntryNotHashed { .. })
    ));
}

#[test]
fn only_ed25519_signatures_are_accepted() {
    let mut manifest = catalog();
    if let Some(signature) = manifest.signature.as_mut() {
        signature.alg = "rsa".to_string();
    }
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::UnsupportedSignatureAlgorithm { .. })
    ));
}

#[test]
fn protocol_range_and_sdk_are_pinned() {
    let mut manifest = catalog();
    manifest.protocol.contracts = ">=2.0.0, <3.0.0".to_string();
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::ContractRangeMismatch { .. })
    ));

    let mut manifest = catalog();
    manifest.protocol.sdk = "2".to_string();
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::SdkMismatch { .. })
    ));

    let protocol = Protocol::default();
    assert!(protocol.uses_uds());
    assert!(protocol.sdk_matches());
    assert!(protocol.contracts_match());
}

#[test]
fn kind_decides_whether_routes_are_expected() {
    // A plugin with routes is refused: it cannot serve HTTP.
    let mut manifest = catalog();
    manifest.kind = ModuleKind::WasmPlugin;
    assert_eq!(
        manifest.validate(),
        Err(ManifestError::KindHasNoRoutes {
            kind: ModuleKind::WasmPlugin
        })
    );

    // A module that owns routes in the contract must declare them.
    let mut manifest = catalog();
    manifest.routes.clear();
    assert_eq!(
        manifest.validate(),
        Err(ManifestError::KindNeedsRoutes {
            kind: ModuleKind::NativeModule
        })
    );

    // Unless the contract gives it none.
    manifest.id = "watcher".into();
    assert_eq!(manifest.validate(), Ok(()));
}

#[test]
fn provides_must_be_well_formed_and_unique() {
    let mut manifest = catalog();
    manifest.provides = vec!["catalog.read".to_string()];
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::InvalidCapability { .. })
    ));

    let mut manifest = catalog();
    manifest.provides = vec!["catalog.read@1".to_string(), "catalog.read@1".to_string()];
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::DuplicateProvide { .. })
    ));

    let mut manifest = catalog();
    manifest.provides = vec!["catalog.read@1".to_string()];
    manifest.requires = vec![RequiredCapability::required("catalog.read@1")];
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::SelfDependency { .. })
    ));

    let mut manifest = catalog();
    manifest.requires = vec![RequiredCapability::required("not a cap")];
    assert!(matches!(
        manifest.validate(),
        Err(ManifestError::InvalidCapability { .. })
    ));
}

#[test]
fn zero_rss_budget_is_rejected() {
    let mut manifest = catalog();
    manifest.resources.rss_soft_mb = 0;
    assert_eq!(manifest.validate(), Err(ManifestError::ZeroRssBudget));
}

#[test]
fn unknown_fields_are_rejected() {
    let text = CATALOG_MANIFEST.replace("\"schema\": 1,", "\"schema\": 1,\n  \"surprise\": true,");
    assert!(ModuleManifest::from_json(&text).is_err());
}

#[test]
fn platform_ids_are_reported_in_order() {
    let manifest = catalog();
    let ids: Vec<&str> = manifest.platform_ids().collect();
    assert_eq!(ids, ["linux-amd64", "linux-arm64"]);
    assert!(manifest.platform[0].is_linux_amd64());
    assert!(manifest.platform[1].is_linux_arm64());
    assert!(manifest.platform.iter().all(Platform::is_known));
    assert!(!Platform::new("linux-s390x").is_known());
}

#[test]
fn events_are_split_into_publish_and_subscribe() {
    let manifest = catalog();
    assert_eq!(manifest.events.publish.len(), 3);
    assert_eq!(manifest.events.subscribe, ["config.changed"]);
    assert!(!manifest.events.is_empty());
    assert!(EventSubscriptions::default().is_empty());
}

#[test]
fn drain_and_health_defaults_match_the_specification() {
    let drain = Drain::default();
    assert_eq!(drain.mode, DrainMode::Requests);
    assert_eq!(drain.timeout_ms, 30_000);
    let health = Health::default();
    assert_eq!(health.ready_timeout_ms, 10_000);
    let resources = Resources::default();
    assert_eq!(resources.rss_soft_mb, 128);

    assert_eq!(DrainMode::Requests.as_str(), "requests");
    assert_eq!(DrainMode::Tasks.as_str(), "tasks");
    assert_eq!(HotSwap::Allowed.as_str(), "allowed");
    assert_eq!(HotSwap::RestartOnly.as_str(), "restart-only");
}

#[test]
fn fs_permissions_record_their_mode() {
    let manifest = catalog();
    assert!(manifest.permissions.fs[0].is_read_only());
    assert_eq!(manifest.permissions.fs[0].path, "$MEDIA_ROOT");
}

#[test]
fn error_messages_name_the_broken_rule() {
    let error = ManifestError::HotSwapMustBeRestartOnly {
        id: "host".to_string(),
    };
    let text = error.to_string();
    assert!(text.contains("host"), "{text}");
    assert!(text.contains("restart-only"), "{text}");
    // The error implements `std::error::Error` so the host can use `?`.
    let _: &dyn std::error::Error = &error;
}
