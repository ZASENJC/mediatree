//! The checked-in JSON Schema documents (03-contracts.md §2, §5).
//!
//! Two schemas ship in `contracts/`:
//!
//! | file | validates |
//! |---|---|
//! | `contracts/manifest.schema.json` | every `module.json` (03 §2) |
//! | `contracts/events.schema.json` | every event envelope and its `data` payload (03 §5) |
//!
//! 03 §2: "`contracts/manifest.schema.json` 由 C2 产出，CI 对所有 `module.json` 做
//! schema 校验." The schemas are **checked in**, not generated at build time,
//! because CI has to validate a manifest without compiling Rust first. Tests keep
//! them honest:
//!
//! * `tests/manifest_schema.rs` validates the §2 example (and a set of broken
//!   manifests) through the checked-in document using `jsonschema`.
//! * `tests/schema_freshness.rs` regenerates both documents and fails when the
//!   checked-in copy differs, so a type change cannot leave the schema stale.
//!
//! # Why the schema is written by hand instead of derived
//!
//! `schemars` would emit a schema straight from the `serde` attributes, but it
//! would also pull a derive crate (and, for the validation side, `fancy-regex`
//! through `jsonschema`) into every consumer of this crate. The document is small,
//! stable and written from the same §2 table that produced the Rust types, so the
//! freshness test is a cheaper guarantee than a derive macro — and it keeps the
//! `$comment` provenance lines that tell a reviewer *why* each rule exists.

use serde_json::{json, Map, Value};

/// The `$id` of the manifest schema; also the filename in `contracts/`.
pub const MANIFEST_SCHEMA_FILE: &str = "manifest.schema.json";

/// The `$id` of the events schema; also the filename in `contracts/`.
pub const EVENTS_SCHEMA_FILE: &str = "events.schema.json";

/// Repository-relative directory the schemas live in.
pub const SCHEMA_DIR: &str = "contracts";

/// Every event type, for `events.schema.json`'s `type` enum.
///
/// Taken from [`crate::events::EventType::ALL`] rather than retyped, so adding an
/// event cannot forget the schema.
fn event_types() -> Vec<Value> {
    crate::events::EventType::ALL
        .iter()
        .map(|kind| Value::String(kind.as_str().to_string()))
        .collect()
}

