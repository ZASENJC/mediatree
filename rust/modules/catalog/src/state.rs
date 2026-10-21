//! Handler state: what a request needs, and the config snapshot it sees.
//!
//! The SDK hands handlers `State<Arc<CatalogModule>>` (the module itself), and a
//! handler builds a [`Catalog`] view per request. That split is deliberate:
//!
//! * the module owns the lifecycle — one database handle, one config mutex, one
//!   readiness flag;
//! * a handler sees a **snapshot** — the same roots, `media_root` and scraper
//!   availability for the whole request.
//!
//! Reading the roots and the scraper availability from two different generations
//! would let a `library_settings` answer describe a world that never existed, so
//! the snapshot is taken once, under the lock, before any query runs.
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

/// Everything one request reads.
#[derive(Debug, Clone)]
pub struct Catalog {
    /// The read-only database, shared with the module. `None` when it never opened.
    pub db: Option<Arc<CatalogDb>>,
    /// Library roots (`settings.get_all_media_roots()`), sorted.
    pub library_roots: Vec<String>,
    /// `settings.media_root`, used by `/api/media-roots`'s synthetic item.
    pub media_root: String,
    /// What `_valid_scraper` needs to know about the runtime.
    pub scrapers: ScraperAvailability,
    /// The working directory a relative `media_root` resolves against.
    pub cwd: PathBuf,
}

impl Catalog {
    /// A state with no database, for a unit test of the pure helpers.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            db: None,
            library_roots: Vec::new(),
            media_root: "/media".to_owned(),
            scrapers: ScraperAvailability::default(),
            cwd: PathBuf::from("/"),
        }
    }

    /// Replaces the database handle.
    #[must_use]
    pub fn with_db(mut self, db: Arc<CatalogDb>) -> Self {
        self.db = Some(db);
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
