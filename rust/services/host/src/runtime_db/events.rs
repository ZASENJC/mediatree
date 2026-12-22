//! The event log and how far each consumer has read it.

use contracts::events::{EventEnvelope, EventType};
use rusqlite::{params, OptionalExtension};

use super::{RuntimeDb, RuntimeDbError};

/// One `events` row, as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    /// Monotone sequence number; the offset a consumer acknowledges.
    pub seq: i64,
    /// The envelope as published.
    pub envelope: EventEnvelope,
}

/// A consumer's progress through one event type (`03 §5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerOffset {
    /// Consumer id (`<module>@<gen>`).
    pub consumer: String,
    /// Event type.
    pub kind: String,
    /// The highest acknowledged `seq`.
    pub seq: i64,
}

impl RuntimeDb {
    /// Appends an event, returning its `seq`.
    ///
    /// A retried publish is a no-op **and does not consume a sequence number**:
    /// SQLite's `AUTOINCREMENT` reserves a rowid before the constraint check, so an
    /// `INSERT OR IGNORE` that lost that check would leave a permanent gap in `seq`.
    /// Checking first keeps the log dense, which is what lets "offset == `MAX(seq)`"
    /// mean "caught up".
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::EventPayload`] when `data` cannot be serialised, or
    /// [`RuntimeDbError::Sqlite`].
    pub fn publish_event(&self, envelope: &EventEnvelope) -> Result<i64, RuntimeDbError> {
        if let Some(existing) = self
            .conn
            .query_row(
                "SELECT seq FROM events WHERE id = ?1",
                params![envelope.id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        {
            return Ok(existing);
        }
        let data = serde_json::Value::Object(envelope.data.clone());
        let payload = serde_json::to_string(&data)
            .map_err(|error| RuntimeDbError::EventPayload(error.to_string()))?;
        self.conn.execute(
            "INSERT INTO events (id, type, version, source, ts, key, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                envelope.id,
                envelope.kind.as_str(),
                envelope.version,
                envelope.source,
                envelope.ts,
                envelope.key,
                payload,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Events after `after_seq`, optionally restricted to `types`.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`] on a rejected statement or an uninterpretable row.
    pub fn events_since(
        &self,
        after_seq: i64,
        types: &[EventType],
        limit: usize,
    ) -> Result<Vec<StoredEvent>, RuntimeDbError> {
        let limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let mut records: Vec<StoredEvent> = Vec::new();
        if types.is_empty() {
            let mut statement = self.conn.prepare(
                "SELECT seq, id, type, version, source, ts, key, data
                 FROM events WHERE seq > ?1 ORDER BY seq LIMIT ?2",
            )?;
            let rows = statement.query_map(params![after_seq, limit], read_event)?;
            for row in rows {
                records.push(row?);
            }
            return Ok(records);
        }
        // A `type IN (…)` list built with placeholders, never by string
        // concatenation: an event type is a closed enum, but the SQL is written as
        // if it were not.
        let placeholders: Vec<String> = (0..types.len())
            .map(|index| format!("?{}", index + 3))
            .collect();
        let sql = format!(
            "SELECT seq, id, type, version, source, ts, key, data
             FROM events WHERE seq > ?1 AND type IN ({}) ORDER BY seq LIMIT ?2",
            placeholders.join(", ")
        );
        let mut statement = self.conn.prepare(&sql)?;
        let mut values: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(after_seq), Box::new(limit)];
        for kind in types {
            values.push(Box::new(kind.as_str().to_string()));
        }
        let borrowed: Vec<&dyn rusqlite::ToSql> = values.iter().map(AsRef::as_ref).collect();
        let rows = statement.query_map(borrowed.as_slice(), read_event)?;
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    /// The newest `seq`, i.e. how far a fresh consumer may read.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn latest_seq(&self) -> Result<i64, RuntimeDbError> {
        let seq: i64 =
            self.conn
                .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
                    row.get(0)
                })?;
        Ok(seq)
    }

    /// Records that `consumer` has handled every event up to `seq` of `kind`.
    ///
    /// Offsets only move forward: a stale acknowledge from a slow handler must not
    /// rewind another handler's progress.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn ack_event(
        &self,
        consumer: &str,
        kind: EventType,
        seq: i64,
    ) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO consumer_offsets (consumer, type, seq, updated_at)
             VALUES (?1, ?2, ?3, datetime('now'))
             ON CONFLICT(consumer, type) DO UPDATE SET
                 seq = MAX(consumer_offsets.seq, excluded.seq),
                 updated_at = excluded.updated_at",
            params![consumer, kind.as_str(), seq],
        )?;
        Ok(())
    }

    /// A consumer's stored offset for `kind`, or `0` when it has none.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn offset(&self, consumer: &str, kind: EventType) -> Result<i64, RuntimeDbError> {
        let seq: Option<i64> = self
            .conn
            .query_row(
                "SELECT seq FROM consumer_offsets WHERE consumer = ?1 AND type = ?2",
                params![consumer, kind.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(seq.unwrap_or(0))
    }

    /// Every stored offset, sorted (diagnostics and the module detail view).
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn offsets(&self) -> Result<Vec<ConsumerOffset>, RuntimeDbError> {
        let mut statement = self
            .conn
            .prepare("SELECT consumer, type, seq FROM consumer_offsets ORDER BY consumer, type")?;
        let rows = statement.query_map([], |row| {
            Ok(ConsumerOffset {
                consumer: row.get(0)?,
                kind: row.get(1)?,
                seq: row.get(2)?,
            })
        })?;
        let mut offsets = Vec::new();
        for row in rows {
            offsets.push(row?);
        }
        Ok(offsets)
    }
}

/// Reads one event row.
///
/// An unknown `type` or a non-object `data` is an error, never a skipped row:
/// silently dropping an event is how at-least-once delivery quietly becomes
/// at-most-once.
fn read_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredEvent> {
    let kind: String = row.get(2)?;
    let Some(event_type) = EventType::parse(&kind) else {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown event type `{kind}`"),
            )),
        ));
    };
    let data: String = row.get(7)?;
    let parsed: serde_json::Value = serde_json::from_str(&data).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("event data is not JSON: {error}"),
            )),
        )
    })?;
    let serde_json::Value::Object(payload) = parsed else {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "event data is not a JSON object".to_string(),
            )),
        ));
    };
    Ok(StoredEvent {
        seq: row.get(0)?,
        envelope: EventEnvelope::new(
            // Columns are `seq, id, type, version, source, ts, key, data`, so the
            // envelope's fields are 1 / (type) / 4 / 5 / 6 — `version` at index 3
            // belongs to the envelope's own constant, not to a column read.
            row.get::<_, String>(1)?,
            event_type,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            payload,
        ),
    })
}
