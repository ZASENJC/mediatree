//! Validates `contracts/events.schema.json` against the envelopes in
//! `03-contracts.md` §5 and the payloads the registered event types carry.

#[path = "support/schema_validator.rs"]
mod schema_validator;

use std::path::{Path, PathBuf};

use contracts::events::EventEnvelope;
use schema_validator::Validator;
use serde_json::Value;

/// A test mutation: a name for the failure message and a function that breaks one
/// rule in an otherwise valid document.
type Mutation = (&'static str, Box<dyn Fn(&mut Value)>);

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("rust/crates/contracts has three ancestors above it")
        .to_path_buf()
}

fn validator() -> Validator {
    let path = repo_root().join("contracts/events.schema.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let schema: Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} is not valid JSON: {error}", path.display()));
    Validator::compile(schema).unwrap_or_else(|error| {
        panic!("{} is not a supported JSON Schema: {error}", path.display())
    })
}

fn accepts(document: &Value) -> Result<(), String> {
    let validator = validator();
    let errors: Vec<String> = validator
        .errors(document)
        .into_iter()
        .map(|error| error.to_string())
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// `03-contracts.md` §5's example envelope, verbatim.
const EXAMPLE: &str = r#"{
  "id": "01J8Z5K5N4Q3RST2VWXYZ0ABCD",
  "type": "scan.completed",
  "version": 1,
  "source": "scan@7",
  "ts": "2026-10-21T08:00:00Z",
  "key": "library:/media/anime",
  "data": { "media_root": "/media/anime", "trigger": "watcher", "total": 1234, "removed": 2, "cleanup_skipped": null }
}"#;

#[test]
fn the_specification_example_validates() {
    let document: Value = serde_json::from_str(EXAMPLE).expect("valid JSON");
    accepts(&document)
        .unwrap_or_else(|error| panic!("the section 5 example must validate: {error}"));

    // And the typed envelope agrees with it.
    let envelope: EventEnvelope = serde_json::from_str(EXAMPLE).expect("parses");
    envelope.validate().expect("valid");
    assert_eq!(envelope.library(), Some("/media/anime"));
}

#[test]
fn a_cleaned_scan_payload_with_a_reason_validates() {
    // The `cleanup_skipped` field carries the guard reason when cleanup was
    // skipped (scanner.py `CleanupResult.skipped_reason`).
    let mut document: Value = serde_json::from_str(EXAMPLE).unwrap();
    document["data"]["cleanup_skipped"] = Value::from("media root missing");
    accepts(&document).expect("a reason must be valid");
}

#[test]
fn module_state_changed_payload_validates() {
    let document = serde_json::json!({
        "id": "01J8Z5K5N4Q3RST2VWXYZ0ABCD",
        "type": "module.state_changed",
        "version": 1,
        "source": "host@3",
        "ts": "2026-10-21T08:00:00Z",
        "key": "module:catalog",
        "data": {
            "module": "catalog",
            "from": "ready",
            "to": "draining",
            "generation": 7
        }
    });
    accepts(&document).expect("module.state_changed must validate");
}

#[test]
fn the_metadata_applied_type_and_schema_agree() {
    let data = contracts::events::MetadataAppliedData {
        media_root: "/media/anime".to_owned(),
        movie_ids: vec![1, 2],
        cover_remote: String::new(),
        replace: false,
    };
    let expected = serde_json::json!({
        "media_root": "/media/anime", "movie_ids": [1, 2], "cover_remote": "", "replace": false
    });
    assert_eq!(serde_json::to_value(&data).unwrap(), expected);

    let mut document: Value = serde_json::from_str(EXAMPLE).unwrap();
    document["type"] = Value::from("metadata.applied");
    document["data"] = expected;
    accepts(&document).expect("metadata.applied must validate");
    document["data"]["movie_ids"] = serde_json::json!([]);
    accepts(&document).expect_err("an empty list of movies must be rejected");
}

#[test]
fn every_registered_event_type_is_accepted_by_the_schema() {
    // A minimal envelope per type, using each type's documented key prefix.
    let validator = validator();
    for kind in contracts::events::EventType::ALL {
        let key = match kind.key_prefix() {
            Some("library:") => "library:/media/anime",
            Some("module:") => "module:catalog",
            Some("plugins:") => "plugins:tmdb",
            _ => "global",
        };
        let document = serde_json::json!({
            "id": "01J8Z5K5N4Q3RST2VWXYZ0ABCD",
            "type": kind.as_str(),
            "version": 1,
            "source": "host@1",
            "ts": "2026-10-21T08:00:00Z",
            "key": key,
            "data": {}
        });
        let errors: Vec<String> = validator
            .errors(&document)
            .into_iter()
            .map(|error| error.to_string())
            .collect();
        // The six types with a registered payload reject `{}`; that is asserted
        // below. The rest must accept it.
        let has_payload = matches!(
            kind,
            contracts::events::EventType::ScanCompleted
                | contracts::events::EventType::ModuleStateChanged
                | contracts::events::EventType::LibrarySettingsChanged
                | contracts::events::EventType::FsChanged
                | contracts::events::EventType::MetadataApplied
                | contracts::events::EventType::PlaybackProgressSaved
        );
        if has_payload {
            assert!(
                !errors.is_empty(),
                "{} has a registered payload, so `{{}}` must be rejected",
                kind.as_str()
            );
        } else {
            assert!(
                errors.is_empty(),
                "{} must accept a minimal envelope: {errors:?}",
                kind.as_str()
            );
        }
    }
}

