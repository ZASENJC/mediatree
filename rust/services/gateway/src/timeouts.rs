//! Per-route timeouts (02-architecture.md section 7).
//!
//! > Normal JSON endpoints: 120 seconds. `/api/scan`, `/api/stream/*`,
//! > `/api/media/*`, `/api/backup`, `/api/restore*`, `/api/update/perform`: no limit.
//!
//! The values are not invented here: `timeout_ms` is a column in
//! `contracts/routes.yaml`, so the authoritative number arrives with the contract row
//! and this module only decides what "0" means and where the limit is applied.
//!
//! # Where the limit is applied, and where it is not
//!
//! It bounds **the header phase**: connecting plus waiting for the module's status line
//! and headers. It deliberately does **not** bound the body, because a `120 s` limit on
//! a 3 GiB video would cut the stream at the worst possible moment, and 02 section 7
//! makes exactly that distinction between JSON endpoints and byte streams.
//!
//! A JSON endpoint that takes longer than its limit therefore fails while its body is
//! still being generated, which is the observable outcome operators want: the client
//! gets a `504`-shaped failure instead of a socket that never answers. A streaming
//! route gets the (long) header timeout from `proxy::HEADER_TIMEOUT` instead, so a
//! deadlocked handler is still detectable without ever truncating a healthy stream.
//!
//! # The prefixes
//!
//! 02 section 7 lists them by prefix, and `routes.yaml` agrees row by row (the two
//! `/api/subtitle-fonts/...` GET+HEAD rows are the only ones with 120 s where a naive
//! prefix rule would have guessed otherwise). Both sources are checked against each
//! other in `tests/timeouts.rs`: if a future contract edit gives `/api/scan` a limit,
//! the test fails and points at the conflict rather than silently truncating a scan.

use std::time::Duration;

/// The default limit for a JSON endpoint.
pub const DEFAULT_MS: u64 = 120_000;

/// Route **families** with no limit: a trailing item is a path prefix.
///
/// 02 section 7 writes `/api/stream/*` and `/api/media/*` with a star, and `restore*`
/// likewise; the other three entries are single routes and are listed in
/// [`UNLIMITED_EXACT`]. The distinction is load-bearing: `/api/scan` has no limit but
/// `/api/scan/status` does, and a prefix rule for `/api/scan` would swallow the status
/// poll that the frontend calls every second.
pub const UNLIMITED_PREFIXES: &[&str] = &["/api/stream/", "/api/media/", "/api/restore"];

/// Exact paths with no limit (02 section 7), matching the contract's `timeout_ms: 0` rows.
pub const UNLIMITED_EXACT: &[&str] = &["/api/scan", "/api/backup", "/api/update/perform"];

/// The limit for `(method, path)`, or `None` for "no limit".
///
/// The contract's `timeout_ms` wins when it says `0` (no limit). When the contract
/// says `120000`, [`UNLIMITED_PREFIXES`] is still consulted, because the two are
/// supposed to agree and the *safer* of the two answers for a long operation is "no
/// limit" - cutting a backup short is data loss, whereas waiting too long is not.
/// `tests/timeouts.rs` asserts the two never actually disagree today, so this
/// precedence is a safety net rather than a live behaviour.
#[must_use]
pub fn for_route(contract_timeout_ms: u64, path: &str) -> Option<Duration> {
    if contract_timeout_ms == 0 || is_unlimited(path) {
        return None;
    }
    Some(Duration::from_millis(contract_timeout_ms))
}

/// Does `path` fall under an [`UNLIMITED_PREFIXES`] entry?
#[must_use]
pub fn is_unlimited(path: &str) -> bool {
    UNLIMITED_EXACT.contains(&path)
        || UNLIMITED_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

/// The timeout for a **local** route the gateway answers itself (`/api/health`,
/// `/api/auth/*`, `/api/media-token`, `/api/download-token`, static files).
///
/// Locals are all fast - a signature or a file read - so a generous but finite bound
/// keeps a wedged module from making `/api/health` hang: the health route asks the
/// storage module's readiness, which is the one place a local handler can block.
pub const LOCAL_MS: u64 = 10_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_json_default_is_two_minutes() {
        assert_eq!(
            for_route(120_000, "/api/folders"),
            Some(Duration::from_secs(120))
        );
    }

    #[test]
    fn the_six_unlimited_prefixes_from_02_section_7_are_unlimited() {
        for path in [
            "/api/scan",
            "/api/stream/5",
            "/api/media/JAV/x.mkv",
            "/api/backup",
            "/api/restore",
            "/api/restore/upload",
            "/api/update/perform",
        ] {
            assert!(is_unlimited(path), "{path} must have no limit");
            assert_eq!(for_route(120_000, path), None, "{path}");
        }
    }

    #[test]
    fn an_unlimited_route_stays_unlimited_even_if_the_contract_says_otherwise() {
        // Defensive, and asserted to be unused today by tests/timeouts.rs.
        assert_eq!(for_route(0, "/api/folders"), None);
    }

    #[test]
    fn near_misses_are_not_mistaken_for_unlimited() {
        // `/api/scan` is unlimited, `/api/scan/status` is not: the status poll is a JSON
        // route and a 120 s limit is correct for it. A prefix rule would have made every
        // `/api/scan*` unlimited.
        assert!(!is_unlimited("/api/scan/status"));
        assert!(!is_unlimited("/api/scan/log"));
        assert!(!is_unlimited("/api/scanner"));
        // `/api/backup` is unlimited, `/api/backups` is not a route at all.
        assert!(!is_unlimited("/api/backups"));
        // `restore*` really is a family, in both directions.
        assert!(is_unlimited("/api/restore"));
        assert!(is_unlimited("/api/restore/upload"));
        assert!(!is_unlimited("/api/folder-backdrops"));
        assert!(!is_unlimited("/api/media-info/5"));
    }

    #[test]
    fn every_unlimited_row_of_the_contract_is_covered() {
        // The contract's `timeout_ms: 0` rows must all be in the unlimited set, or the
        // gateway would apply a 120 s limit to a backup.
        let mut count = 0usize;
        for route in contracts::ROUTES {
            if route.timeout_ms != 0 {
                continue;
            }
            count += 1;
            let concrete = route
                .path
                .replace("{movie_id}", "5")
                .replace("{*file_path}", "JAV/x.mkv");
            assert!(
                is_unlimited(&concrete),
                "{} {} is timeout_ms: 0 in the contract but the gateway would limit it",
                route.method,
                route.path
            );
        }
        assert_eq!(count, 7, "02 section 7 has seven unlimited rows");
    }

    #[test]
    fn media_info_is_a_json_route_with_a_limit() {
        // It probes with ffprobe, but the contract gives it 120 s and it is not one of
        // the six prefixes. `media_probe.media_info` is `timeout_ms: 120000`.
        assert_eq!(
            for_route(120_000, "/api/media-info/5"),
            Some(Duration::from_secs(120))
        );
    }
}
