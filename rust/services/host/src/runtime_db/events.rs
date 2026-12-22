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
    /// Consumer id: the module's id, whatever its generation.
    pub consumer: String,
    /// Event type.
    pub kind: String,
    /// The highest acknowledged `seq`.
    pub seq: i64,
}

impl RuntimeDb {
    /// Appends an event, returning its `seq`.
    ///
    /// Publishing an id again returns the first `seq`.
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

    /// Events past each type's own position, oldest first.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError`] on a rejected statement or an uninterpretable row.
    pub fn events_after(
        &self,
        positions: &[(EventType, i64)],
        limit: usize,
    ) -> Result<Vec<StoredEvent>, RuntimeDbError> {
        if positions.is_empty() {
            return Ok(Vec::new());
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![&limit];
        let mut wanted = Vec::with_capacity(positions.len());
        let names: Vec<&str> = positions.iter().map(|(kind, _)| kind.as_str()).collect();
        for (name, (_, seq)) in names.iter().zip(positions) {
            values.push(name);
            values.push(seq);
            let at = values.len();
            wanted.push(format!("(type = ?{} AND seq > ?{at})", at - 1));
        }
        let sql = format!(
            "SELECT seq, id, type, version, source, ts, key, data
             FROM events WHERE {} ORDER BY seq LIMIT ?1",
            wanted.join(" OR ")
        );
        let mut statement = self.conn.prepare_cached(&sql)?;
        let rows = statement.query_map(values.as_slice(), read_event)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The highest `seq` ever given out, including events deleted since.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn latest_seq(&self) -> Result<i64, RuntimeDbError> {
        let seq = self
            .conn
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'events'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(seq.unwrap_or(0))
    }

    /// Records that `consumer` has handled every event up to `seq` of `kind`.
    /// Offsets only move forward.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn commit_offset(
        &self,
        consumer: &str,
        kind: EventType,
        seq: i64,
    ) -> Result<(), RuntimeDbError> {
        self.conn.execute(
            "INSERT INTO consumer_offsets (consumer, type, seq, updated_at)
             VALUES (?1, ?2, ?3, datetime('now'))
             ON CONFLICT(consumer, type) DO UPDATE SET
                 seq = excluded.seq, updated_at = excluded.updated_at
             WHERE excluded.seq > consumer_offsets.seq",
            params![consumer, kind.as_str(), seq],
        )?;
        Ok(())
    }

    /// Deletes events every known consumer has handled: those older than `cutoff`, then
    /// the oldest ones until at most `cap` events remain.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn prune_events(&self, cutoff: &str, cap: i64) -> Result<usize, RuntimeDbError> {
        const CONSUMED: &str = "NOT EXISTS (SELECT 1 FROM consumer_offsets
             WHERE consumer_offsets.type = events.type AND consumer_offsets.seq < events.seq)";
        let old = format!("DELETE FROM events WHERE ts < ?1 AND {CONSUMED}");
        let deleted = self.conn.execute(&old, params![cutoff])?;
        let total: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))?;
        if total <= cap {
            return Ok(deleted);
        }
        let excess = format!(
            "DELETE FROM events WHERE seq IN
             (SELECT seq FROM events WHERE {CONSUMED} ORDER BY seq LIMIT ?1)"
        );
        Ok(deleted + self.conn.execute(&excess, params![total - cap])?)
    }

    /// Forgets the offsets of consumers outside `known`, which nobody will advance again.
    ///
    /// # Errors
    ///
    /// [`RuntimeDbError::Sqlite`] on a rejected statement.
    pub fn keep_consumers(&self, known: &[&str]) -> Result<(), RuntimeDbError> {
        for offset in self.offsets()? {
            if !known.contains(&offset.consumer.as_str()) {
                self.conn.execute(
                    "DELETE FROM consumer_offsets WHERE consumer = ?1",
                    params![offset.consumer],
                )?;
            }
        }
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
