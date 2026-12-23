//! One JSON object per line on stdout, for the host to aggregate.
//!
//! Command arguments, passwords and tokens never reach this module.

use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

/// One structured field.
pub type Field = (&'static str, serde_json::Value);

/// Severity, matching the four levels the host's aggregator understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Debug: request-level detail, off unless `MT_LOG_LEVEL=debug`.
    Debug,
    /// Info: state transitions worth a line (lease acquired, restore completed).
    Info,
    /// Warn: something recovered from, or a degraded-but-working condition.
    Warn,
    /// Error: a failure the operator may need to act on.
    Error,
}

impl Level {
    /// The lowercase name used in the JSON `level` field.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// Counters the host can scrape from `/internal/metrics`.
#[derive(Debug, Default)]
pub struct Counters {
    commands: AtomicU64,
    rejections: AtomicU64,
    batches: AtomicU64,
    batch_entries: AtomicU64,
}

impl Counters {
    /// One command dispatched.
    pub fn command(&self) {
        self.commands.fetch_add(1, Ordering::Relaxed);
    }

    /// One command rejected (any non-2xx outcome).
    pub fn rejection(&self) {
        self.rejections.fetch_add(1, Ordering::Relaxed);
    }

    /// One batch dispatched, carrying `entries` entries.
    pub fn batch(&self, entries: u64) {
        self.batches.fetch_add(1, Ordering::Relaxed);
        self.batch_entries.fetch_add(entries, Ordering::Relaxed);
    }

    /// The four counters, for the metrics endpoint.
    #[must_use]
    pub fn snapshot(&self) -> (u64, u64, u64, u64) {
        (
            self.commands.load(Ordering::Relaxed),
            self.rejections.load(Ordering::Relaxed),
            self.batches.load(Ordering::Relaxed),
            self.batch_entries.load(Ordering::Relaxed),
        )
    }
}

/// Writes one structured log line to stdout.
///
/// `fields` is a list of `(key, value)` pairs; a `null` value is emitted as JSON
/// `null` rather than omitted, so a reader can tell "absent" from "unknown".
pub fn line(level: Level, message: &str, fields: &[(&str, serde_json::Value)]) {
    if !enabled(level) {
        return;
    }
    let mut record = serde_json::Map::new();
    record.insert("ts".to_owned(), serde_json::Value::String(timestamp()));
    record.insert(
        "level".to_owned(),
        serde_json::Value::String(level.as_str().to_owned()),
    );
    record.insert(
        "service".to_owned(),
        serde_json::Value::String("storaged".to_owned()),
    );
    record.insert(
        "msg".to_owned(),
        serde_json::Value::String(message.to_owned()),
    );
    for (key, value) in fields {
        record.insert((*key).to_owned(), value.clone());
    }
    // A closed stdout must not take the only writer down with it.
    let _ = writeln!(std::io::stdout(), "{}", serde_json::Value::Object(record));
}

/// `info!` equivalent.
pub fn info(message: &str, fields: &[(&str, serde_json::Value)]) {
    line(Level::Info, message, fields);
}

/// `warn!` equivalent.
pub fn warn(message: &str, fields: &[(&str, serde_json::Value)]) {
    line(Level::Warn, message, fields);
}

/// `debug!` equivalent.
pub fn debug(message: &str, fields: &[(&str, serde_json::Value)]) {
    line(Level::Debug, message, fields);
}

/// The minimum level to emit, from `MT_LOG_LEVEL` (default `info`).
fn enabled(level: Level) -> bool {
    let minimum = match std::env::var("MT_LOG_LEVEL").as_deref() {
        Ok("debug") => Level::Debug,
        Ok("warn") => Level::Warn,
        Ok("error") => Level::Error,
        // Unset or unrecognized: `info`, which is what the host runs with in
        // production. A typo must not silence the service.
        _ => Level::Info,
    };
    level >= minimum
}

/// RFC 3339 UTC with second precision, from the system clock.
fn timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = now.as_secs();
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let remainder = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        remainder / 3600,
        (remainder % 3600) / 60,
        remainder % 60
    )
}

/// Howard Hinnant's `civil_from_days`: turns days-since-epoch into a calendar date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected dates from Python's `date(1970, 1, 1) + timedelta(days=n)`.
    #[test]
    fn days_become_dates() {
        for (days, expected) in [
            (-1, (1969, 12, 31)),
            (0, (1970, 1, 1)),
            (59, (1970, 3, 1)),
            (1095, (1972, 12, 31)),
            (10_957, (2000, 1, 1)),
            (18_321, (2020, 2, 29)),
            (18_687, (2021, 3, 1)),
            (20_747, (2026, 10, 21)),
            (2_932_896, (9999, 12, 31)),
        ] {
            assert_eq!(civil_from_days(days), expected, "day {days}");
        }
    }
}
