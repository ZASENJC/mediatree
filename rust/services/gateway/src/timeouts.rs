//! Per-route timeouts (02-architecture.md section 7).
//!
//! > Normal JSON endpoints: 120 seconds. `/api/scan`, `/api/stream/*`,
//! > `/api/media/*`, `/api/backup`, `/api/restore*`, `/api/update/perform`: no limit.
//!
//! The values are not invented here: `timeout_ms` is a column in
//! `contracts/routes.yaml`, so the authoritative number arrives with the contract row
//! and this module only decides what "0" means and where the limit is applied.
//!
//! A nonzero duration is one total deadline, from UDS connect through the last response
//! byte. Before headers it produces the normal module-unavailable envelope; after headers
//! a body timeout is a stream error. Zero bypasses both header and body timers.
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

/// A representation change can buffer a small prefix or produce additional frames after
/// the upstream socket completes. Keep the originating route's deadline through delivery.
#[derive(Clone, Copy)]
pub(crate) struct RouteDeadline {
    end: tokio::time::Instant,
    module: &'static str,
}
impl RouteDeadline {
    pub(crate) fn new(end: tokio::time::Instant, module: &'static str) -> Self {
        Self { end, module }
    }

    pub(crate) async fn transform(
        self,
        work: impl std::future::Future<Output = axum::response::Response>,
    ) -> axum::response::Response {
        use axum::body::{Body, HttpBody};
        use http_body_util::StreamBody;
        let result = tokio::time::timeout_at(self.end, work).await;
        let Ok(response) = result else {
            return crate::local::module_unavailable(self.module);
        };
        if tokio::time::Instant::now() >= self.end {
            return crate::local::module_unavailable(self.module);
        }
        if response.body().is_end_stream() {
            return response;
        }
        let footer = response
            .extensions()
            .get::<crate::compression::GzipFooter>()
            .cloned();
        response.map(|body| Body::new(StreamBody::new(TimedFrames::new(self.end, body, footer))))
    }
}

/// Own the transformed body until EOF, cancellation or deadline. The timer is weakly
/// linked to the consumer and drops the codec and its upstream even while nobody polls.
struct TimedFrames {
    source: std::sync::Arc<std::sync::Mutex<Option<axum::body::Body>>>,
    timer: tokio::task::JoinHandle<()>,
    end: tokio::time::Instant,
    done: bool,
    footer: Option<crate::compression::GzipFooter>,
}
impl TimedFrames {
    fn new(
        end: tokio::time::Instant,
        body: axum::body::Body,
        footer: Option<crate::compression::GzipFooter>,
    ) -> Self {
        let source = std::sync::Arc::new(std::sync::Mutex::new(Some(body)));
        let weak = std::sync::Arc::downgrade(&source);
        let timer = tokio::spawn(async move {
            tokio::time::sleep_until(end).await;
            if let Some(source) = weak.upgrade() {
                source.lock().unwrap_or_else(|p| p.into_inner()).take();
            }
        });
        Self {
            source,
            timer,
            end,
            done: false,
            footer,
        }
    }
}
impl Drop for TimedFrames {
    fn drop(&mut self) {
        self.timer.abort();
    }
}
impl futures_util::Stream for TimedFrames {
    // Use the existing Frame type via http-body-util's Stream implementation.
    type Item = <http_body_util::BodyStream<axum::body::Body> as futures_util::Stream>::Item;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use axum::body::HttpBody;
        use std::{future::Future, pin::Pin, task::Poll};
        if self.done {
            return Poll::Ready(None);
        }
        let expired = || {
            axum::Error::new(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "route deadline elapsed",
            ))
        };
        let mut last = false;
        let poll = {
            let mut source = self.source.lock().unwrap_or_else(|p| p.into_inner());
            match source.as_mut() {
                None => Poll::Ready(Some(Err(expired()))),
                Some(body) => match Pin::new(&mut *body).poll_frame(cx) {
                    Poll::Ready(None) => Poll::Ready(None),
                    _ if tokio::time::Instant::now() >= self.end => {
                        Poll::Ready(Some(Err(expired())))
                    }
                    other => {
                        last = body.is_end_stream()
                            || self
                                .footer
                                .as_ref()
                                .is_some_and(|footer| footer.delivered());
                        other
                    }
                },
            }
        };
        if poll.is_pending() {
            if Pin::new(&mut self.timer).poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.done = true;
            return Poll::Ready(Some(Err(expired())));
        }
        if last || !matches!(poll, Poll::Ready(Some(Ok(_)))) {
            self.done = true;
            self.timer.abort();
            self.source.lock().unwrap_or_else(|p| p.into_inner()).take();
        }
        poll
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_transformed_last_frame_delivered_on_time_has_stable_eof() {
        use axum::{body::Body, response::Response};
        use http_body_util::BodyExt;
        let deadline = RouteDeadline::new(
            tokio::time::Instant::now() + Duration::from_secs(1),
            "catalog",
        );
        let mut response = deadline
            .transform(std::future::ready(Response::new(Body::from("ok"))))
            .await;
        let bytes = response
            .body_mut()
            .frame()
            .await
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap();
        assert_eq!(bytes, "ok");
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(response.body_mut().frame().await.is_none());
    }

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
