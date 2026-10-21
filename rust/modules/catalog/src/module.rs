//! The [`sdk::Module`] implementation: lifecycle plus the 13 route registrations.
//!
//! # Two kinds of state, and why
//!
//! * **Immutable after start-up**: the manifest, the database handle, the working
//!   directory. Plain fields; nothing races on them.
//! * **Refreshed by the host**: the library roots, `media_root`, the scraper
//!   availability. `on_config_changed` rewrites them behind one `Mutex<LiveConfig>`.
//!
//! One mutex for the whole config, not one per field, because a request must see a
//! *consistent* snapshot: reading the roots from generation 7 and the scraper
//! availability from generation 8 would produce a `library-settings` answer that
//! never existed. `cargo xtask check-globals` forbids `Lazy<Mutex<…>>`; this mutex
//! is a field of the module object, which is the shape 06 red line 4 asks for.
//!
//! # Readiness
//!
//! `Readiness::Starting` until the database opens, then `Ready`. A module whose
//! database is missing stays `Starting` rather than `Degraded`: `/internal/ready`
//! then answers 503 and the gateway never routes to it, which is better than serving
//! 500s to a user. The handlers still answer 500 if a request somehow lands, because
//! that is what Python does when `browser.db` cannot be opened.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::Uri;
use axum::routing::{get, post};
use axum::Router;
use sdk::config::ConfigSnapshot;
use sdk::module::{Module, Readiness, StateSummary};
use sdk::routes::ModuleRoutes;
use sdk::{ModuleContext, ModuleManifest};

use crate::db::CatalogDb;
use crate::handlers::{self, respond};
use crate::manifest::catalog_manifest;
use crate::routes::{ReadRoute, READ_ROUTES};
use crate::state::Catalog;

/// Config the host republishes through `config.changed`.
#[derive(Debug, Clone)]
pub struct LiveConfig {
    /// `settings.get_all_media_roots()`.
    pub library_roots: Vec<String>,
    /// `settings.media_root`.
    pub media_root: String,
    /// `_valid_scraper`'s runtime inputs.
    pub scrapers: mt_store::queries::ScraperAvailability,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            library_roots: Vec::new(),
            media_root: "/media".to_owned(),
            scrapers: mt_store::queries::ScraperAvailability::default(),
        }
    }
}

impl LiveConfig {
    /// The view a handler reads.
    #[must_use]
    pub fn snapshot(&self) -> Catalog {
        Catalog::empty()
            .with_library_roots(self.library_roots.clone())
            .with_media_root(self.media_root.clone())
            .with_scrapers(self.scrapers.clone())
    }
}

/// The module object the SDK owns.
#[derive(Debug)]
pub struct CatalogModule {
    manifest: ModuleManifest,
    config: Mutex<LiveConfig>,
    db: Option<Arc<CatalogDb>>,
    cwd: std::path::PathBuf,
}

impl CatalogModule {
    /// Builds the module around an already-open database.
    #[must_use]
    pub fn new(db: Option<CatalogDb>, config: LiveConfig) -> Self {
        Self {
            manifest: catalog_manifest(),
            config: Mutex::new(config),
            db: db.map(Arc::new),
            cwd: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/")),
        }
    }

    /// Builds the module from a database path, the shape the runner uses.
    #[must_use]
    pub fn from_path(db_path: Option<&std::path::Path>, config: LiveConfig) -> Self {
        Self::new(CatalogDb::open_or_none(db_path), config)
    }

    /// Reads `MT_DB_PATH` off the context and builds the module.
    ///
    /// `MT_MEDIA_ROOT` seeds the library list; `on_config_changed` replaces it as
    /// soon as the host publishes a config version.
    #[must_use]
    pub fn from_context(context: &ModuleContext) -> Self {
        let mut config = LiveConfig::default();
        if let Some(root) = &context.media_root {
            config.media_root = root.to_string_lossy().into_owned();
            // `get_all_media_roots` walks the base directory; doing it once here
            // means a module started without a host still answers `/api/folders`
            // with the library list the user would expect.
            config.library_roots = crate::config::discover_library_roots(root);
        }
        Self::from_path(context.db_path.as_deref(), config)
    }

    /// The module behind the `Arc` the SDK wants.
    #[must_use]
    pub fn shared(module: Self) -> Arc<Self> {
        Arc::new(module)
    }

    /// The effective config, cloned so a handler never holds the lock across a
    /// query.
    #[must_use]
    pub fn config(&self) -> LiveConfig {
        match self.config.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// The handler state for one request: config snapshot + shared database.
    #[must_use]
    pub fn request_state(&self) -> Catalog {
        let mut state = self.config().snapshot().with_cwd(self.cwd.clone());
        if let Some(db) = &self.db {
            state = state.with_db(Arc::clone(db));
        }
        state
    }

    /// Whether the database opened.
    #[must_use]
    pub fn has_db(&self) -> bool {
        self.db.is_some()
    }
}

impl Module for CatalogModule {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        let mut routes = ModuleRoutes::new();
        for route in READ_ROUTES {
            routes = routes.route(
                route.id,
                route.method,
                route.path,
                handler_for(route, &self),
            );
        }
        routes
    }

