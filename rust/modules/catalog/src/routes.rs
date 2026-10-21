//! The 13 read rows this card owns, as compile-time constants.
//!
//! # Why constants instead of a shipped `module.json`
//!
//! `contracts/routes.yaml` assigns **29** rows to `catalog`; this card implements
//! the 13 `GET`/read ones (E1b adds the writes, E1c the library settings and
//! password writes). Three checkers constrain how that half can be declared:
//!
//! * `cargo xtask check-routes` compares a `module.json` on disk against **every**
//!   row `routes.yaml` assigns to its `id` — a 13-row manifest would be reported
//!   as 16 missing routes;
//! * the SDK's `verify_routes` (03-contracts.md §1) requires the registered
//!   handlers to equal the manifest's `routes[]` exactly, so a manifest carrying
//!   all 29 rows could not be mounted with 13 handlers either;
//! * neither checker reads Rust constants, so a partial card can stay honest by
//!   keeping the table here and shipping `module.json` in E1b, when all 29 rows
//!   exist.
//!
//! The table below is therefore the single source of truth for this crate: the
//! manifest builder ([`crate::manifest`]), the `#[must_use]` route registration
//! and the tests all read it, so the three cannot drift.
//!
//! See `docs/rust-refactor/lanes/E/E1a.md` §4 for the decision record.

/// One contract route this module serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadRoute {
    /// Contract route id, equal to `contracts/routes.yaml`'s `id`.
    pub id: &'static str,
    /// Upper-case HTTP method.
    pub method: &'static str,
    /// axum-syntax path (`{movie_id}` for a parameter).
    pub path: &'static str,
}

impl ReadRoute {
    const fn new(id: &'static str, method: &'static str, path: &'static str) -> Self {
        Self { id, method, path }
    }
}

/// `catalog.setup_status` — `GET /api/setup/status`.
pub const SETUP_STATUS: ReadRoute =
    ReadRoute::new("catalog.setup_status", "GET", "/api/setup/status");
/// `catalog.library_settings.list` — `GET /api/library-settings`.
pub const LIBRARY_SETTINGS_LIST: ReadRoute = ReadRoute::new(
    "catalog.library_settings.list",
    "GET",
    "/api/library-settings",
);
/// `catalog.folders` — `GET /api/folders` (DIFF-021).
pub const FOLDERS: ReadRoute = ReadRoute::new("catalog.folders", "GET", "/api/folders");
/// `catalog.search` — `GET /api/search` (DIFF-061).
pub const SEARCH: ReadRoute = ReadRoute::new("catalog.search", "GET", "/api/search");
/// `catalog.movies` — `GET /api/movies` (DIFF-061).
pub const MOVIES: ReadRoute = ReadRoute::new("catalog.movies", "GET", "/api/movies");
/// `catalog.favorites` — `GET /api/favorites` (DIFF-061).
pub const FAVORITES: ReadRoute = ReadRoute::new("catalog.favorites", "GET", "/api/favorites");
/// `catalog.detail` — `GET /api/detail/{movie_id}` (DIFF-061).
pub const DETAIL: ReadRoute = ReadRoute::new("catalog.detail", "GET", "/api/detail/{movie_id}");
/// `catalog.folder_specials.get` — `GET /api/folder/specials`.
pub const FOLDER_SPECIALS_GET: ReadRoute =
    ReadRoute::new("catalog.folder_specials.get", "GET", "/api/folder/specials");
/// `catalog.media_roots` — `GET /api/media-roots`.
pub const MEDIA_ROOTS: ReadRoute = ReadRoute::new("catalog.media_roots", "GET", "/api/media-roots");
/// `catalog.library_passwords.list` — `GET /api/library-passwords`.
pub const LIBRARY_PASSWORDS_LIST: ReadRoute = ReadRoute::new(
    "catalog.library_passwords.list",
    "GET",
    "/api/library-passwords",
);
/// `catalog.library_verify` — `POST /api/library-verify`.
///
/// A read: it answers "does this password match?" and never changes state except
/// for the transparent hash upgrade, which needs a storaged command (E1c) and is
/// therefore only *reported* here (see [`crate::module`]).
pub const LIBRARY_VERIFY: ReadRoute =
    ReadRoute::new("catalog.library_verify", "POST", "/api/library-verify");
/// `catalog.categories.list` — `GET /api/categories`.
pub const CATEGORIES_LIST: ReadRoute =
    ReadRoute::new("catalog.categories.list", "GET", "/api/categories");
/// `catalog.review_queue.list` — `GET /api/review-queue` (DIFF-019).
pub const REVIEW_QUEUE_LIST: ReadRoute =
    ReadRoute::new("catalog.review_queue.list", "GET", "/api/review-queue");

/// Every read route this card implements, in `routes.yaml` order.
pub const READ_ROUTES: [ReadRoute; 13] = [
    SETUP_STATUS,
    LIBRARY_SETTINGS_LIST,
    FOLDERS,
    SEARCH,
    MOVIES,
    FAVORITES,
    DETAIL,
    FOLDER_SPECIALS_GET,
    MEDIA_ROOTS,
    LIBRARY_PASSWORDS_LIST,
    LIBRARY_VERIFY,
    CATEGORIES_LIST,
    REVIEW_QUEUE_LIST,
];

/// How many rows `contracts/routes.yaml` assigns to `catalog` in total.
///
/// E1a serves 13 of them; the remaining 16 are E1b/E1c. Kept as a constant so the
/// status file, the tests and a reviewer can state the ratio without counting.
pub const CONTRACT_ROUTE_COUNT: usize = 29;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn route_ids_are_unique_and_paths_well_formed() {
        let mut ids = BTreeSet::new();
        for route in READ_ROUTES {
            assert!(ids.insert(route.id), "duplicate route id {}", route.id);
            assert!(
                route.path.starts_with("/api/"),
                "{} not under /api",
                route.path
            );
            assert!(
                route.method == "GET" || route.method == "POST",
                "{} has an unexpected method",
                route.id
            );
            assert!(
                route.id.starts_with("catalog."),
                "{} is not a catalog id",
                route.id
            );
        }
        assert_eq!(ids.len(), READ_ROUTES.len());
    }

    #[test]
    fn read_half_is_smaller_than_the_contract() {
        assert!(READ_ROUTES.len() < CONTRACT_ROUTE_COUNT);
        assert_eq!(READ_ROUTES.len(), 13);
    }

    /// `library_verify` is the only `POST`: it is a question, not a mutation.
    #[test]
    fn only_library_verify_is_a_post() {
        let posts: Vec<&str> = READ_ROUTES
            .iter()
            .filter(|route| route.method != "GET")
            .map(|route| route.id)
            .collect();
        assert_eq!(posts, ["catalog.library_verify"]);
    }
}