/// Builds `contracts/manifest.schema.json`.
///
/// The rules mirror [`crate::manifest::ModuleManifest::validate`]: the schema
/// catches shape errors so an operator gets a precise message from `ajv`/`jsonschema`
/// before the host even parses the document, and `validate()` catches the semantic
/// rules (capability syntax, restart-only ids, …) that JSON Schema cannot express
/// without contorting itself.
#[must_use]
pub fn manifest_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://mediatree.local/contracts/manifest.schema.json",
        "title": "MediaTree module manifest (module.json)",
        "description": "The per-module manifest defined by docs/rust-refactor/03-contracts.md section 2. Field order in this document follows the specification so a reviewer can read them side by side.",
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema", "id", "kind", "version", "platform", "entry", "protocol",
            "state_version", "resources", "health", "drain", "hot_swap"
        ],
        "properties": {
            "schema": {
                "type": "integer",
                "const": crate::manifest::MANIFEST_SCHEMA,
                "description": "Document schema version. Bumped by a CCR when the manifest shape changes."
            },
            "id": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9_-]{0,63}$",
                "description": "Module id: the directory name under modules/, and the `owner` value in contracts/routes.yaml."
            },
            "kind": {
                "type": "string",
                "enum": [
                    "native-module", "core-service", "wasm-plugin",
                    "frontend-feature", "frontend-extension"
                ],
                "description": "Artifact kind. Only native-module and core-service may own public routes (03 section 2, enforced by `cargo xtask check-routes`)."
            },
            "version": {
                "type": "string",
                "pattern": "^[0-9]+\\.[0-9]+\\.[0-9]+$",
                "description": "App-package version (ADR-009: modules have no version of their own), e.g. 1.2.00."
            },
            "platform": {
                "type": "array",
                "minItems": 1,
                "uniqueItems": true,
                "items": { "type": "string", "minLength": 1 },
                "description": "Platforms this build is valid on, e.g. linux-amd64."
            },
            "entry": {
                "type": "string",
                "pattern": "^[^:]+$",
                "description": "Entry point relative to the module directory. Must not be absolute or escape the directory."
            },
            "protocol": {
                "type": "object",
                "additionalProperties": false,
                "required": ["ipc", "contracts", "sdk"],
                "properties": {
                    "ipc": {
                        "type": "string",
                        "const": "http1-uds@1",
                        "description": "IPC transport (03 section 3.2)."
                    },
                    "contracts": {
                        "type": "string",
                        "const": crate::manifest::CONTRACT_RANGE,
                        "description": "Semver range of the contract this module accepts. Pinned by 03 section 2; changing it is a CCR."
                    },
                    "sdk": {
                        "type": "string",
                        "const": crate::manifest::SDK_GENERATION,
                        "description": "SDK generation the module was built against."
                    }
                }
            },
            "provides": {
                "type": "array",
                "uniqueItems": true,
                "items": { "$ref": "#/$defs/capability" },
                "description": "Capabilities this module provides, each in name@major form."
            },
            "requires": {
                "type": "array",
                "items": { "$ref": "#/$defs/requirement" },
                "description": "Capabilities this module needs. An optional requirement that nothing provides leaves the module running in a degraded state."
            },
            "routes": {
                "type": "array",
                "items": { "$ref": "#/$defs/route" },
                "description": "Public routes this module serves. Must equal the rows contracts/routes.yaml assigns to `id`, or the host refuses activation (03 section 1)."
            },
            "events": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "publish": {
                        "type": "array",
                        "uniqueItems": true,
                        "items": { "type": "string", "enum": event_types() }
                    },
                    "subscribe": {
                        "type": "array",
                        "uniqueItems": true,
                        "items": { "type": "string", "enum": event_types() }
                    }
                },
                "description": "Event types published and subscribed (03 section 5, 02 section 3.2)."
            },
            "storage": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "read": {
                        "type": "object",
                        "propertyNames": { "type": "string", "minLength": 1 },
                        "additionalProperties": {
                            "type": "array",
                            "minItems": 1,
                            "items": { "type": "string", "minLength": 1 },
                            "description": "[\"*\"] grants every column, including ones a future migration adds. Otherwise an explicit column list."
                        },
                        "description": "Table name to allowed columns. A table absent from this map is denied by the authorizer (03 section 4.3)."
                    },
                    "commands": {
                        "type": "array",
                        "uniqueItems": true,
                        "items": { "type": "string", "minLength": 1 },
                        "description": "Allowed storaged command-name prefixes, e.g. catalog.*"
                    }
                }
            },
            "permissions": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "fs": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["path", "mode"],
                            "properties": {
                                "path": { "type": "string", "minLength": 1 },
                                "mode": { "type": "string", "enum": ["ro", "rw"] }
                            }
                        },
                        "description": "Declared filesystem roots. Audit only for native modules; containment is enforced by mt-fs."
                    },
                    "net": {
                        "type": "array",
                        "uniqueItems": true,
                        "items": {
                            "type": "string",
                            "pattern": "^[^/:\\s]+$"
                        },
                        "description": "Outbound host allowlist enforced by mt-net. Bare hosts only: no scheme, no path."
                    },
                    "exec": {
                        "type": "array",
                        "uniqueItems": true,
                        "items": { "type": "string", "enum": ["ffmpeg", "ffprobe", "docker", "sh"] },
                        "description": "External programs the module may run, enforced by mt-proc (03 section 2)."
                    }
                }
            },
            "config_keys": {
                "type": "array",
                "uniqueItems": true,
                "items": { "type": "string", "minLength": 1 },
                "description": "Readable config keys. Sensitive keys (tmdb_access_token, auth_*) must be listed explicitly and are never covered by a wildcard."
            },
            "state_version": {
                "type": "integer",
                "minimum": 0,
                "description": "Format version of this module's own persisted state. A mismatch between generations forbids hot swap (03 section 2)."
            },
            "resources": {
                "type": "object",
                "additionalProperties": false,
                "required": ["rss_soft_mb"],
                "properties": {
                    "rss_soft_mb": { "type": "integer", "minimum": 1 }
                }
            },
            "health": {
                "type": "object",
                "additionalProperties": false,
                "required": ["ready_timeout_ms"],
                "properties": {
                    "ready_timeout_ms": { "type": "integer", "minimum": 1 }
                }
            },
            "drain": {
                "type": "object",
                "additionalProperties": false,
                "required": ["mode", "timeout_ms"],
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["requests", "tasks"],
                        "description": "requests waits for in-flight requests; tasks hands over at a checkpoint (scan / metadata / backup / updater)."
                    },
                    "timeout_ms": { "type": "integer", "minimum": 0 }
                }
            },
            "hot_swap": {
                "type": "string",
                "enum": ["allowed", "restart-only"],
                "description": "host and storaged are always restart-only (03 section 2)."
            },
            "files": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path", "sha256"],
                    "properties": {
                        "path": {
                            "type": "string",
                            "pattern": "^[^:]+$",
                            "description": "Relative to the module directory. Containment (no leading `/`, no `..` segment) is enforced by ModuleManifest::validate, because a lookaround pattern is not available to the `regex` crate (ADR-004)."
                        },
                        "sha256": {
                            "type": "string",
                            "pattern": "^[0-9a-f]{64}$",
                            "description": "Lower-case hex SHA-256. ADR-009: hashes, not versions, decide which modules changed."
                        }
                    }
                }
            },
            "signature": {
                "type": "object",
                "additionalProperties": false,
                "required": ["alg", "key_id", "sig"],
                "properties": {
                    "alg": { "type": "string", "const": "ed25519" },
                    "key_id": { "type": "string", "minLength": 1 },
                    "sig": { "type": "string", "minLength": 1 }
                },
                "description": "ed25519 over the JCS-canonical JSON with this member removed. Public keys ship in the image under /opt/mediatree/keys/."
            }
        },
        "$defs": {
            "capability": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9_]*(\\.[a-z][a-z0-9_]*)*@[0-9]+$",
                "description": "name@major, e.g. storage.write@1. The host matches on major only."
            },
            "requirement": {
                "type": "object",
                "additionalProperties": false,
                "required": ["cap"],
                "properties": {
                    "cap": { "$ref": "#/$defs/capability" },
                    "optional": { "type": "boolean" }
                }
            },
            "route": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id", "method", "path", "auth", "timeout_ms", "stream"],
                "properties": {
                    "id": { "type": "string", "minLength": 1 },
                    "method": {
                        "type": "string",
                        "enum": ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH"]
                    },
                    "path": {
                        "type": "string",
                        "pattern": "^/",
                        "description": "axum 0.8 syntax: {name} for one segment, {*name} for a catch-all."
                    },
                    "auth": {
                        "type": "string",
                        "enum": ["public", "app", "media", "download"],
                        "description": "public may only appear on a path in the gateway's frozen allowlist (ADR-007)."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "0 = no gateway timeout."
                    },
                    "stream": {
                        "type": "boolean",
                        "description": "true when the response is a byte stream."
                    }
                }
            }
        }
    })
}

