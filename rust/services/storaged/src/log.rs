//! Logging, without a logging dependency.
//!
//! # Why this is not `tracing`
//!
//! ADR-004 names `tracing` as the project's logging stack, and every module will use
//! it. `storaged` does not, for one concrete reason: adding `tracing` to
//! `storaged/Cargo.toml` changes `rust/Cargo.lock` (it pulls `tracing-attributes`
//! and a second `syn`), and `rust/Cargo.lock` belongs to lane C
//! (`06-collaboration.md` red line 1, `rust/Cargo.toml` lane table). A card must not
//! force an unrelated lock-file change onto another lane for a formatting
//! preference.
//!
//! There is also a design argument for this shape here specifically.
//! `03-contracts.md` §3.1 requires storaged to write JSON to stdout for the host to
//! aggregate, and the only structured fields this service emits are the scope, the
//! fence, the command name and the holder identity. A `tracing` subscriber would
//! need an encoder to produce that, while a `serde_json` line *is* that. When the
//! host lands (C4) and the whole workspace shares one subscriber, swapping this
//! module for `tracing` is a mechanical change confined to this file — and by then
//! the lock file is already being edited by that card.
//!
//! # The two rules this module enforces
//!
//! 1. **One line, one JSON object.** `03 §3.1`: "日志写到 stdout，由 host 统一聚合".
//!    A multi-line message breaks the host's line-oriented reader.
//! 2. **No secrets.** `08-verification.md` §4.5: "更新日志和 `status.json` 中不出现
//!    密码或 token 的原文". Nothing here logs a token, and
//!    [`crate::http::TOKEN_HEADER`]'s value never reaches this module.

use std::sync::atomic::{AtomicU64, Ordering};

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
///
/// Not a general metrics framework: three counters that answer "is this service
/// doing work, and is it rejecting anything?" are what an operator needs when a write
/// path stalls. They live in the `Service`, not in a process global (red line 4).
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
    // `serde_json::to_string` cannot fail for a `Map` of JSON values; the fallback
    // exists so a hypothetical failure still produces a log line rather than a panic
    // inside the logging path.
    match serde_json::to_string(&serde_json::Value::Object(record)) {
        Ok(text) => println!("{text}"),
        Err(_) => println!(
            "{{\"level\":\"error\",\"service\":\"storaged\",\"msg\":\"log serialization failed\"}}"
        ),
    }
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
///
/// Hand-formatted rather than using `chrono`/`time`: neither is a dependency of this
/// crate, and the only consumer is a log line. `05-data-compat.md`'s timestamp rules
/// are about *database* columns (SQLite's `datetime('now')`), not log fields, so this
/// is free to be simpler.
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
///
/// The algorithm is exact for the whole range of `i64` days and needs no lookup
/// tables; it is here rather than `chrono` for the reason in [`timestamp`].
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

    #[test]
    fn the_epoch_is_the_first_of_january_1970() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(1), (1970, 1, 2));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn leap_days_are_handled() {
        // Verified against Python's `datetime`: 2020-02-29 is day 18321 and
        // 2021-03-01 is day 18687.
        assert_eq!(civil_from_days(18_321), (2020, 2, 29));
        assert_eq!(civil_from_days(18_687), (2021, 3, 1));
    }

    /// The whole table is generated from Python, not hand-written.
    ///
    /// A hand-written date assertion is how a wrong constant survives: the first
    /// version of this test used `20768` for 2026-10-21 and failed, which is exactly
    /// the failure a silent off-by-N in a log timestamp would produce in production
    /// (a log line claiming the wrong day). The expected values below come from
    /// `datetime.date(1970, 1, 1) + timedelta(days=n)`.
    #[test]
    fn the_python_datetime_table_round_trips() {
        const CASES: &[(i64, (i64, u32, u32))] = &[
            (0, (1970, 1, 1)),
            (59, (1970, 3, 1)),
            (60, (1970, 3, 2)),
            (365, (1971, 1, 1)),
            (1095, (1972, 12, 31)),
            (10957, (2000, 1, 1)),
            (18321, (2020, 2, 29)),
            (18687, (2021, 3, 1)),
            (19000, (2022, 1, 8)),
            (20000, (2024, 10, 4)),
            (20747, (2026, 10, 21)),
            (20748, (2026, 10, 22)),
            (22000, (2030, 3, 27)),
            (2932896, (9999, 12, 31)),
        ];
        for (days, expected) in CASES {
            assert_eq!(civil_from_days(*days), *expected, "day {days}");
        }
    }

    #[test]
    fn a_known_date_round_trips() {
        // Verified against `datetime.date(1970, 1, 1) + timedelta(days=20747)`.
        assert_eq!(civil_from_days(20_747), (2026, 10, 21));
    }

    #[test]
    fn counters_start_at_zero_and_accumulate() {
        let counters = Counters::default();
        assert_eq!(counters.snapshot(), (0, 0, 0, 0));
        counters.command();
        counters.command();
        counters.rejection();
        counters.batch(5);
        assert_eq!(counters.snapshot(), (2, 1, 1, 5));
    }

    #[test]
    fn levels_are_ordered_so_the_threshold_works() {
        assert!(Level::Debug < Level::Info);
        assert!(Level::Info < Level::Warn);
        assert!(Level::Warn < Level::Error);
    }
}
