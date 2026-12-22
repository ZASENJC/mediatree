use super::*;
use contracts::events::{EventEnvelope, EventType, ModuleStateChangedData};

fn db() -> RuntimeDb {
    RuntimeDb::open_in_memory().expect("in-memory runtime.db")
}

fn module_record(id: &str, state: &str, generation: u64) -> ModuleRecord {
    ModuleRecord {
        id: id.to_string(),
        kind: "native-module".to_string(),
        version: "1.2.00".to_string(),
        state: state.to_string(),
        generation,
        entry: format!("bin/mod-{id}"),
        hot_swap: "allowed".to_string(),
        last_error: None,
    }
}

/// A distinct ULID per event. `UNIQUE (id)` makes a repeated id a no-op, which
/// one test asserts on purpose, so every other test needs its own id.
fn next_ulid() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    format!("01J{:022}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

fn state_event(module: &str, from: &str, to: &str, generation: u64) -> EventEnvelope {
    let data = ModuleStateChangedData {
        module: module.to_string(),
        from: from.to_string(),
        to: to.to_string(),
        generation,
        error: None,
    };
    EventEnvelope::new(
        next_ulid(),
        EventType::ModuleStateChanged,
        format!("{module}@{generation}"),
        "2026-10-21T08:00:00Z".to_string(),
        format!("module:{module}"),
        serde_json::to_value(&data)
            .expect("payload")
            .as_object()
            .expect("object")
            .clone(),
    )
}

/// The schema is created on an empty directory and is idempotent, and the
/// DIFF-009 ledger shares the same file without a second DDL.
#[test]
fn the_schema_is_created_and_reapplied_without_error() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let opened = RuntimeDb::open(dir.path()).expect("open");
    assert_eq!(opened.path(), dir.path().join(RUNTIME_DB_FILE));
    drop(opened);
    let reopened = RuntimeDb::open(dir.path()).expect("reopen");
    assert!(reopened.modules().expect("modules").is_empty());

    let ledger = mt_store::migrate::media_root_cleanup::RuntimeDb::open(reopened.connection())
        .expect("ledger");
    use mt_store::migrate::media_root_cleanup::{MigrationLedger, MEDIA_ROOT_EMPTY_CLEANUP};
    assert!(!ledger.is_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("read"));
    ledger.mark_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("mark");
    assert!(ledger.is_applied(MEDIA_ROOT_EMPTY_CLEANUP).expect("read"));
}

/// Module rows round-trip and are ordered by id.
#[test]
fn modules_round_trip_in_id_order() {
    let db = db();
    db.upsert_module(&module_record("catalog", "starting", 1))
        .expect("insert");
    db.upsert_module(&module_record("artwork", "ready", 2))
        .expect("insert");
    let modules = db.modules().expect("list");
    assert_eq!(
        modules.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["artwork", "catalog"]
    );
    assert_eq!(modules[0].generation, 2);

    db.upsert_module(&module_record("catalog", "ready", 3))
        .expect("upsert");
    let catalog = db.module("catalog").expect("get").expect("present");
    assert_eq!(catalog.state, "ready");
    assert_eq!(catalog.generation, 3);
    assert_eq!(db.modules().expect("list").len(), 2);

    let change = StateChange {
        module: "catalog".to_string(),
        from: crate::lifecycle::ModuleState::Ready,
        to: crate::lifecycle::ModuleState::Degraded,
        generation: 3,
        error: Some("probe failed 3x".to_string()),
    };
    let event = state_event("catalog", "ready", "degraded", 3);
    let seq = db.record_transition(&change, &event).expect("record");
    let events = db.events_after(&[(EventType::ModuleStateChanged, 0)], 10);
    assert_eq!(events.expect("events")[0].seq, seq);
    let catalog = db.module("catalog").expect("get").expect("present");
    assert_eq!(catalog.state, "degraded");
    assert_eq!(catalog.last_error.as_deref(), Some("probe failed 3x"));
    assert_eq!(catalog.entry, "bin/mod-catalog");
}

/// Generations are monotone across restarts, which is what 03 §3.1 needs.
#[test]
fn generations_are_monotone_and_recorded() {
    let db = db();
    assert_eq!(db.highest_generation("catalog").expect("query"), None);
    for generation in 1..=3 {
        db.record_generation_started("catalog", generation, "starting")
            .expect("start");
    }
    db.record_generation_stopped("catalog", 2, "stopped", Some(0))
        .expect("stop");
    assert_eq!(db.highest_generation("catalog").expect("query"), Some(3));

    let history = db.generations("catalog").expect("history");
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].generation, 3, "newest first");
    let stopped = history
        .iter()
        .find(|record| record.generation == 2)
        .expect("generation 2");
    assert_eq!(stopped.state, "stopped");
    assert_eq!(stopped.exit_code, Some(0));
    assert!(stopped.stopped_at.is_some());
    assert!(history[0].stopped_at.is_none(), "generation 3 still runs");
}

