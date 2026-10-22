//! Handler state: what a request needs, and the config snapshot it sees.
//!
//! The SDK hands handlers `State<Arc<CatalogModule>>` (the module itself), and a
//! handler builds a [`Catalog`] view per request. That split is deliberate:
//!
//! * the module owns the lifecycle — one read-only database handle, one config mutex,
//!   one readiness flag, one write transport, one event publisher;
//! * a handler sees a **snapshot** — the same roots, `media_root`, scraper
//!   availability and writer for the whole request.
//!
//! Reading the roots and the scraper availability from two different generations
//! would let a `library_settings` answer describe a world that never existed, so
//! the snapshot is taken once, under the lock, before any query or command runs.
//!
//! # Why the writer is an `Arc`, not an `Option`
//!
//! ADR-006 makes storaged the only writer, so a module without one cannot fulfil a
//! write route at all. Modelling that as `Option<Arc<dyn WriteTransport>>` would put
//! the same `else { 503 }` in sixteen handlers; instead [`Catalog`] always carries a
//! writer, and "no writer configured" is [`crate::write::UnconfiguredTransport`],
//! which answers the same 503 a down storaged does. `02 §4`'s degradation table does
//! not distinguish the two, so the client sees one behaviour.
//!
//! # Why the library roots are a snapshot rather than a live `read_dir`
//!
//! `settings.get_all_media_roots()` hits the filesystem on **every** Python
//! request. A Rust module is a separate process from the gateway, so a per-request
//! `read_dir` would add a syscall per call and, worse, let the folder tree's shape
//! (flat versus one-node-per-library, DIFF-021) flip mid-session because a mount
//! appeared. The roots arrive through `config.changed` instead, which 02 §3.2
//! already defines as the refresh mechanism for exactly this.

use std::path::PathBuf;
use std::sync::Arc;

use mt_store::queries::ScraperAvailability;

use crate::db::CatalogDb;
use crate::write::{EventPublisher, NullPublisher, UnconfiguredTransport, WriteTransport};

/// Everything one request reads and writes.
///
/// Owned rather than borrowed: a `Catalog` is built per request from the module's
/// `Arc`s, and `Arc::clone` is one atomic increment. The alternative — a borrowed
/// view with a lifetime parameter threading through sixteen handler signatures —
/// buys nothing on a single-user server.
#[derive(Debug, Clone)]
pub struct Catalog {
    /// The read-only database, shared with the module. `None` when it never opened.
    pub db: Option<Arc<CatalogDb>>,
    /// The storaged transport every write route uses.
    pub writer: Arc<dyn WriteTransport>,
    /// The host transport every publishing route uses (`03 §5`).
    pub events: Arc<dyn EventPublisher>,
    /// The library roots (`settings.get_all_media_roots()`), sorted.
    pub library_roots: Vec<String>,
    /// `settings.media_root`, used by `/api/media-roots`'s synthetic item.
    pub media_root: String,
    /// What `_valid_scraper` needs to know about the runtime.
    pub scrapers: ScraperAvailability,
    /// The working directory a relative `media_root` resolves against.
    pub cwd: PathBuf,
    /// The module identity (`<id>@<gen>`): the lease holder and event source.
    pub identity: String,
}

impl Catalog {
    /// A state with no database and no writer, for a unit test of the pure helpers.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            db: None,
            writer: Arc::new(UnconfiguredTransport),
            events: Arc::new(NullPublisher),
            library_roots: Vec::new(),
            media_root: "/media".to_owned(),
            scrapers: ScraperAvailability::default(),
            cwd: PathBuf::from("/"),
            identity: "catalog@0".to_owned(),
        }
    }

    /// Replaces the database handle.
    #[must_use]
    pub fn with_db(mut self, db: Arc<CatalogDb>) -> Self {
        self.db = Some(db);
        self
    }

    /// Replaces the writer.
    #[must_use]
    pub fn with_writer(mut self, writer: Arc<dyn WriteTransport>) -> Self {
        self.writer = writer;
        self
    }

    /// Replaces the event publisher.
    #[must_use]
    pub fn with_events(mut self, events: Arc<dyn EventPublisher>) -> Self {
        self.events = events;
        self
    }

    /// Replaces the library roots.
    #[must_use]
    pub fn with_library_roots(mut self, roots: Vec<String>) -> Self {
        self.library_roots = roots;
        self
    }

    /// Replaces `settings.media_root`.
    #[must_use]
    pub fn with_media_root(mut self, media_root: impl Into<String>) -> Self {
        self.media_root = media_root.into();
        self
    }

    /// Replaces the scraper availability.
    #[must_use]
    pub fn with_scrapers(mut self, scrapers: ScraperAvailability) -> Self {
        self.scrapers = scrapers;
        self
    }

    /// Replaces the working directory used to resolve relative roots.
    #[must_use]
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = cwd.into();
        self
    }

    /// Replaces the module identity (`<module>@<generation>`).
    #[must_use]
    pub fn with_identity(mut self, identity: impl Into<String>) -> Self {
        self.identity = identity.into();
        self
    }

    /// The database, or the frozen 500 when it never opened.
    ///
    /// # Errors
    ///
    /// [`crate::failure::Failure::Internal`].
    pub fn require_db(&self) -> Result<&Arc<CatalogDb>, crate::failure::Failure> {
        self.db.as_ref().ok_or_else(|| {
            tracing::error!(
                "the catalog read path has no database handle; MT_DB_PATH was unset or the file \
                 could not be opened read-only"
            );
            crate::failure::Failure::internal()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_state_has_no_database_and_no_writer() {
        let state = Catalog::empty();
        assert!(state.db.is_none());
        assert!(!state.writer.is_configured());
        assert!(state.library_roots.is_empty());
        assert_eq!(state.media_root, "/media");
        assert_eq!(state.identity, "catalog@0");
        assert!(state.require_db().is_err());
    }

    #[test]
    fn builders_fill_in_what_a_request_needs() {
        let state = Catalog::empty()
            .with_library_roots(vec!["/media/library".to_owned()])
            .with_media_root("/srv/media")
            .with_cwd("/work")
            .with_identity("catalog@7");
        assert_eq!(state.library_roots, ["/media/library"]);
        assert_eq!(state.media_root, "/srv/media");
        assert_eq!(state.cwd, PathBuf::from("/work"));
        assert_eq!(state.identity, "catalog@7");
    }
}
