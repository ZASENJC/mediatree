//! Per-route time limits. The numbers are the contract's `timeout_ms`; `0` means no limit.
//!
//! A limit is one total deadline, from connecting to the module to the last response byte.
//! Before the response headers it becomes a `503`, afterwards the body ends with an error.

use std::time::Duration;

/// The limit for a route, or `None` for "no limit".
#[must_use]
pub fn for_route(contract_timeout_ms: u32) -> Option<Duration> {
    (contract_timeout_ms > 0).then(|| Duration::from_millis(contract_timeout_ms.into()))
}

/// How long `/api/health` waits for the storage service.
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
    fn long_running_routes_have_no_limit() {
        let unlimited: Vec<&str> = contracts::routes::all()
            .filter(|route| for_route(route.timeout_ms).is_none())
            .map(|route| route.path)
            .collect();
        for path in [
            "/api/scan",
            "/api/stream/{movie_id}",
            "/api/media/{*file_path}",
            "/api/backup",
            "/api/restore",
            "/api/restore/upload",
            "/api/update/perform",
            "/api/events",
        ] {
            assert!(unlimited.contains(&path), "{path}");
        }
        assert!(!unlimited.contains(&"/api/scan/status"));
        assert_eq!(for_route(120_000), Some(Duration::from_secs(120)));
    }
}
