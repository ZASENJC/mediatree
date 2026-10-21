//! Time parsing and the relative-timestamp token.
//!
//! The token algorithm is a faithful port of `_rel_token` in
//! `tools/golden/build_golden_db.py` (A5) and `_relative_token` in
//! `tools/golden/catalog_queries.py` (B6): `contracts/diff-rules.yaml`
//! `normalization.timestamps.evidence` points at those two functions, so the
//! harness must produce byte-identical tokens. Two details matter:
//!
//! * Python's `%` and `//` on negative integers are *floor* based; Rust's are
//!   truncating. `rem_euclid` / `div_euclid` are used to match.
//! * Values further than `window_days` from now are **not** normalized. This is
//!   deliberate (a plot date in a title must not be masked), and it is what makes
//!   `movies.created_at = '2020-01-01 00:00:00'` compare verbatim.

/// Seconds since the Unix epoch for a civil date/time treated as UTC.
///
/// Howard Hinnant's `days_from_civil`; no chrono dependency, no timezone
/// database, no `localtime`. Golden tooling sets `TZ=UTC` for the same reason.
pub fn epoch_from_civil(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = month as i64;
    let day = day as i64;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    days * 86_400 + hour as i64 * 3_600 + minute as i64 * 60 + second as i64
}

/// Civil date/time for a Unix epoch, as `(year, month, day, hour, minute, second)`.
///
/// The inverse of [`epoch_from_civil`] (Howard Hinnant's `civil_from_days`). Used
/// to format report timestamps and to render the `<now±Ns>` tokens in human form,
/// without pulling in a timezone database.
pub fn civil_from_epoch(epoch: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = epoch.div_euclid(86_400);
    let seconds_of_day = epoch.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (
        year,
        month,
        day,
        (seconds_of_day / 3_600) as u32,
        ((seconds_of_day % 3_600) / 60) as u32,
        (seconds_of_day % 60) as u32,
    )
}

