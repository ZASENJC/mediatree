//! The event contract (03-contracts.md §5, 02-architecture.md §3.2).
//!
//! ```json
//! {
//!   "id": "01J…",            // ULID
//!   "type": "scan.completed",
//!   "version": 1,
//!   "source": "scan@7",
//!   "ts": "2026-10-21T08:00:00Z",
//!   "key": "library:/media/anime",
//!   "data": { "media_root": "/media/anime", "trigger": "watcher", "total": 1234, "removed": 2, "cleanup_skipped": null }
//! }
//! ```
//!
//! Delivery guarantees are *at least once*, and a consumer records its offset per
//! `(consumer, type)`, so every handler must be idempotent. Events with the same
//! `key` are delivered in publish order to each consumer. Both rules are the
//! reason the envelope carries a `key` at all: it is the ordering and
//! partitioning unit, not a human label.
//!
//! # What "version" is for
//!
//! `version` is the *event payload* version, not the app version. Bumping it is a
//! contract change (CCR), because a consumer has to be able to keep reading the
//! previous shape while generations overlap during a hot swap.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Every event type 02-architecture.md §3.2 registers.
///
/// The set is closed on purpose: an unknown `type` is rejected by
/// [`EventEnvelope::validate`] rather than silently passing through, because the
/// host routes events by type and a typo would otherwise drop them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    /// `system.started` — host → scan. Replaces `run_startup_scan`.
    #[serde(rename = "system.started")]
    SystemStarted,
    /// `library.registered` — catalog / watcher → scan. First scan of a library.
    #[serde(rename = "library.registered")]
    LibraryRegistered,
    /// `library.settings_changed` — catalog → metadata / watcher / scan.
    ///
    /// Replaces `main.py:277-281`: switching the scraper to `none` cancels
    /// scraping and clears the scraped fields.
    #[serde(rename = "library.settings_changed")]
    LibrarySettingsChanged,
    /// `setup.completed` — catalog → scan. Replaces the `create_task` in
    /// `api_setup_save`.
    #[serde(rename = "setup.completed")]
    SetupCompleted,
    /// `fs.changed` — watcher → scan. Coalesced under overflow, never dropped
    /// (DIFF-005).
    #[serde(rename = "fs.changed")]
    FsChanged,
    /// `scan.completed` — scan → metadata. Starts scraping.
    #[serde(rename = "scan.completed")]
    ScanCompleted,
    /// `metadata.applied` — metadata → artwork. Download and compress covers
    /// *outside* the write transaction (DIFF-008).
    #[serde(rename = "metadata.applied")]
    MetadataApplied,
    /// `playback.progress_saved` — user-state → artwork. Regenerates the
    /// continue-watching still; replaces `BackgroundTasks`.
    #[serde(rename = "playback.progress_saved")]
    PlaybackProgressSaved,
    /// `config.changed` — host → every module. Reload runtime config.
    #[serde(rename = "config.changed")]
    ConfigChanged,
    /// `plugins.changed` — metadata → metadata (other generations). Refresh the
    /// scraper registry.
    #[serde(rename = "plugins.changed")]
    PluginsChanged,
    /// `module.state_changed` — host → gateway / updater / frontend (via
    /// `/api/events`). Degradation banners and hot-swap progress.
    #[serde(rename = "module.state_changed")]
    ModuleStateChanged,
    /// `database.restored` — backup → every module and the frontend. A backup replaced
    /// the whole library: movie ids, leases and anything cached from the old one are void.
    #[serde(rename = "database.restored")]
    DatabaseRestored,
}

