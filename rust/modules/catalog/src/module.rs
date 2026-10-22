//! The [`sdk::Module`] implementation: lifecycle plus the 29 route registrations.
//!
//! # Two kinds of state, and why
//!
//! * **Immutable after start-up**: the manifest, the read-only database handle, the
//!   write transport, the working directory. Plain fields; nothing races on them.
//! * **Refreshed by the host**: the library roots, `media_root`, the scraper
//!   availability. `on_config_changed` rewrites them behind one `Mutex<LiveConfig>`.
//!
//! One mutex for the whole config, not one per field, because a request must see a
//! *consistent* snapshot: reading the roots from generation 7 and the scraper
//! availability from generation 8 would produce a `library-settings` answer that
//! never existed. `cargo xtask check-globals` forbids `Lazy<Mutex<…>>`; this mutex is
//! a field of the module object, which is the shape 06 red line 4 asks for.
//!
//! # Readiness
//!
//! `Readiness::Starting` until the database opens, then `Ready`. A module whose
//! database is missing stays `Starting` rather than `Degraded`: `/internal/ready` then
//! answers 503 and the gateway never routes to it, which is better than serving 500s
//! to a user. The handlers still answer 500 if a request somehow lands, because that is
//! what Python does when `browser.db` cannot be opened.
//!
//! A **missing writer does not affect readiness**: `02 §4`'s degradation table gives
//! the write routes their own answer (`503 storage_unavailable`), and a catalog that
//! could still serve its thirteen read routes must not be taken out of rotation because
//! storaged is restarting.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::Uri;
use axum::routing::{delete, get, post, put};
use axum::Router;
use sdk::config::ConfigSnapshot;
use sdk::module::{Module, Readiness, StateSummary};
use sdk::routes::ModuleRoutes;
use sdk::{ModuleContext, ModuleManifest};

use crate::db::CatalogDb;
use crate::handlers::{self, respond};
use crate::manifest::catalog_manifest;
use crate::routes::{Route, ROUTES};
use crate::state::Catalog;
use crate::write::{
    EventPublisher, HostPublisher, NullPublisher, UdsTransport, UnconfiguredTransport,
    WriteTransport,
};
use crate::writes;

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
    /// The view a handler reads, without the module-owned pieces.
    ///
    /// The database, writer, `cwd` and identity are added by
    /// [`CatalogModule::request_state`], which is the only place that knows them.
    #[must_use]
    pub fn snapshot(&self) -> (Vec<String>, String, mt_store::queries::ScraperAvailability) {
        (
            self.library_roots.clone(),
            self.media_root.clone(),
            self.scrapers.clone(),
        )
    }
}

/// The module object the SDK owns.
pub struct CatalogModule {
    manifest: ModuleManifest,
    config: Mutex<LiveConfig>,
    db: Option<Arc<CatalogDb>>,
    writer: Arc<dyn WriteTransport>,
    events: Arc<dyn EventPublisher>,
    cwd: std::path::PathBuf,
    identity: String,
}

impl std::fmt::Debug for CatalogModule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CatalogModule")
            .field("manifest", &self.manifest.id)
            .field("has_db", &self.db.is_some())
            .field("writer", &self.writer)
            .field("events", &self.events)
            .field("identity", &self.identity)
            .finish()
    }
}

impl CatalogModule {
    /// Builds the module around an already-open database and a writer.
    #[must_use]
    pub fn new(db: Option<CatalogDb>, writer: Arc<dyn WriteTransport>, config: LiveConfig) -> Self {
        Self::with_events(db, writer, Arc::new(NullPublisher), config)
    }