/// Builds `contracts/events.schema.json`.
///
/// §5 requires the schema to define `data` per event type. The envelope is shared
/// by all types, so `data` is constrained through `allOf`/`if`-`then` per type
/// rather than by duplicating eleven envelope definitions.
#[must_use]
pub fn events_schema() -> Value {
    let mut data_properties = Map::new();
    data_properties.insert(
        "media_root".to_string(),
        json!({ "type": "string", "minLength": 1 }),
    );
    data_properties.insert("trigger".to_string(), json!({ "type": "string" }));
    data_properties.insert("total".to_string(), json!({ "type": "integer" }));
    data_properties.insert("removed".to_string(), json!({ "type": "integer" }));
    data_properties.insert(
        "cleanup_skipped".to_string(),
        json!({ "type": ["string", "null"] }),
    );

    let module_state_data = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["module", "from", "to", "generation"],
        "properties": {
            "module": { "type": "string", "minLength": 1 },
            "from": { "type": "string", "minLength": 1 },
            "to": { "type": "string", "minLength": 1 },
            "generation": { "type": "integer", "minimum": 0 },
            "error": { "type": "string" }
        },
        "description": "Payload of module.state_changed (04-hot-swap.md)."
    });

    let library_settings_data = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["media_root", "scraper"],
        "properties": {
            "media_root": { "type": "string", "minLength": 1 },
            "scraper": { "type": "string", "minLength": 1 }
        },
        "description": "Payload of library.settings_changed."
    });

    let fs_changed_data = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["media_root", "paths", "coalesced"],
        "properties": {
            "media_root": { "type": "string", "minLength": 1 },
            "paths": { "type": "array", "items": { "type": "string" } },
            "coalesced": { "type": "boolean" }
        },
        "description": "Payload of fs.changed. Coalesced under overflow but never dropped (DIFF-005)."
    });

    let metadata_applied_data = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["media_root", "movie_ids", "cover_remote", "replace"],
        "properties": {
            "media_root": { "type": "string", "minLength": 1 },
            "movie_ids": { "type": "array", "minItems": 1, "items": { "type": "integer" } },
            "cover_remote": { "type": "string" },
            "replace": { "type": "boolean" }
        },
        "description": "Payload of metadata.applied. An empty cover_remote means there is no poster to download."
    });

    let progress_data = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["movie_id", "position", "played"],
        "properties": {
            "movie_id": { "type": "integer" },
            "position": { "type": "number" },
            "duration": { "type": "number" },
            "played": { "type": "boolean" }
        },
        "description": "Payload of playback.progress_saved."
    });

    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://mediatree.local/contracts/events.schema.json",
        "title": "MediaTree event envelope",
        "description": "The event envelope defined by docs/rust-refactor/03-contracts.md section 5. Delivery is at-least-once and consumers track offsets per (consumer, type), so every handler must be idempotent; same-key events are delivered in publish order.",
        "type": "object",
        "additionalProperties": false,
        "required": ["id", "type", "version", "source", "ts", "key", "data"],
        "properties": {
            "id": {
                "type": "string",
                "pattern": "^[0-7][0-9A-HJKMNP-TV-Z]{25}$",
                "description": "ULID: 26 Crockford base32 characters, monotonic within a publisher."
            },
            "type": {
                "type": "string",
                "enum": event_types(),
                "description": "Registered event type (02-architecture.md section 3.2)."
            },
            "version": {
                "type": "integer",
                "const": 1,
                "description": "Payload version. Bumping it is a contract change because generations overlap during a hot swap."
            },
            "source": {
                "type": "string",
                "pattern": "^[a-z][a-z0-9_-]*@[0-9]+$",
                "description": "<module-id>@<generation>, e.g. scan@7."
            },
            "ts": {
                "type": "string",
                "pattern": "^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\\.[0-9]+)?Z$",
                "description": "ISO-8601 UTC with a Z suffix. The SQLite text format used elsewhere (YYYY-MM-DD HH:MM:SS) is not valid here."
            },
            "key": {
                "type": "string",
                "minLength": 1,
                "description": "Partition and ordering key: library:<media_root>, module:<id> or plugins:<scope>. Same-key events are ordered per consumer."
            },
            "data": {
                "type": "object",
                "description": "Payload. The per-type shapes are below; an event type without a registered payload accepts any object."
            }
        },
        "allOf": [
            {
                "if": { "properties": { "type": { "const": "scan.completed" } } },
                "then": {
                    "properties": {
                        "key": { "type": "string", "pattern": "^library:.+$" },
                        "data": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["media_root", "trigger", "total", "removed", "cleanup_skipped"],
                            "properties": data_properties
                        }
                    }
                }
            },
            {
                "if": { "properties": { "type": { "const": "module.state_changed" } } },
                "then": {
                    "properties": {
                        "key": { "type": "string", "pattern": "^module:.+$" },
                        "data": module_state_data
                    }
                }
            },
            {
                "if": { "properties": { "type": { "const": "library.settings_changed" } } },
                "then": {
                    "properties": {
                        "key": { "type": "string", "pattern": "^library:.+$" },
                        "data": library_settings_data
                    }
                }
            },
            {
                "if": { "properties": { "type": { "const": "fs.changed" } } },
                "then": {
                    "properties": {
                        "key": { "type": "string", "pattern": "^library:.+$" },
                        "data": fs_changed_data
                    }
                }
            },
            {
                "if": { "properties": { "type": { "const": "metadata.applied" } } },
                "then": {
                    "properties": {
                        "key": { "type": "string", "pattern": "^library:.+$" },
                        "data": metadata_applied_data
                    }
                }
            },
            {
                "if": { "properties": { "type": { "const": "playback.progress_saved" } } },
                "then": { "properties": { "data": progress_data } }
            }
        ],
        "$defs": {
            "envelope": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id", "type", "version", "source", "ts", "key", "data"]
            }
        }
    })
}