    fn readiness(&self) -> Readiness {
        if self.db.is_some() {
            Readiness::Ready
        } else {
            Readiness::Starting {
                reason: "the catalog read path has no readable database yet (MT_DB_PATH); every \
                         route answers 500 until it opens"
                    .to_owned(),
            }
        }
    }

    fn state_summary(&self) -> StateSummary {
        StateSummary::with_checkpoint(serde_json::json!({
            "routes": READ_ROUTES.len(),
            "has_db": self.db.is_some(),
        }))
    }

    fn on_config_changed(&self, config: &ConfigSnapshot) {
        let mut guard = match self.config.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(root) = config
            .values
            .get("media_root")
            .and_then(serde_json::Value::as_str)
        {
            guard.media_root = root.to_owned();
            guard.library_roots = crate::config::discover_library_roots(std::path::Path::new(root));
        }
        if let Some(enabled) = config
            .values
            .get("enable_builtin_scraper_plugins")
            .and_then(serde_json::Value::as_bool)
        {
            // `_valid_scraper` (`database.py:99-106`) consults
            // `enable_builtin_scraper_plugins` *and* the `scraper_plugins` control
            // rows. This module's grant does not include that table, so the two
            // name lists stay at their defaults; the consequence (a disabled
            // built-in still reported by `/api/library-settings`) is recorded in
            // `docs/rust-refactor/lanes/E/E1a.md` §5.
            guard.scrapers.builtin_enabled = enabled;
        }
    }
}

/// Builds the axum `MethodRouter` for one declared route.
///
/// Written as one explicit arm per route rather than through a generic helper: the
/// four handler shapes (`(state)`, `(state, query)`, `(state, path)`,
/// `(state, body)`) have different arities, and a table over them would need a
/// trait object per request — measurable overhead for thirteen routes whose
/// wiring is written once.
fn handler_for(route: ReadRoute, module: &Arc<CatalogModule>) -> axum::routing::MethodRouter {
    macro_rules! query_route {
        ($handler:path) => {{
            let module = Arc::clone(module);
            get(
                move |State(module): State<Arc<CatalogModule>>, uri: Uri| async move {
                    let state = module.request_state();
                    respond($handler(&state, uri.query()))
                },
            )
            .with_state(module)
        }};
    }
    macro_rules! plain_route {
        ($handler:path) => {{
            let module = Arc::clone(module);
            get(move |State(module): State<Arc<CatalogModule>>| async move {
                let state = module.request_state();
                respond($handler(&state))
            })
            .with_state(module)
        }};
    }
    match route.id {
        id if id == crate::routes::SETUP_STATUS.id => plain_route!(handlers::setup_status),
        id if id == crate::routes::LIBRARY_SETTINGS_LIST.id => {
            plain_route!(handlers::library_settings_list)
        }
        id if id == crate::routes::FOLDERS.id => query_route!(handlers::folders),
        id if id == crate::routes::SEARCH.id => query_route!(handlers::search),
        id if id == crate::routes::MOVIES.id => query_route!(handlers::movies),
        id if id == crate::routes::FAVORITES.id => query_route!(handlers::favorites),
        id if id == crate::routes::FOLDER_SPECIALS_GET.id => {
            query_route!(handlers::folder_specials)
        }
        id if id == crate::routes::MEDIA_ROOTS.id => plain_route!(handlers::media_roots),
        id if id == crate::routes::LIBRARY_PASSWORDS_LIST.id => {
            plain_route!(handlers::library_passwords)
        }
        id if id == crate::routes::CATEGORIES_LIST.id => plain_route!(handlers::categories),
        id if id == crate::routes::REVIEW_QUEUE_LIST.id => query_route!(handlers::review_queue),
        id if id == crate::routes::DETAIL.id => {
            let module = Arc::clone(module);
            get(
                move |State(module): State<Arc<CatalogModule>>,
                      AxumPath(movie_id): AxumPath<String>| async move {
                    let state = module.request_state();
                    respond(handlers::detail(&state, &movie_id))
                },
            )
            .with_state(module)
        }
        id if id == crate::routes::LIBRARY_VERIFY.id => {
            let module = Arc::clone(module);
            post(
                move |State(module): State<Arc<CatalogModule>>, body: Bytes| async move {
                    let state = module.request_state();
                    respond(handlers::library_verify(&state, &body))
                },
            )
            .with_state(module)
        }
        other => unreachable!("every ReadRoute has a handler, missing {other:?}"),
    }
}

/// Builds a router over the module's business handlers **without** the SDK layers.
///
/// Used by the integration tests: the A6 corpus records the module's own answers,
/// and the gateway adds the internal token and `X-MT-Auth` headers, so a test that
/// presented them would be testing the SDK rather than the catalog. Production
/// always goes through [`sdk::Sdk::mount`], which is what the wiring test covers.
pub fn business_router(module: Arc<CatalogModule>) -> Router {
    let mut router = Router::new();
    for route in READ_ROUTES {
        router = router.route(route.path, handler_for(route, &module));
    }
    router
}