impl EventType {
    /// The wire spelling, identical to the serde output and to the
    /// `module.json` `events.publish` / `events.subscribe` entries.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            EventType::SystemStarted => "system.started",
            EventType::LibraryRegistered => "library.registered",
            EventType::LibrarySettingsChanged => "library.settings_changed",
            EventType::SetupCompleted => "setup.completed",
            EventType::FsChanged => "fs.changed",
            EventType::ScanCompleted => "scan.completed",
            EventType::MetadataApplied => "metadata.applied",
            EventType::PlaybackProgressSaved => "playback.progress_saved",
            EventType::ConfigChanged => "config.changed",
            EventType::PluginsChanged => "plugins.changed",
            EventType::ModuleStateChanged => "module.state_changed",
            EventType::DatabaseRestored => "database.restored",
        }
    }

    /// Parses a wire spelling; `None` for an unregistered type.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|event| event.as_str() == text)
    }

    /// Every registered type, in 02-architecture.md §3.2 table order.
    pub const ALL: [EventType; 12] = [
        EventType::SystemStarted,
        EventType::LibraryRegistered,
        EventType::LibrarySettingsChanged,
        EventType::SetupCompleted,
        EventType::FsChanged,
        EventType::ScanCompleted,
        EventType::MetadataApplied,
        EventType::PlaybackProgressSaved,
        EventType::ConfigChanged,
        EventType::PluginsChanged,
        EventType::ModuleStateChanged,
        EventType::DatabaseRestored,
    ];

    /// The payload version this build publishes and understands.
    ///
    /// Every registered event is at version 1; the value exists so a later
    /// payload change can be rolled out generation by generation.
    #[must_use]
    pub fn version(self) -> u32 {
        1
    }

    /// Whether this event is forwarded to the frontend over `/api/events`.
    ///
    /// 03 §7: "只推送面向 UI 的事件（任务进度、模块状态、更新进度）". Everything else
    /// stays inside the backend.
    #[must_use]
    pub fn is_ui_facing(self) -> bool {
        matches!(
            self,
            EventType::ModuleStateChanged | EventType::DatabaseRestored
        )
    }

    /// The key prefix the event's `key` must use.
    ///
    /// §5 requires same-`key` events to be ordered per consumer, so the key is
    /// part of the routing contract rather than free text. `None` means the event
    /// is global and carries no partition key.
    #[must_use]
    pub fn key_prefix(self) -> Option<&'static str> {
        match self {
            EventType::SystemStarted | EventType::ConfigChanged | EventType::DatabaseRestored => {
                None
            }
            EventType::LibraryRegistered
            | EventType::LibrarySettingsChanged
            | EventType::SetupCompleted
            | EventType::FsChanged
            | EventType::ScanCompleted
            | EventType::MetadataApplied
            | EventType::PlaybackProgressSaved => Some("library:"),
            EventType::PluginsChanged => Some("plugins:"),
            EventType::ModuleStateChanged => Some("module:"),
        }
    }
}

impl fmt::Display for EventType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The event envelope (03-contracts.md §5).
///
/// `data` is a [`serde_json::Map`] rather than `serde_json::Value` so it can only
/// be an object: §5's schema (`contracts/events.schema.json`) defines per-type
/// payloads as objects, and allowing a scalar here would make the generated
/// schema useless. The map is insertion-ordered (`preserve_order`), so a payload
/// keeps the field order the publisher chose — the same rule as every other JSON
/// body in this contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventEnvelope {
    /// ULID. Monotonic within a publisher, which is what makes it usable as an
    /// ordering tiebreaker.
    pub id: String,
    /// Registered event type.
    #[serde(rename = "type")]
    pub kind: EventType,
    /// Payload version (see [`EventType::version`]).
    pub version: u32,
    /// Publisher identity, `<module-id>@<gen>` (e.g. `scan@7`).
    pub source: String,
    /// ISO-8601 UTC timestamp with a `Z` suffix, e.g. `2026-10-21T08:00:00Z`.
    pub ts: String,
    /// Partition / ordering key, e.g. `library:/media/anime`.
    pub key: String,
    /// The payload.
    pub data: serde_json::Map<String, serde_json::Value>,
}

/// Why an event was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventError {
    /// `id` is not a ULID (26 Crockford base32 characters).
    InvalidUlid {
        /// The offending id.
        id: String,
    },
    /// `version` is not the one this build understands.
    UnsupportedVersion {
        /// The declared version.
        found: u32,
    },
    /// `source` is not `<module>@<generation>`.
    InvalidSource {
        /// The offending source.
        source: String,
    },
    /// `ts` is not `YYYY-MM-DDTHH:MM:SSZ`.
    InvalidTimestamp {
        /// The offending timestamp.
        ts: String,
    },
    /// The event type requires a key with a specific prefix and `key` has none.
    InvalidKey {
        /// The offending key.
        key: String,
        /// The prefix §5 assigns to this event type.
        prefix: &'static str,
    },
}

