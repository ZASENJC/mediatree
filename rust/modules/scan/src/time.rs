//! Folder times, written as `datetime.fromtimestamp(os.path.getmtime(folder))` prints them.

use std::time::{SystemTime, UNIX_EPOCH};

use jiff::tz::TimeZone;
use jiff::Timestamp;

/// The zone of the `TZ` variable or `/etc/localtime`.
pub(crate) fn local_zone() -> TimeZone {
    TimeZone::try_system()
        .or_else(|error| {
            // The C library gives `EST5EDT`, which newer systems have no file for, the US rules.
            let name = std::env::var("TZ").unwrap_or_default();
            TimeZone::posix(&format!("{name},M3.2.0,M11.1.0")).map_err(|_| error)
        })
        .unwrap_or_else(|error| {
            tracing::warn!("No usable time zone, folder times are stored in UTC: {error}");
            TimeZone::UTC
        })
}

/// `None` for the epoch itself, which file systems report when they have no time.
pub(crate) fn folder_time(modified: SystemTime, zone: &TimeZone) -> Option<String> {
    // Python goes through a float and rounds it to microseconds, which can reach the next second.
    let (seconds, nanos) = match modified.duration_since(UNIX_EPOCH) {
        Ok(after) => (after.as_secs() as f64, after.subsec_nanos()),
        Err(before) => {
            let before = before.duration();
            match before.subsec_nanos() {
                0 => (-(before.as_secs() as f64), 0),
                nanos => (-(before.as_secs() as f64) - 1.0, 1_000_000_000 - nanos),
            }
        }
    };
    let time = seconds + 1e-9 * f64::from(nanos);
    if time == 0.0 {
        return None;
    }
    let micros = (time.fract() * 1e6).round_ties_even();
    let carry = if micros >= 1e6 {
        1
    } else if micros < 0.0 {
        -1
    } else {
        0
    };
    let time = Timestamp::from_second(time.trunc() as i64 + carry).ok()?;
    let time = zone.to_datetime(time);
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        time.year(),
        time.month(),
        time.day(),
        time.hour(),
        time.minute(),
        time.second()
    ))
}