/// `%Y-%m-%d %H:%M:%S` for a Unix epoch.
///
/// Used by the report (a `run.started_at` that a human can read) and by the tests
/// that round-trip a timestamp through the same parser the rules file drives.
pub fn format_sqlite_datetime(epoch: i64) -> String {
    let (year, month, day, hour, minute, second) = civil_from_epoch(epoch);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

/// `%Y-%m-%dT%H:%M:%SZ` for a Unix epoch.
pub fn format_iso_datetime(epoch: i64) -> String {
    let (year, month, day, hour, minute, second) = civil_from_epoch(epoch);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// `%Y-%m-%d %H:%M:%S` (the SQLite `datetime('now')` shape).
pub fn parse_sqlite_datetime(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b' '
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = digits(&text[0..4])?;
    let month = digits(&text[5..7])? as u32;
    let day = digits(&text[8..10])? as u32;
    let hour = digits(&text[11..13])? as u32;
    let minute = digits(&text[14..16])? as u32;
    let second = digits(&text[17..19])? as u32;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    Some(epoch_from_civil(year, month, day, hour, minute, second))
}

/// `%Y-%m-%d`.
pub fn parse_iso_date(text: &str) -> Option<i64> {
    if text.len() != 10 || text.as_bytes()[4] != b'-' || text.as_bytes()[7] != b'-' {
        return None;
    }
    let year = digits(&text[0..4])?;
    let month = digits(&text[5..7])? as u32;
    let day = digits(&text[8..10])? as u32;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(epoch_from_civil(year, month, day, 0, 0, 0))
}

/// `%Y-%m-%dT%H:%M:%SZ`.
pub fn parse_iso_datetime(text: &str) -> Option<i64> {
    if text.len() != 20 || !text.ends_with('Z') || text.as_bytes()[10] != b'T' {
        return None;
    }
    let with_space = format!("{} {}", &text[..10], &text[11..19]);
    parse_sqlite_datetime(&with_space)
}

/// Try every format the rules file declares.
pub fn parse_any_timestamp(text: &str) -> Option<i64> {
    parse_sqlite_datetime(text)
        .or_else(|| parse_iso_datetime(text))
        .or_else(|| parse_iso_date(text))
}

fn digits(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

#[derive(Debug, Clone, Copy)]
pub struct Window {
    pub now: i64,
    pub now_window_seconds: i64,
    pub window_days: i64,
}

/// The relative token, or `None` when the value is outside the window.
pub fn relative_token(epoch: i64, window: Window) -> Option<String> {
    let delta = epoch - window.now;
    if delta.abs() > window.window_days * 86_400 {
        return None;
    }
    if delta.abs() <= window.now_window_seconds {
        return Some("<now>".to_string());
    }
    if delta.rem_euclid(86_400) == 0 {
        return Some(format!("<now{:+}d>", delta.div_euclid(86_400)));
    }
    if delta.rem_euclid(3_600) == 0 {
        return Some(format!("<now{:+}h>", delta.div_euclid(3_600)));
    }
    Some(format!("<now{:+}s>", delta))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(now: i64) -> Window {
        Window {
            now,
            now_window_seconds: 300,
            window_days: 60,
        }
    }

    #[test]
    fn epoch_matches_known_values() {
        assert_eq!(epoch_from_civil(1970, 1, 1, 0, 0, 0), 0);
        assert_eq!(epoch_from_civil(2020, 1, 1, 0, 0, 0), 1_577_836_800);
        assert_eq!(epoch_from_civil(2021, 3, 1, 12, 0, 0), 1_614_600_000);
    }

    #[test]
    fn civil_and_epoch_round_trip() {
        for epoch in [0, 1_577_836_800, 1_792_000_000, 1_792_582_640] {
            let (year, month, day, hour, minute, second) = civil_from_epoch(epoch);
            assert_eq!(
                epoch_from_civil(year, month, day, hour, minute, second),
                epoch,
                "{epoch} -> {year}-{month}-{day} {hour}:{minute}:{second}"
            );
        }
        assert_eq!(format_sqlite_datetime(0), "1970-01-01 00:00:00");
        assert_eq!(format_iso_datetime(1_577_836_800), "2020-01-01T00:00:00Z");
        assert_eq!(
            parse_sqlite_datetime(&format_sqlite_datetime(1_792_000_000)),
            Some(1_792_000_000)
        );
    }

    #[test]
    fn parses_the_formats_the_rules_declare() {
        assert_eq!(
            parse_sqlite_datetime("2020-01-01 00:00:00"),
            Some(1_577_836_800)
        );
        assert_eq!(parse_iso_date("2020-01-01"), Some(1_577_836_800));
        assert_eq!(
            parse_iso_datetime("2020-01-01T00:00:00Z"),
            Some(1_577_836_800)
        );
        assert_eq!(parse_sqlite_datetime("2020-01-01T00:00:00"), None);
        assert_eq!(parse_sqlite_datetime("2020-13-01 00:00:00"), None);
        assert_eq!(parse_any_timestamp("not a date"), None);
    }

    #[test]
    fn now_window_collapses_small_drifts() {
        let now = 1_792_000_000;
        assert_eq!(relative_token(now, window(now)).unwrap(), "<now>");
        assert_eq!(relative_token(now - 300, window(now)).unwrap(), "<now>");
        assert_eq!(
            relative_token(now + 400, window(now)).unwrap(),
            "<now+400s>"
        );
    }

    #[test]
    fn whole_days_and_hours_use_floor_semantics_like_python() {
        let now = 1_792_000_000;
        // Python: -86400 // 86400 == -1, -86400 % 86400 == 0
        assert_eq!(
            relative_token(now - 86_400, window(now)).unwrap(),
            "<now-1d>"
        );
        assert_eq!(
            relative_token(now + 172_800, window(now)).unwrap(),
            "<now+2d>"
        );
        assert_eq!(
            relative_token(now + 7_200, window(now)).unwrap(),
            "<now+2h>"
        );
    }

    #[test]
    fn values_outside_the_window_are_left_alone() {
        // This is what keeps fixtures/media rows (mtime 2020-01-01) verbatim.
        let now = 1_792_000_000;
        assert_eq!(relative_token(1_577_836_800, window(now)), None);
    }
}
