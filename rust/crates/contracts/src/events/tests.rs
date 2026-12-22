//! Unit tests for the event envelope (03-contracts.md §5).

use super::*;

/// §5's example envelope, with a real-looking ULID.
const SCAN_COMPLETED: &str = r#"{"id":"01J8Z5K5N4Q3RST2VWXYZ0ABCD","type":"scan.completed","version":1,"source":"scan@7","ts":"2026-10-21T08:00:00Z","key":"library:/media/anime","data":{"media_root":"/media/anime","trigger":"watcher","total":1234,"removed":2,"cleanup_skipped":null}}"#;

fn parse(text: &str) -> EventEnvelope {
    serde_json::from_str(text).expect("the example must parse")
}

#[test]
fn the_specification_example_round_trips_byte_for_byte() {
    let envelope = parse(SCAN_COMPLETED);
    assert_eq!(
        serde_json::to_string(&envelope).expect("serializable"),
        SCAN_COMPLETED
    );
}

#[test]
fn the_envelope_key_order_is_the_contract() {
    // §5 lists: id, type, version, source, ts, key, data. A consumer that reads
    // the body as text (the contract harness does) depends on this order.
    let envelope = parse(SCAN_COMPLETED);
    let value = serde_json::to_string(&envelope).unwrap();
    let positions: Vec<usize> = [
        "\"id\"",
        "\"type\"",
        "\"version\"",
        "\"source\"",
        "\"ts\"",
        "\"key\"",
        "\"data\"",
    ]
    .iter()
    .map(|needle| {
        value
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle}"))
    })
    .collect();
    let mut sorted = positions.clone();
    sorted.sort_unstable();
    assert_eq!(positions, sorted, "envelope key order drifted: {value}");
}

#[test]
fn all_registered_event_types_have_stable_wire_names() {
    assert_eq!(EventType::ALL.len(), 12);
    for kind in EventType::ALL {
        let text = kind.as_str();
        assert_eq!(EventType::parse(text), Some(kind));
        assert_eq!(
            serde_json::to_string(&kind).unwrap(),
            format!("\"{text}\""),
            "{text} must serialize to its wire spelling"
        );
        // 02-architecture.md §3.2 spells every type as `<noun>.<past-participle>`.
        assert!(text.contains('.'), "{text} must be dotted");
        assert!(
            text.bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'.' || b == b'_'),
            "{text} must be snake_case with a dot"
        );
    }
    assert_eq!(EventType::parse("scan.finished"), None);
    assert_eq!(EventType::parse(""), None);
}

#[test]
fn the_documented_payload_table_covers_every_type() {
    let documented = documented_payloads();
    assert_eq!(documented.len(), EventType::ALL.len());
    for kind in EventType::ALL {
        assert!(
            documented.contains_key(kind.as_str()),
            "{} has no documented payload",
            kind.as_str()
        );
    }
}

#[test]
fn only_ui_facing_events_are_forwarded_to_the_frontend() {
    // 03 §7: `/api/events` carries task progress, module state and update
    // progress only.
    let ui: Vec<&str> = EventType::ALL
        .iter()
        .filter(|kind| kind.is_ui_facing())
        .map(|kind| kind.as_str())
        .collect();
    assert_eq!(ui, ["module.state_changed", "database.restored"]);
}

#[test]
fn key_prefixes_partition_events_by_scope() {
    assert_eq!(EventType::SystemStarted.key_prefix(), None);
    assert_eq!(EventType::ConfigChanged.key_prefix(), None);
    assert_eq!(EventType::DatabaseRestored.key_prefix(), None);
    assert_eq!(EventType::ScanCompleted.key_prefix(), Some("library:"));
    assert_eq!(EventType::ModuleStateChanged.key_prefix(), Some("module:"));
    assert_eq!(EventType::PluginsChanged.key_prefix(), Some("plugins:"));
}