    /// Builds the module with both outbound transports.
    ///
    /// Kept separate from [`CatalogModule::new`] because every test wants a writer and
    /// almost none wants a publisher; the three-argument constructor stays the common
    /// case without an `Option` chain at every call site.
    #[must_use]
    pub fn with_events(
        db: Option<CatalogDb>,
        writer: Arc<dyn WriteTransport>,
        events: Arc<dyn EventPublisher>,
        config: LiveConfig,
    ) -> Self {
        Self {
            manifest: catalog_manifest(),
            config: Mutex::new(config),
            db: db.map(Arc::new),
            writer,
            events,
            cwd: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/")),
            identity: "catalog@0".to_owned(),
        }
    }

    /// Builds the module from a database path, the shape the runner uses.
    ///
    /// A module built this way has **no writer**: the unit tests and the in-process
    /// mount must not need a storaged, and a write route then answers
    /// `503 storage_unavailable`, which is exactly what a real deployment says when
    /// storaged is down.
    #[must_use]
    pub fn from_path(db_path: Option<&std::path::Path>, config: LiveConfig) -> Self {
        Self::new(
            CatalogDb::open_or_none(db_path),
            Arc::new(UnconfiguredTransport),
            config,
        )
    }

    /// Reads `MT_DB_PATH` / `MT_STORAGED_SOCKET` off the context and builds the module.
    ///
    /// `MT_MEDIA_ROOT` seeds the library list; `on_config_changed` replaces it as soon
    /// as the host publishes a config version.
    #[must_use]
    pub fn from_context(context: &ModuleContext) -> Self {
        let mut config = LiveConfig::default();
        if let Some(root) = &context.media_root {
            config.media_root = root.to_string_lossy().into_owned();
            // `get_all_media_roots` walks the base directory; doing it once here means a
            // module started without a host still answers `/api/folders` with the
            // library list the user would expect.
            config.library_roots = crate::config::discover_library_roots(root);
        }
        let writer: Arc<dyn WriteTransport> = match UdsTransport::from_context(context) {
            Some(transport) => Arc::new(transport),
            None => {
                tracing::warn!(
                    variable = crate::write::STORAGED_SOCKET_ENV,
                    "no storaged socket: every write route will answer 503 storage_unavailable \
                     until the host sets it (03 section 3.1)"
                );
                Arc::new(UnconfiguredTransport)
            }
        };
        let events: Arc<dyn EventPublisher> = match HostPublisher::from_context(context) {
            Some(publisher) => Arc::new(publisher),
            None => {
                tracing::warn!(
                    "no MT_HOST_SOCKET: `setup.completed` and `library.settings_changed` will be                      dropped instead of published (03 section 3.5)"
                );
                Arc::new(NullPublisher)
            }
        };
        let mut module = Self::with_events(
            CatalogDb::open_or_none(context.db_path.as_deref()),
            writer,
            events,
            config,
        );
        module.identity = context.identity();
        module
    }

    /// The module behind the `Arc` the SDK wants.
    #[must_use]
    pub fn shared(module: Self) -> Arc<Self> {
        Arc::new(module)
    }

    /// Overrides the module identity (`<id>@<gen>`), which is the lease holder name and
    /// the event source.
    #[must_use]
    pub fn with_identity(mut self, identity: impl Into<String>) -> Self {
        self.identity = identity.into();
        self
    }