/// Renders both schemas as pretty JSON with a trailing newline, in the exact form
/// committed under `contracts/`.
///
/// `tests/schema_freshness.rs` compares the repository files against this output,
/// which is what stops the checked-in documents from going stale.
#[must_use]
pub fn render_manifest_schema() -> String {
    render(&manifest_schema())
}

/// Renders `contracts/events.schema.json` in the exact form committed.
#[must_use]
pub fn render_events_schema() -> String {
    render(&events_schema())
}

fn render(value: &Value) -> String {
    // `serde_json`'s pretty printer matches what `prettier` does to JSON, so the
    // checked-in files are also diff-friendly for human review.
    let mut text = serde_json::to_string_pretty(value).expect("schemas are serializable");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_schema_is_well_formed() {
        let schema = manifest_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], json!(false));
        let required = schema["required"].as_array().expect("required array");
        for key in [
            "schema",
            "id",
            "kind",
            "version",
            "platform",
            "entry",
            "protocol",
            "state_version",
            "resources",
            "health",
            "drain",
            "hot_swap",
        ] {
            assert!(
                required.iter().any(|item| item == key),
                "`{key}` must be required"
            );
        }
    }

    #[test]
    fn manifest_schema_enumerates_the_five_kinds() {
        let kinds = manifest_schema()["properties"]["kind"]["enum"]
            .as_array()
            .expect("enum")
            .clone();
        assert_eq!(kinds.len(), 5);
    }

    #[test]
    fn events_schema_enumerates_every_registered_type() {
        let types = events_schema()["properties"]["type"]["enum"]
            .as_array()
            .expect("enum")
            .clone();
        assert_eq!(types.len(), crate::events::EventType::ALL.len());
        assert!(types.contains(&json!("scan.completed")));
        assert!(types.contains(&json!("module.state_changed")));
    }

    #[test]
    fn rendering_is_stable_and_newline_terminated() {
        let first = render_manifest_schema();
        let second = render_manifest_schema();
        assert_eq!(first, second, "rendering must be deterministic");
        assert!(first.ends_with("}\n"));
        assert!(first.starts_with("{\n  \"$schema\""));

        let events = render_events_schema();
        assert!(events.ends_with("}\n"));
    }

    #[test]
    fn schema_files_are_named_as_the_contract_says() {
        assert_eq!(MANIFEST_SCHEMA_FILE, "manifest.schema.json");
        assert_eq!(EVENTS_SCHEMA_FILE, "events.schema.json");
        assert_eq!(SCHEMA_DIR, "contracts");
    }
}