/// At-least-once delivery: `seq` is dense and monotone, and a retried publish
/// neither duplicates the row nor burns a sequence number.
#[test]
fn publishing_is_ordered_and_idempotent() {
    let db = db();
    let first = state_event("catalog", "stopped", "starting", 1);
    let seq_first = db.publish_event(&first).expect("publish");
    assert_eq!(seq_first, 1);
    assert_eq!(db.latest_seq().expect("latest"), 1);

    assert_eq!(db.publish_event(&first).expect("republish"), seq_first);
    assert_eq!(db.latest_seq().expect("latest"), 1);

    let second = state_event("catalog", "starting", "ready", 1);
    // The retry must not have consumed seq 2.
    assert_eq!(db.publish_event(&second).expect("publish"), 2);
    assert_eq!(db.latest_seq().expect("latest"), 2);
}

/// A consumer resumes from its stored offset, and offsets never rewind.
#[test]
fn offsets_are_durable_and_monotone() {
    let db = db();
    for (index, state) in ["starting", "ready", "degraded"].iter().enumerate() {
        let event = state_event("catalog", "ready", state, index as u64 + 1);
        db.publish_event(&event).expect("publish");
    }
    assert_eq!(
        db.offset("gateway@1", EventType::ModuleStateChanged)
            .expect("offset"),
        0
    );

    let batch = db
        .events_after(&[(EventType::ModuleStateChanged, 0)], 10)
        .expect("read");
    assert_eq!(batch.len(), 3);
    assert_eq!(batch[0].seq, 1);

    db.commit_offset("gateway@1", EventType::ModuleStateChanged, batch[1].seq)
        .expect("ack");
    assert_eq!(
        db.offset("gateway@1", EventType::ModuleStateChanged)
            .expect("offset"),
        2
    );

    db.commit_offset("gateway@1", EventType::ModuleStateChanged, 1)
        .expect("stale ack");
    assert_eq!(
        db.offset("gateway@1", EventType::ModuleStateChanged)
            .expect("offset"),
        2,
        "a stale ack must not rewind the offset"
    );

    let remaining = db
        .events_after(&[(EventType::ModuleStateChanged, 2)], 10)
        .expect("read");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].seq, 3);
}

/// A type filter selects, it does not silently drop the other types.
#[test]
fn type_filtering_selects_only_the_requested_types() {
    let db = db();
    db.publish_event(&state_event("catalog", "stopped", "starting", 1))
        .expect("publish");
    let config_changed = EventEnvelope::new(
        next_ulid(),
        EventType::ConfigChanged,
        "host@1".to_string(),
        "2026-10-21T08:00:01Z".to_string(),
        String::new(),
        serde_json::Map::new(),
    );
    db.publish_event(&config_changed).expect("publish");

    let only_state = db
        .events_after(&[(EventType::ModuleStateChanged, 0)], 10)
        .expect("read");
    assert_eq!(only_state.len(), 1);
    assert_eq!(only_state[0].envelope.kind, EventType::ModuleStateChanged);

    let only_config = db
        .events_after(&[(EventType::ConfigChanged, 0)], 10)
        .expect("read");
    assert_eq!(only_config.len(), 1);
    assert_eq!(only_config[0].envelope.kind, EventType::ConfigChanged);
    assert_eq!(only_config[0].envelope.key, "");
}

/// A stored event comes back with the payload it was published with, field
/// order intact (`preserve_order`).
#[test]
fn the_payload_round_trips_in_order() {
    let db = db();
    let event = state_event("catalog", "ready", "draining", 4);
    db.publish_event(&event).expect("publish");
    let stored = db
        .events_after(&[(EventType::ModuleStateChanged, 0)], 10)
        .expect("read");
    assert_eq!(stored[0].envelope, event);
    let keys: Vec<&str> = stored[0].envelope.data.keys().map(String::as_str).collect();
    assert_eq!(keys, ["module", "from", "to", "generation"]);
}