#[test]
fn ulid_shape_is_checked() {
    assert!(is_ulid("01J8Z5K5N4Q3RST2VWXYZ0ABCD"));
    assert!(!is_ulid("01J8Z5K5N4Q3RST2VWXYZ0ABC"), "too short");
    assert!(!is_ulid("01J8Z5K5N4Q3RST2VWXYZ0ABCDE"), "too long");
    assert!(
        !is_ulid("81J8Z5K5N4Q3RST2VWXYZ0ABCD"),
        "first char > 7 overflows 128 bits"
    );
    assert!(
        !is_ulid("01J8Z5K5N4Q3RST2VWXYZ0ABI"),
        "I is not in the alphabet"
    );
    assert!(
        !is_ulid("01J8Z5K5N4Q3RST2VWXYZ0ABL"),
        "L is not in the alphabet"
    );
    assert!(
        !is_ulid("01J8Z5K5N4Q3RST2VWXYZ0ABO"),
        "O is not in the alphabet"
    );
    assert!(
        !is_ulid("01J8Z5K5N4Q3RST2VWXYZ0ABU"),
        "U is not in the alphabet"
    );
    assert!(
        !is_ulid("01J8Z5K5N4Q3RST2-VWXYZ0AB"),
        "`-` is not in the alphabet"
    );
    assert!(
        !is_ulid("01j8z5k5n4q3rst2vwxyz0abcd"),
        "lower case is not the alphabet"
    );
}

#[test]
fn source_is_module_at_generation() {
    assert!(is_source("scan@7"));
    assert!(is_source("user-state@12"));
    assert!(!is_source("scan"));
    assert!(!is_source("scan@"));
    assert!(!is_source("@7"));
    assert!(!is_source("Scan@7"));
    assert!(!is_source("scan@seven"));
}

#[test]
fn timestamps_are_iso_utc_with_a_z_suffix() {
    assert!(is_iso8601_zulu("2026-10-21T08:00:00Z"));
    assert!(is_iso8601_zulu("2026-10-21T08:00:00.123Z"));
    assert!(!is_iso8601_zulu("2026-10-21T08:00:00+00:00"), "offset form");
    assert!(!is_iso8601_zulu("2026-10-21 08:00:00"), "SQLite form");
    assert!(!is_iso8601_zulu("2026-10-21T08:00:00"));
    assert!(!is_iso8601_zulu(""));
}

#[test]
fn a_valid_envelope_passes_validation() {
    parse(SCAN_COMPLETED).validate().expect("valid");
}

#[test]
fn validation_rejects_each_broken_field() {
    let mut envelope = parse(SCAN_COMPLETED);
    envelope.id = "not-a-ulid".to_string();
    assert!(matches!(
        envelope.validate(),
        Err(EventError::InvalidUlid { .. })
    ));

    let mut envelope = parse(SCAN_COMPLETED);
    envelope.version = 2;
    assert_eq!(
        envelope.validate(),
        Err(EventError::UnsupportedVersion { found: 2 })
    );

    let mut envelope = parse(SCAN_COMPLETED);
    envelope.source = "scan".to_string();
    assert!(matches!(
        envelope.validate(),
        Err(EventError::InvalidSource { .. })
    ));

    let mut envelope = parse(SCAN_COMPLETED);
    envelope.ts = "2026-10-21 08:00:00".to_string();
    assert!(matches!(
        envelope.validate(),
        Err(EventError::InvalidTimestamp { .. })
    ));

    let mut envelope = parse(SCAN_COMPLETED);
    envelope.key = "/media/anime".to_string();
    assert_eq!(
        envelope.validate(),
        Err(EventError::InvalidKey {
            key: "/media/anime".to_string(),
            prefix: "library:"
        })
    );

    let mut envelope = parse(SCAN_COMPLETED);
    envelope.key = "library:".to_string();
    assert!(
        matches!(envelope.validate(), Err(EventError::InvalidKey { .. })),
        "an empty scope after the prefix is not a usable key"
    );
}

