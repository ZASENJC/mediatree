//! 事件 id 与时间戳。

use std::time::{SystemTime, UNIX_EPOCH};

/// 新的 ULID：48 位毫秒时间加 80 位随机数。
#[must_use]
pub fn ulid() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut random = [0u8; 16];
    getrandom::fill(&mut random[6..]).expect("the system random source is available");
    let millis = u128::from(now_ms()) & 0xFFFF_FFFF_FFFF;
    let value = (millis << 80) | u128::from_be_bytes(random);
    (0..26)
        .rev()
        .map(|index| ALPHABET[((value >> (index * 5)) & 0x1f) as usize] as char)
        .collect()
}

/// 当前 UTC 时间，`YYYY-MM-DDTHH:MM:SS.sssZ`。
#[must_use]
pub fn timestamp() -> String {
    format_timestamp(now_ms())
}

/// Unix 毫秒。
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn format_timestamp(millis: u64) -> String {
    let seconds = millis / 1000;
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let clock = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        clock / 3600,
        clock % 3600 / 60,
        clock % 60,
        millis % 1000
    )
}

// Howard Hinnant 的 `civil_from_days`。
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, doy - (153 * mp + 2) / 5 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulids_are_valid_and_unique() {
        let ids: std::collections::BTreeSet<String> = (0..1000).map(|_| ulid()).collect();
        assert_eq!(ids.len(), 1000);
        assert!(ids.iter().all(|id| contracts::events::is_ulid(id)));
    }

    #[test]
    fn timestamps_match_known_instants() {
        assert_eq!(format_timestamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_timestamp(1_709_210_096_789),
            "2024-02-29T12:34:56.789Z"
        );
        assert!(contracts::events::is_iso8601_zulu(&timestamp()));
    }
}