/// **C8**: every activation attempt is a row, including the refusals — `04 §2` requires
/// the update status to show *why* a package was refused, and the row is what survives
/// the restart a user's next attempt will involve.
#[test]
fn swap_attempts_are_recorded_including_their_reason() {
    let db = db();
    assert!(db.swaps().expect("empty").is_empty());
    assert_eq!(db.last_swap("catalog").expect("query"), None);

    let refused = db
        .record_swap(
            "catalog",
            Some(3),
            4,
            "1.3.00",
            &"a".repeat(64),
            SwapOutcome::Refused,
            Some("签名校验失败：清单内容与公钥的签名不匹配"),
        )
        .expect("insert");
    let activated = db
        .record_swap(
            "catalog",
            Some(3),
            5,
            "1.4.00",
            &"b".repeat(64),
            SwapOutcome::Activated,
            None,
        )
        .expect("insert");
    assert!(activated > refused);

    let swaps = db.swaps().expect("swaps");
    assert_eq!(swaps.len(), 2);
    // Newest first.
    assert_eq!(swaps[0].id, activated);
    assert_eq!(swaps[0].outcome, SwapOutcome::Activated);
    assert_eq!(swaps[0].reason, None, "a clean activation has no reason");
    assert_eq!(swaps[0].from_generation, Some(3));
    assert_eq!(swaps[0].to_generation, 5);
    assert_eq!(swaps[0].version, "1.4.00");
    assert_eq!(swaps[0].module, "catalog");
    assert_eq!(swaps[0].package_sha256, "b".repeat(64));
    assert!(!swaps[0].created_at.is_empty());

    assert_eq!(swaps[1].outcome, SwapOutcome::Refused);
    assert!(swaps[1]
        .reason
        .as_deref()
        .is_some_and(|reason| reason.contains("签名校验失败")));

    let last = db.last_swap("catalog").expect("query").expect("present");
    assert_eq!(last.id, activated);
    assert_eq!(db.last_swap("absent").expect("query"), None);
}

/// A first activation has no previous generation, which is `NULL` rather than `0` so the
/// two cases stay distinguishable.
#[test]
fn a_first_activation_records_no_previous_generation() {
    let db = db();
    db.record_swap(
        "scan",
        None,
        1,
        "1.2.00",
        &"c".repeat(64),
        SwapOutcome::LaunchFailed,
        Some("新代次在 1500 毫秒内没有通过 /internal/ready"),
    )
    .expect("insert");
    let record = db.last_swap("scan").expect("query").expect("present");
    assert_eq!(record.from_generation, None);
    assert_eq!(record.to_generation, 1);
    assert_eq!(record.outcome, SwapOutcome::LaunchFailed);
}

/// `04 §2` row 3: "把新版本标记为坏版本，之后不再自动尝试". A second mark keeps the first
/// reason, because the first crash is the informative one.
#[test]
fn a_bad_version_is_sticky_across_attempts() {
    let db = db();
    assert!(!db.is_bad_version("catalog", "2.0.00").expect("query"));
    db.mark_bad_version("catalog", "2.0.00", "第一次 crashloop")
        .expect("mark");
    assert!(db.is_bad_version("catalog", "2.0.00").expect("query"));
    // A different version of the same module is not affected.
    assert!(!db.is_bad_version("catalog", "2.0.01").expect("query"));
    // A different module with the same version is not affected either.
    assert!(!db.is_bad_version("scan", "2.0.00").expect("query"));

    db.mark_bad_version("catalog", "2.0.00", "第二次，不该覆盖")
        .expect("re-mark");
    let bad = db.bad_versions().expect("list");
    assert_eq!(bad.len(), 1);
    assert_eq!(bad[0].reason, "第一次 crashloop");
    assert_eq!(bad[0].module, "catalog");
    assert_eq!(bad[0].version, "2.0.00");
}

/// The `outcome` column is a closed set; a row this build cannot read is an error rather
/// than a skipped row, because silently dropping one hides a version skew.
#[test]
fn an_unknown_swap_outcome_is_an_error_not_a_skipped_row() {
    let db = db();
    db.record_swap(
        "catalog",
        None,
        1,
        "1.2.00",
        &"d".repeat(64),
        SwapOutcome::Activated,
        None,
    )
    .expect("insert");
    // Write a spelling this build does not know, the way a newer host would.
    db.connection()
        .execute("UPDATE hot_swaps SET outcome = 'teleported'", [])
        .expect("update");
    let error = db
        .swaps()
        .expect_err("an unknown outcome must fail the read");
    assert!(error.to_string().contains("teleported"), "{error}");
}

/// Every `SwapOutcome` spelling round-trips, which is what keeps the column and the enum
/// from drifting.
#[test]
fn swap_outcome_spellings_round_trip() {
    for outcome in [
        SwapOutcome::Activated,
        SwapOutcome::Refused,
        SwapOutcome::LaunchFailed,
        SwapOutcome::RolledBack,
    ] {
        assert_eq!(SwapOutcome::parse(outcome.as_str()), Some(outcome));
    }
    assert_eq!(SwapOutcome::Activated.as_str(), "activated");
    assert_eq!(SwapOutcome::parse("nonsense"), None);
}

/// Update records are append-only and newest-first.
#[test]
fn update_records_are_append_only() {
    let db = db();
    db.record_update("1.2.00", "app-package", "success", None)
        .expect("record");
    db.record_update("1.3.00", "docker-image", "pending", Some("等待重启"))
        .expect("record");
    let records = db.update_records().expect("list");
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].version, "1.3.00");
    assert_eq!(records[0].note.as_deref(), Some("等待重启"));
    assert_eq!(records[1].mode, "app-package");
}
