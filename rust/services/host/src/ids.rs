//! ULIDs and wall-clock timestamps.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or_default()
}

/// `YYYY-MM-DDTHH:MM:SS.sssZ`.
#[must_use]
pub fn iso8601(unix_ms: i64) -> String {
    let millis = u32::try_from(unix_ms.rem_euclid(1000)).unwrap_or_default();
    let text = crate::logs::format_asctime(unix_ms.div_euclid(1000), millis);
    format!("{}Z", text.replacen(' ', "T", 1).replacen(',', ".", 1))
}

/// The current time as [`iso8601`].
#[must_use]
pub fn now_iso() -> String {
    iso8601(now_ms())
}

/// A ULID: 48 bits of milliseconds, 80 random bits.
#[must_use]
pub fn ulid() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut random = [0u8; 16];
    // Ids need uniqueness, not secrecy: `events.id` and `tasks.id` are unique columns,
    // so a failing random source surfaces as a refused insert.
    let _ = mt_auth::getrandom::fill(&mut random[6..]);
    let millis = u64::try_from(now_ms()).unwrap_or_default();
    random[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    let value = u128::from_be_bytes(random);
    (0..26)
        .rev()
        .map(|index| ALPHABET[((value >> (index * 5)) & 0x1f) as usize] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulids_are_valid_unique_and_time_ordered() {
        let ids: Vec<String> = (0..1000).map(|_| ulid()).collect();
        assert!(ids.iter().all(|id| contracts::events::is_ulid(id)));
        let unique: std::collections::BTreeSet<&String> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
        assert!(ids[0][..10] <= ids[999][..10]);
    }

    #[test]
    fn timestamps_carry_milliseconds() {
        assert_eq!(iso8601(1_792_569_600_007), "2026-10-21T08:00:00.007Z");
        assert!(contracts::events::is_iso8601_zulu(&now_iso()));
    }
}