    /// The effective config, cloned so a handler never holds the lock across a query.
    #[must_use]
    pub fn config(&self) -> LiveConfig {
        match self.config.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// The handler state for one request: config snapshot + database + writer.
    #[must_use]
    pub fn request_state(&self) -> Catalog {
        let (library_roots, media_root, scrapers) = self.config().snapshot();
        Catalog {
            db: self.db.clone(),
            writer: Arc::clone(&self.writer),
            events: Arc::clone(&self.events),
            library_roots,
            media_root,
            scrapers,
            cwd: self.cwd.clone(),
            identity: self.identity.clone(),
        }
    }

    /// Whether the database opened.
    #[must_use]
    pub fn has_db(&self) -> bool {
        self.db.is_some()
    }

    /// Whether a storaged transport is configured.
    #[must_use]
    pub fn has_writer(&self) -> bool {
        self.writer.is_configured()
    }
}

impl Module for CatalogModule {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        let mut routes = ModuleRoutes::new();
        for route in ROUTES {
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
                reason:
                    "the catalog has no readable database yet (MT_DB_PATH); every route answers \
                         500 until it opens"
                        .to_owned(),
            }
        }
    }

    fn state_summary(&self) -> StateSummary {
        StateSummary::with_checkpoint(serde_json::json!({
            "routes": ROUTES.len(),
            "read_routes": crate::routes::READ_ROUTES.len(),
            "write_routes": crate::routes::WRITE_ROUTES.len(),
            "has_db": self.db.is_some(),
            "has_writer": self.writer.is_configured(),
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
            // rows. This module's grant does not include that table, so the two name
            // lists stay at their defaults; the consequence (a disabled built-in still
            // reported by `/api/library-settings`) is recorded in
            // `docs/rust-refactor/lanes/E/E1a.md` §5.
            guard.scrapers.builtin_enabled = enabled;
        }
    }
}

/// The request body, read once and handed to the handler as bytes.
///
/// A single extractor covers every POST/PUT route: the module parses it with
/// `crate::body::parse_dict_body`, which reproduces FastAPI's `dict` validation
/// (422 `missing` / `dict_type` / `json_invalid`) rather than axum's own `Json`
/// rejection. Taking `Bytes` is what keeps that decision here instead of in a layer.
type RawBody = Bytes;

/// Builds the axum `MethodRouter` for one declared route.
///
/// Written as one explicit arm per route rather than through a generic helper: the
/// handler shapes differ in arity (`(state)`, `(state, query)`, `(state, path)`,
/// `(state, body)`, `(state, path, body)`), and a table over them would need a trait
/// object per request — measurable overhead for twenty-nine routes whose wiring is
/// written once.
fn handler_for(route: Route, module: &Arc<CatalogModule>) -> axum::routing::MethodRouter {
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
        (@get $handler:path) => {{
            let module = Arc::clone(module);
            get(move |State(module): State<Arc<CatalogModule>>| async move {
                let state = module.request_state();
                respond($handler(&state))
            })
            .with_state(module)
        }};
        (@post $handler:path) => {{
            let module = Arc::clone(module);
            post(move |State(module): State<Arc<CatalogModule>>| async move {
                let state = module.request_state();
                respond($handler(&state))
            })
            .with_state(module)
        }};
    }
    macro_rules! body_route {
        ($method:ident, $handler:path) => {{
            let module = Arc::clone(module);
            $method(
                move |State(module): State<Arc<CatalogModule>>, body: RawBody| async move {
                    let state = module.request_state();
                    respond($handler(&state, &body))
                },
            )
            .with_state(module)
        }};
    }
    macro_rules! path_route {
        ($method:ident, $handler:path) => {{
            let module = Arc::clone(module);
            $method(
                move |State(module): State<Arc<CatalogModule>>, AxumPath(id): AxumPath<String>| async move {
                    let state = module.request_state();
                    respond($handler(&state, &id))
                },
            )
            .with_state(module)
        }};
    }
    macro_rules! path_body_route {
        ($method:ident, $handler:path) => {{
            let module = Arc::clone(module);
            $method(
                move |State(module): State<Arc<CatalogModule>>,
                      AxumPath(id): AxumPath<String>,
                      body: RawBody| async move {
                    let state = module.request_state();
                    respond($handler(&state, &id, &body))
                },
            )
            .with_state(module)
        }};
    }

    macro_rules! two_path_route {
        ($method:ident, $handler:path) => {{
            let module = Arc::clone(module);
            $method(
                move |State(module): State<Arc<CatalogModule>>,
                      AxumPath((id, tag)): AxumPath<(String, String)>| async move {
                    let state = module.request_state();
                    respond($handler(&state, &id, &tag))
                },
            )
            .with_state(module)
        }};
    }
    match route.id {
        // --- the 13 read rows --------------------------------------------- //
        id if id == crate::routes::SETUP_STATUS.id => plain_route!(@get handlers::setup_status),
        id if id == crate::routes::LIBRARY_SETTINGS_LIST.id => {
            plain_route!(@get handlers::library_settings_list)
        }
        id if id == crate::routes::FOLDERS.id => query_route!(handlers::folders),
        id if id == crate::routes::SEARCH.id => query_route!(handlers::search),
        id if id == crate::routes::MOVIES.id => query_route!(handlers::movies),
        id if id == crate::routes::FAVORITES.id => query_route!(handlers::favorites),
        id if id == crate::routes::FOLDER_SPECIALS_GET.id => {
            query_route!(handlers::folder_specials)
        }
        id if id == crate::routes::MEDIA_ROOTS.id => plain_route!(@get handlers::media_roots),
        id if id == crate::routes::LIBRARY_PASSWORDS_LIST.id => {
            plain_route!(@get handlers::library_passwords)
        }
        id if id == crate::routes::CATEGORIES_LIST.id => plain_route!(@get handlers::categories),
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

        // --- the 16 write rows -------------------------------------------- //
        id if id == crate::routes::SETUP_SAVE.id => body_route!(post, writes::setup_save),
        id if id == crate::routes::LIBRARY_SETTINGS_SAVE.id => {
            body_route!(post, writes::library_settings_save)
        }
        id if id == crate::routes::FOLDER_EDIT.id => body_route!(put, writes::folder_edit),
        id if id == crate::routes::FOLDER_DELETE.id => body_route!(post, writes::folder_delete),
        id if id == crate::routes::FOLDER_WATCHED.id => body_route!(post, writes::folder_watched),
        id if id == crate::routes::FOLDER_SPECIALS_SAVE.id => {
            body_route!(post, writes::folder_specials_save)
        }
        id if id == crate::routes::MOVIE_EDIT.id => path_body_route!(put, writes::movie_edit),
        id if id == crate::routes::MOVIE_DELETE.id => path_route!(delete, writes::movie_delete),
        id if id == crate::routes::LIBRARY_PASSWORDS_SAVE.id => {
            body_route!(post, writes::library_passwords_save)
        }
        id if id == crate::routes::CATEGORIES_CREATE.id => {
            body_route!(post, writes::categories_create)
        }
        id if id == crate::routes::CATEGORIES_UPDATE.id => {
            path_body_route!(put, writes::categories_update)
        }
        id if id == crate::routes::CATEGORIES_DELETE.id => {
            path_route!(delete, writes::categories_delete)
        }
        id if id == crate::routes::MOVIE_TAGS_ADD.id => {
            path_body_route!(post, writes::movie_tags_add)
        }
        id if id == crate::routes::MOVIE_TAGS_REMOVE.id => {
            two_path_route!(delete, writes::movie_tags_remove)
        }
        id if id == crate::routes::REVIEW_QUEUE_APPROVE.id => {
            path_route!(post, writes::review_queue_approve)
        }
        id if id == crate::routes::REVIEW_QUEUE_CLEAR.id => {
            plain_route!(@post writes::review_queue_clear)
        }
        other => unreachable!("every Route has a handler, missing {other:?}"),
    }
}

/// Builds a router over the module's business handlers **without** the SDK layers.
///
/// Used by the integration tests: the A6 corpus records the module's own answers, and
/// the gateway adds the internal token and `X-MT-Auth` headers, so a test that
/// presented them would be testing the SDK rather than the catalog. Production always
/// goes through [`sdk::Sdk::mount`], which is what the wiring test covers.
pub fn business_router(module: Arc<CatalogModule>) -> Router {
    let mut router = Router::new();
    for route in ROUTES {
        router = router.route(route.path, handler_for(route, &module));
    }
    router
}