#[test]
fn a_global_event_accepts_any_key() {
    let text = SCAN_COMPLETED
        .replace("\"type\":\"scan.completed\"", "\"type\":\"config.changed\"")
        .replace("\"key\":\"library:/media/anime\"", "\"key\":\"global\"");
    let envelope = parse(&text);
    envelope
        .validate()
        .expect("config.changed has no key prefix");
}

#[test]
fn accessors_read_the_scope_and_publisher() {
    let envelope = parse(SCAN_COMPLETED);
    assert_eq!(envelope.library(), Some("/media/anime"));
    assert_eq!(envelope.module(), None);
    assert_eq!(envelope.source_module(), "scan");
    assert_eq!(envelope.source_generation(), Some("7"));

    let text = SCAN_COMPLETED
        .replace(
            "\"type\":\"scan.completed\"",
            "\"type\":\"module.state_changed\"",
        )
        .replace(
            "\"key\":\"library:/media/anime\"",
            "\"key\":\"module:catalog\"",
        );
    let envelope = parse(&text);
    assert_eq!(envelope.module(), Some("catalog"));
    assert_eq!(envelope.library(), None);
}

#[test]
fn new_fills_the_version_from_the_type() {
    let mut data = serde_json::Map::new();
    data.insert(
        "media_root".to_string(),
        serde_json::Value::String("/media/anime".to_string()),
    );
    let envelope = EventEnvelope::new(
        "01J8Z5K5N4Q3RST2VWXYZ0ABCD",
        EventType::ScanCompleted,
        "scan@7",
        "2026-10-21T08:00:00Z",
        "library:/media/anime",
        data,
    );
    assert_eq!(envelope.version, 1);
    envelope.validate().expect("valid");
}

#[test]
fn payload_types_round_trip_and_keep_null() {
    // `cleanup_skipped` is `Option<String>` without `skip_serializing_if`: §5's
    // example shows `"cleanup_skipped": null` explicitly, and the guard report
    // uses that null to say "cleanup ran".
    let data: ScanCompletedData = serde_json::from_str(
        r#"{"media_root":"/media/anime","trigger":"watcher","total":1234,"removed":2,"cleanup_skipped":null}"#,
    )
    .expect("parse");
    assert_eq!(data.removed, 2);
    assert!(data.cleanup_skipped.is_none());
    assert_eq!(
        serde_json::to_string(&data).unwrap(),
        r#"{"media_root":"/media/anime","trigger":"watcher","total":1234,"removed":2,"cleanup_skipped":null}"#
    );

    // When a guard fired, the reason is carried.
    let data: ScanCompletedData = serde_json::from_str(
        r#"{"media_root":"/m","trigger":"manual","total":0,"removed":0,"cleanup_skipped":"root missing"}"#,
    )
    .expect("parse");
    assert_eq!(data.cleanup_skipped.as_deref(), Some("root missing"));
}

#[test]
fn module_state_payload_omits_absent_error() {
    let data = ModuleStateChangedData {
        module: "catalog".to_string(),
        from: "ready".to_string(),
        to: "draining".to_string(),
        generation: 7,
        error: None,
    };
    assert_eq!(
        serde_json::to_string(&data).unwrap(),
        r#"{"module":"catalog","from":"ready","to":"draining","generation":7}"#
    );
}

#[test]
fn payload_types_reject_unknown_fields() {
    let result: Result<ScanCompletedData, _> = serde_json::from_str(
        r#"{"media_root":"/m","trigger":"manual","total":0,"removed":0,"cleanup_skipped":null,"extra":1}"#,
    );
    assert!(result.is_err());
}

#[test]
fn event_errors_explain_the_broken_rule() {
    let error = EventError::InvalidKey {
        key: "nope".to_string(),
        prefix: "library:",
    };
    let text = error.to_string();
    assert!(text.contains("library:"), "{text}");
    let _: &dyn std::error::Error = &error;
}