impl fmt::Display for EventError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EventError::InvalidUlid { id } => {
                write!(formatter, "event id `{id}` is not a 26-character ULID")
            }
            EventError::UnsupportedVersion { found } => write!(
                formatter,
                "event version {found} is not supported (this build implements version 1)"
            ),
            EventError::InvalidSource { source } => write!(
                formatter,
                "event source `{source}` is not `<module-id>@<generation>`"
            ),
            EventError::InvalidTimestamp { ts } => write!(
                formatter,
                "event timestamp `{ts}` is not ISO-8601 UTC with a `Z` suffix"
            ),
            EventError::InvalidKey { key, prefix } => write!(
                formatter,
                "event key `{key}` must start with `{prefix}` so same-key events stay ordered"
            ),
        }
    }
}

impl std::error::Error for EventError {}

impl EventEnvelope {
    /// Builds an envelope, filling `id`/`ts` from the supplied values.
    ///
    /// Callers in the host and in modules have the clock and the ULID generator;
    /// this crate deliberately has no `rand` and no `chrono` dependency (ADR-004
    /// scopes those to the crates that need them), so construction takes both as
    /// arguments instead of reading a global clock — which also keeps the type
    /// testable.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        kind: EventType,
        source: impl Into<String>,
        ts: impl Into<String>,
        key: impl Into<String>,
        data: serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            version: kind.version(),
            source: source.into(),
            ts: ts.into(),
            key: key.into(),
            data,
        }
    }

    /// The library scope for a `library:*` event, i.e. the key without its prefix.
    #[must_use]
    pub fn library(&self) -> Option<&str> {
        self.key.strip_prefix("library:")
    }

    /// The module id of a `module:*` event.
    #[must_use]
    pub fn module(&self) -> Option<&str> {
        self.key.strip_prefix("module:")
    }

    /// The publisher's module id (`source` before the `@`).
    #[must_use]
    pub fn source_module(&self) -> &str {
        self.source
            .split_once('@')
            .map_or(self.source.as_str(), |(module, _)| module)
    }

    /// The publisher's generation.
    #[must_use]
    pub fn source_generation(&self) -> Option<&str> {
        self.source
            .split_once('@')
            .map(|(_, generation)| generation)
    }

    /// Checks the envelope against 03-contracts.md §5.
    ///
    /// # Errors
    ///
    /// Returns the first violated rule.
    pub fn validate(&self) -> Result<(), EventError> {
        if !is_ulid(&self.id) {
            return Err(EventError::InvalidUlid {
                id: self.id.clone(),
            });
        }
        if self.version != self.kind.version() {
            return Err(EventError::UnsupportedVersion {
                found: self.version,
            });
        }
        if !is_source(&self.source) {
            return Err(EventError::InvalidSource {
                source: self.source.clone(),
            });
        }
        if !is_iso8601_zulu(&self.ts) {
            return Err(EventError::InvalidTimestamp {
                ts: self.ts.clone(),
            });
        }
        if let Some(prefix) = self.kind.key_prefix() {
            if !self.key.starts_with(prefix) || self.key.len() == prefix.len() {
                return Err(EventError::InvalidKey {
                    key: self.key.clone(),
                    prefix,
                });
            }
        }
        Ok(())
    }
}

/// 26 Crockford-base32 characters. The first character is limited to `0`-`7` so a
/// ULID never overflows 128 bits, which is what the alphabet means.
#[must_use]
pub fn is_ulid(text: &str) -> bool {
    if text.len() != 26 {
        return false;
    }
    let mut bytes = text.bytes();
    match bytes.next() {
        Some(first) => {
            if !(b'0'..=b'7').contains(&first) {
                return false;
            }
        }
        None => return false,
    }
    bytes.all(|byte| {
        byte.is_ascii_digit()
            || byte.is_ascii_uppercase() && !matches!(byte, b'I' | b'L' | b'O' | b'U')
    })
}

/// `<module-id>@<generation>`, with a numeric generation (`scan@7`).
fn is_source(text: &str) -> bool {
    let Some((module, generation)) = text.split_once('@') else {
        return false;
    };
    if module.is_empty() || generation.is_empty() {
        return false;
    }
    module.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
    }) && generation.bytes().all(|byte| byte.is_ascii_digit())
}