#[test]
fn the_schema_rejects_each_broken_envelope_field() {
    let cases: Vec<Mutation> = vec![
        (
            "missing id",
            Box::new(|doc| {
                doc.as_object_mut().unwrap().remove("id");
            }),
        ),
        (
            "bad ulid",
            Box::new(|doc| {
                doc["id"] = Value::from("not-a-ulid");
            }),
        ),
        (
            "ulid too short",
            Box::new(|doc| {
                doc["id"] = Value::from("01J8Z5K5N4Q3RST2VWXYZ0ABC");
            }),
        ),
        (
            "unregistered type",
            Box::new(|doc| {
                doc["type"] = Value::from("scan.finished");
            }),
        ),
        (
            "wrong version",
            Box::new(|doc| {
                doc["version"] = Value::from(2);
            }),
        ),
        (
            "bad source",
            Box::new(|doc| {
                doc["source"] = Value::from("scan");
            }),
        ),
        (
            "source without generation",
            Box::new(|doc| {
                doc["source"] = Value::from("scan@");
            }),
        ),
        (
            "sqlite timestamp",
            Box::new(|doc| {
                doc["ts"] = Value::from("2026-10-21 08:00:00");
            }),
        ),
        (
            "offset timestamp",
            Box::new(|doc| {
                doc["ts"] = Value::from("2026-10-21T08:00:00+00:00");
            }),
        ),
        (
            "empty key",
            Box::new(|doc| {
                doc["key"] = Value::from("");
            }),
        ),
        (
            "missing data",
            Box::new(|doc| {
                doc.as_object_mut().unwrap().remove("data");
            }),
        ),
        (
            "payload that is not an object",
            Box::new(|doc| {
                doc["data"] = Value::from(1);
            }),
        ),
        (
            "unknown envelope field",
            Box::new(|doc| {
                doc["extra"] = Value::from(true);
            }),
        ),
        (
            "scan.completed without a library key",
            Box::new(|doc| {
                doc["key"] = Value::from("global");
            }),
        ),
        (
            "scan.completed with a partial payload",
            Box::new(|doc| {
                doc["data"] = serde_json::json!({"media_root": "/m"});
            }),
        ),
        (
            "scan.completed with an unknown payload field",
            Box::new(|doc| {
                doc["data"]["surprise"] = Value::from(1);
            }),
        ),
    ];

    let mut rejected = 0;
    for (name, mutate) in cases {
        let mut document: Value = serde_json::from_str(EXAMPLE).unwrap();
        mutate(&mut document);
        match accepts(&document) {
            Ok(()) => panic!("`{name}` was accepted but must be rejected"),
            Err(_) => rejected += 1,
        }
    }
    assert_eq!(rejected, 16);
}

/// The schema and the Rust validator must agree on the §5 rules.
#[test]
fn schema_and_validator_agree() {
    let base: Value = serde_json::from_str(EXAMPLE).unwrap();

    let broken: Vec<Mutation> = vec![
        ("ulid", Box::new(|doc| doc["id"] = Value::from("nope"))),
        (
            "source",
            Box::new(|doc| doc["source"] = Value::from("scan")),
        ),
        (
            "timestamp",
            Box::new(|doc| doc["ts"] = Value::from("yesterday")),
        ),
        ("key", Box::new(|doc| doc["key"] = Value::from("nope"))),
        ("version", Box::new(|doc| doc["version"] = Value::from(9))),
    ];

    for (name, mutate) in broken {
        let mut document = base.clone();
        mutate(&mut document);
        let text = serde_json::to_string(&document).unwrap();
        let schema_result = accepts(&document);
        let typed_result = serde_json::from_str::<EventEnvelope>(&text)
            .map_err(|error| error.to_string())
            .and_then(|envelope| envelope.validate().map_err(|error| error.to_string()));
        assert!(
            schema_result.is_err() && typed_result.is_err(),
            "`{name}`: schema={schema_result:?}, validator={typed_result:?}; both must reject"
        );
    }
}
