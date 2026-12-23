//! Whether `browser.db` is damaged, so that nothing but a restore helps.
//!
//! Storaged knows when it could not open the file. Damage that comes later is met by whoever
//! reads the affected pages first: the module marks its answer (`DATABASE_DAMAGED_HEADER`)
//! and the gateway remembers it until `database.restored`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Body;
use contracts::Route;
use serde_json::Value;

use crate::gateway::Gateway;
use crate::{headers, proxy, timeouts};

const MAX_ANSWER: usize = 64 * 1024;

/// What the modules have reported.
#[derive(Debug, Default)]
pub(crate) struct Damage {
    restores: AtomicU64,
    /// One more than `restores` was when the reported request began. A restore settles every
    /// report about the database before it, also one that arrives afterwards.
    reported: AtomicU64,
}

impl Damage {
    /// To be read before a request is forwarded.
    pub(crate) fn restores(&self) -> u64 {
        self.restores.load(Ordering::SeqCst)
    }

    pub(crate) fn report(&self, restores: u64) {
        if self.reported.fetch_max(restores + 1, Ordering::SeqCst) <= restores {
            tracing::error!("a module found the database damaged");
        }
    }

    pub(crate) fn restored(&self) {
        self.restores.fetch_add(1, Ordering::SeqCst);
    }

    fn is_reported(&self) -> bool {
        self.reported.load(Ordering::SeqCst) > self.restores()
    }
}

/// The state of the database behind the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Database {
    Works,
    Damaged,
    /// Storaged is not ready.
    Unavailable,
}

impl Gateway {
    pub(crate) async fn database(&self) -> Database {
        if self.damage.is_reported() {
            return Database::Damaged;
        }
        match self.ask_storaged().await {
            Some(ready) if ready["damaged"] == true => Database::Damaged,
            Some(_) => Database::Works,
            None => Database::Unavailable,
        }
    }

    /// The answer of `/internal/ready`, if it is a `200`.
    async fn ask_storaged(&self) -> Option<Value> {
        let socket = self.config.storaged_socket.as_ref()?;
        let mut headers = headers::identity(&self.config.process, &self.config.internal_token);
        headers.push(("connection".to_owned(), "close".to_owned()));
        let request = proxy::UpstreamRequest {
            method: "GET".to_owned(),
            target: "/internal/ready".to_owned(),
            headers,
        };
        let limit = Some(Duration::from_millis(timeouts::LOCAL_MS));
        let forwarded = proxy::forward(socket, &request, Body::empty(), limit).await;
        let (head, stream) = forwarded.ok()?;
        let body = axum::body::to_bytes(stream.into_body(), MAX_ANSWER).await;
        (head.status == 200).then(|| serde_json::from_slice(&body.ok()?).ok())?
    }
}

/// Whether a failure of this route can come from a damaged database without saying so. Of the
/// others, `backup` gives its own reasons and is what repairs the damage.
pub(crate) fn may_hide_damage(route: &Route) -> bool {
    !matches!(route.owner, "backup" | "host" | "updater")
}