/// `YYYY-MM-DDTHH:MM:SSZ` (or with fractional seconds), no timezone offset.
///
/// A full calendar check is deliberately not here: the value comes from the
/// host's clock, and a parser in this crate would duplicate `chrono` for no
/// contract benefit. Shape validation is what catches a publisher that formatted
/// the timestamp a different way, which is the actual failure mode (05 §1: the
/// Python backend writes `YYYY-MM-DD HH:MM:SS` in SQLite but ISO-8601 in JSON).
#[must_use]
pub fn is_iso8601_zulu(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 20 || !text.ends_with('Z') {
        return false;
    }
    let pattern = b"dddd-dd-ddTdd:dd:dd";
    for (index, expected) in pattern.iter().enumerate() {
        let byte = bytes[index];
        let ok = if *expected == b'd' {
            byte.is_ascii_digit()
        } else {
            byte == *expected
        };
        if !ok {
            return false;
        }
    }
    // Fractional seconds are allowed between the seconds and the `Z`.
    let middle = &bytes[19..bytes.len() - 1];
    middle.is_empty()
        || (middle.first() == Some(&b'.')
            && middle[1..].iter().all(u8::is_ascii_digit)
            && middle.len() > 1)
        || (middle.first() == Some(&b'.') && middle.len() == 1)
}

/// The `data` payload for `scan.completed` (03-contracts.md §5's example).
///
/// Per-type payloads live next to the envelope so the generated
/// `contracts/events.schema.json` can point `data` at them, and so a publisher
/// cannot drift from the documented field names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanCompletedData {
    /// Library root that was scanned.
    pub media_root: String,
    /// What triggered the scan: `manual`, `watcher`, `startup`, `setup`, …
    pub trigger: String,
    /// Files found.
    pub total: i64,
    /// Rows removed by cleanup.
    pub removed: i64,
    /// Why cleanup was skipped, when a safety guard fired
    /// (`CleanupResult.skipped_reason` in `scanner.py`); `null` when it ran.
    pub cleanup_skipped: Option<String>,
}

/// The `data` payload for `module.state_changed` (04-hot-swap.md §1, §2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleStateChangedData {
    /// Module id.
    pub module: String,
    /// Previous state.
    pub from: String,
    /// New state.
    pub to: String,
    /// Generation the state refers to.
    pub generation: u64,
    /// Last error, when the transition was a failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The `data` payload for `library.settings_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibrarySettingsChangedData {
    /// Library root.
    pub media_root: String,
    /// The scraper now configured (`none` triggers the clear-and-cancel path).
    pub scraper: String,
}

/// The `data` payload for `metadata.applied`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataAppliedData {
    /// Library root.
    pub media_root: String,
    /// The movies this write actually changed; never empty.
    pub movie_ids: Vec<i64>,
    /// Poster address that was written; empty when there is no poster to download.
    pub cover_remote: String,
    /// Whether the same transaction cleared the movies' `cover_local`.
    pub replace: bool,
}

/// The `data` payload for `playback.progress_saved`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaybackProgressSavedData {
    /// Movie id.
    pub movie_id: i64,
    /// Position in seconds.
    pub position: f64,
    /// Total duration in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Whether the row is now considered watched (>= 0.9).
    pub played: bool,
}

/// The `data` payload for `fs.changed` (batched, never dropped — DIFF-005).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsChangedData {
    /// Library root that changed.
    pub media_root: String,
    /// Paths relative to the root, in the order `watchfiles` reported them.
    pub paths: Vec<String>,
    /// `true` when the watcher coalesced events under overflow.
    pub coalesced: bool,
}

/// A registry of payload types, keyed by event type.
///
/// Used by `events.schema.json` generation and by tests that assert every
/// registered event has a documented payload. The map is a `BTreeMap` so the
/// schema output is deterministic.
#[must_use]
pub fn documented_payloads() -> BTreeMap<&'static str, &'static str> {
    let mut map = BTreeMap::new();
    map.insert("system.started", "");
    map.insert("library.registered", "");
    map.insert("library.settings_changed", "LibrarySettingsChangedData");
    map.insert("setup.completed", "");
    map.insert("fs.changed", "FsChangedData");
    map.insert("scan.completed", "ScanCompletedData");
    map.insert("metadata.applied", "MetadataAppliedData");
    map.insert("playback.progress_saved", "PlaybackProgressSavedData");
    map.insert("config.changed", "");
    map.insert("plugins.changed", "");
    map.insert("module.state_changed", "ModuleStateChangedData");
    map.insert("database.restored", "");
    map
}

#[cfg(test)]
mod tests;
