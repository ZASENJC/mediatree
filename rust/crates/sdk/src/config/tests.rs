use super::*;

fn values(pairs: &[(&str, serde_json::Value)]) -> serde_json::Map<String, serde_json::Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

#[test]
fn both_supported_document_shapes_decode() {
    let wrapped = br#"{"version":3,"config":{"a":1,"b":"x"}}"#;
    let (version, values) = ConfigDocument::parse(wrapped)
        .expect("wrapped shape")
        .into_parts();
    assert_eq!(version, Some(3));
    assert_eq!(values["a"], 1u64);
    assert_eq!(values["b"], "x");

    let bare = br#"{"a":1,"b":"x"}"#;
    let (version, values) = ConfigDocument::parse(bare)
        .expect("bare shape")
        .into_parts();
    assert_eq!(version, None);
    assert_eq!(values["a"], 1u64);
    assert_eq!(values.len(), 2);

    // The wrapper takes precedence: a bare document whose only key is `config`
    // and whose value is an object is read as the wrapper shape, which is why
    // `Wrapped` is listed first in the enum.
    let ambiguous = br#"{"config":{"nested":true}}"#;
    let (_, values) = ConfigDocument::parse(ambiguous)
        .expect("prefers the wrapper")
        .into_parts();
    assert_eq!(values["nested"], true);
    assert!(values.get("config").is_none());

    // A `config` key that is *not* an object falls through to the bare shape, so
    // a module with a config key literally named `config` still works.
    let bare_config_key = br#"{"config":"a string"}"#;
    let (_, values) = ConfigDocument::parse(bare_config_key)
        .expect("falls through to bare")
        .into_parts();
    assert_eq!(values["config"], "a string");
}

#[test]
fn a_non_object_body_is_a_shape_error() {
    let error = ConfigDocument::parse(b"[1,2,3]").expect_err("arrays are not a config");
    assert_eq!(error.code(), "shape");
    assert!(error.to_string().contains("bare object"), "{error}");
    assert!(ConfigDocument::parse(b"not json").is_err());
}

#[test]
fn the_filter_applies_the_manifest_grant() {
    let wildcard = ConfigFilter::allow_all();
    assert!(wildcard.permits("anything"));
    assert!(wildcard.permits("scan_concurrency"));
    // A wildcard never covers a sensitive key (03 §2).
    assert!(!wildcard.permits("tmdb_access_token"));
    assert!(!wildcard.permits("tmdb_api_key"));
    assert!(!wildcard.permits("auth_user"));
    assert!(!wildcard.permits("auth_secret"));
    // ... until it is listed explicitly.
    let explicit = ConfigFilter::allow(["auth_user"]);
    assert!(explicit.permits("auth_user"));
    assert!(!explicit.permits("auth_pass"));

    let filter = ConfigFilter::from_manifest(&crate::example_manifest());
    assert!(filter.permits("demo_greeting"));
    assert!(!filter.permits("scan_concurrency"));

    assert!(!ConfigFilter::none().permits("demo_greeting"));
}

#[test]
fn apply_keeps_only_granted_keys_and_the_version() {
    let filter = ConfigFilter::allow(["demo_greeting"]);
    let snapshot = filter.apply(
        Some(4),
        values(&[
            ("demo_greeting", serde_json::json!("hi")),
            ("scan_concurrency", serde_json::json!(8)),
        ]),
    );
    assert_eq!(snapshot.version, Some(4));
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot.string("demo_greeting"), Some("hi"));
    assert_eq!(snapshot.get("scan_concurrency"), None);
    assert_eq!(snapshot.keys(), vec!["demo_greeting"]);
    assert!(!snapshot.is_empty());

    // Typed accessors return `None` rather than coercing.
    assert_eq!(snapshot.integer("demo_greeting"), None);
    assert_eq!(snapshot.boolean("demo_greeting"), None);
    assert!(ConfigSnapshot::empty().is_empty());
}

#[test]
fn debug_output_hides_credentials() {
    let snapshot = ConfigFilter::allow(["tmdb_api_key", "media_root"]).apply(
        None,
        values(&[
            ("tmdb_api_key", serde_json::json!("legacy-secret")),
            ("media_root", serde_json::json!("/media")),
        ]),
    );
    let shown = format!("{snapshot:?}");
    assert!(!shown.contains("legacy-secret"), "{shown}");
    assert!(shown.contains("<redacted>") && shown.contains("/media"));
}

#[test]
fn the_handle_shares_the_latest_snapshot() {
    let handle = ConfigHandle::new(ConfigSnapshot::empty());
    let observer = handle.clone();
    assert!(observer.snapshot().is_empty());
    let snapshot = ConfigFilter::allow(["a"]).apply(None, values(&[("a", serde_json::json!(1))]));
    let previous = handle.replace(snapshot);
    assert!(previous.is_empty());
    assert_eq!(observer.snapshot().integer("a"), Some(1));
    // A second clone sees the same object, not a stale copy.
    assert_eq!(handle.snapshot().integer("a"), Some(1));
}

#[test]
fn config_errors_carry_codes() {
    let error = ConfigError::Client(ClientError::NoHostSocket);
    assert_eq!(error.code(), "no_host_socket");
    assert!(error.to_string().contains("MT_HOST_SOCKET"));
    let error = ConfigError::Shape {
        reason: "nope".to_string(),
    };
    assert_eq!(error.code(), "shape");
    // `From<ClientError>` is what lets `?` work in the read path.
    let converted: ConfigError = ClientError::Timeout {
        path: "/internal/config".to_string(),
    }
    .into();
    assert_eq!(converted.code(), "timeout");
}

#[test]
fn the_event_type_and_paths_match_the_contract() {
    assert_eq!(CONFIG_CHANGED, "config.changed");
    assert_eq!(CONFIG_PATH, "/internal/config");
    assert_eq!(SUBSCRIBE_PATH, "/internal/events/subscribe");
    assert_eq!(
        CONFIG_CHANGED,
        contracts::events::EventType::ConfigChanged.as_str(),
        "the SDK and the event contract disagree about the type"
    );
}

#[tokio::test]
async fn an_unset_timeout_leaves_the_client_default() {
    let token = crate::token::InternalToken::parse(
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .expect("valid");
    let context = crate::ModuleContext::new("demo", 1, token).with_host_socket("/tmp/host.sock");
    let client = InternalClient::from_context(&context).expect("host socket");
    let watcher = ConfigWatcher::new(client, ConfigFilter::none());
    assert_eq!(watcher.filter(), &ConfigFilter::none());
    assert!(
        watcher.read().await.is_err(),
        "there is no host at /tmp/host.sock"
    );
}
