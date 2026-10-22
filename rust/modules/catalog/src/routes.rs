//! The 29 rows `contracts/routes.yaml` assigns to `catalog`, as compile-time
//! constants.
//!
//! # Why this table exists at all
//!
//! Three readers must agree on the route set, and this table is the single source
//! they all read:
//!
//! * [`crate::manifest`] generates `module.json` from it, and
//!   `tests/manifest_file.rs` asserts the checked-in file is byte-identical to the
//!   generated document — so the shipped manifest cannot drift from the code;
//! * [`crate::module`] registers one handler per row, and `sdk::verify_routes`
//!   refuses the mount unless the registered ids, methods and paths equal the
//!   manifest's exactly (03-contracts.md §1);
//! * `cargo xtask check-routes` compares the shipped `module.json` against the
//!   contract in **both** directions, so a row missing here is a build failure
//!   rather than a 404 in production.
//!
//! # Read half vs write half
//!
//! [`READ_ROUTES`] is the 13 `GET`-shaped rows E1a delivered; [`WRITE_ROUTES`] is
//! the 16 mutations E1b adds. [`ROUTES`] is the concatenation in `routes.yaml`
//! order, and [`CONTRACT_ROUTE_COUNT`] pins the total so a reviewer can check the
//! ratio by reading a constant instead of counting.
//!
//! The split is not cosmetic: `tests/http_routes.rs` replays the A6 corpus against
//! the read half only, because the corpus's write cases need a storaged to write
//! to and are covered by `tests/writes.rs` instead.

/// One contract route this module serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// Contract route id, equal to `contracts/routes.yaml`'s `id`.
    pub id: &'static str,
    /// Upper-case HTTP method.
    pub method: &'static str,
    /// axum-syntax path (`{movie_id}` for a parameter).
    pub path: &'static str,
}

impl Route {
    const fn new(id: &'static str, method: &'static str, path: &'static str) -> Self {
        Self { id, method, path }
    }

    /// Whether this row mutates state, i.e. needs storaged.
    ///
    /// Not "the method is not GET": `catalog.library_verify` is a `POST` that only
    /// answers a question (its hash upgrade needs a storaged command, which E1c owns),
    /// so it belongs to the read half. Membership in [`WRITE_ROUTES`] is the definition.
    #[must_use]
    pub fn is_write(&self) -> bool {
        WRITE_ROUTES.iter().any(|write| write.id == self.id)
    }

    /// `"GET /api/folders"`, the spelling `routes.yaml` and `sdk::DeclaredRoute` use.
    #[must_use]
    pub fn signature(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

// --------------------------------------------------------------------------- //
// the 13 read rows (E1a)
// --------------------------------------------------------------------------- //

/// `catalog.setup_status` — `GET /api/setup/status`.
pub const SETUP_STATUS: Route = Route::new("catalog.setup_status", "GET", "/api/setup/status");
/// `catalog.library_settings.list` — `GET /api/library-settings`.
pub const LIBRARY_SETTINGS_LIST: Route = Route::new(
    "catalog.library_settings.list",
    "GET",
    "/api/library-settings",
);
/// `catalog.folders` — `GET /api/folders` (DIFF-021).
pub const FOLDERS: Route = Route::new("catalog.folders", "GET", "/api/folders");
/// `catalog.search` — `GET /api/search` (DIFF-061).
pub const SEARCH: Route = Route::new("catalog.search", "GET", "/api/search");
/// `catalog.movies` — `GET /api/movies` (DIFF-061).
pub const MOVIES: Route = Route::new("catalog.movies", "GET", "/api/movies");
/// `catalog.favorites` — `GET /api/favorites` (DIFF-061).
pub const FAVORITES: Route = Route::new("catalog.favorites", "GET", "/api/favorites");
/// `catalog.detail` — `GET /api/detail/{movie_id}` (DIFF-061).
pub const DETAIL: Route = Route::new("catalog.detail", "GET", "/api/detail/{movie_id}");
/// `catalog.folder_specials.get` — `GET /api/folder/specials`.
pub const FOLDER_SPECIALS_GET: Route =
    Route::new("catalog.folder_specials.get", "GET", "/api/folder/specials");
/// `catalog.media_roots` — `GET /api/media-roots`.
pub const MEDIA_ROOTS: Route = Route::new("catalog.media_roots", "GET", "/api/media-roots");
/// `catalog.library_passwords.list` — `GET /api/library-passwords`.
pub const LIBRARY_PASSWORDS_LIST: Route = Route::new(
    "catalog.library_passwords.list",
    "GET",
    "/api/library-passwords",
);
/// `catalog.library_verify` — `POST /api/library-verify`.
///
/// A `POST`, but a read: it answers "does this password match?" and changes
/// nothing except the transparent hash upgrade, which needs a storaged command and
/// is therefore only *reported* (see [`crate::handlers::library_verify`]).
pub const LIBRARY_VERIFY: Route =
    Route::new("catalog.library_verify", "POST", "/api/library-verify");
/// `catalog.categories.list` — `GET /api/categories`.
pub const CATEGORIES_LIST: Route = Route::new("catalog.categories.list", "GET", "/api/categories");
/// `catalog.review_queue.list` — `GET /api/review-queue` (DIFF-019).
pub const REVIEW_QUEUE_LIST: Route =
    Route::new("catalog.review_queue.list", "GET", "/api/review-queue");

// --------------------------------------------------------------------------- //
// the 16 write rows (E1b)
// --------------------------------------------------------------------------- //

/// `catalog.setup_save` — `POST /api/setup/save`.
///
/// Publishes `setup.completed` instead of Python's `asyncio.create_task`
/// (02-architecture.md §3.2).
pub const SETUP_SAVE: Route = Route::new("catalog.setup_save", "POST", "/api/setup/save");
/// `catalog.library_settings.save` — `POST /api/library-settings` (DIFF-014, DIFF-062).
pub const LIBRARY_SETTINGS_SAVE: Route = Route::new(
    "catalog.library_settings.save",
    "POST",
    "/api/library-settings",
);
/// `catalog.folder_edit` — `PUT /api/folder/edit` (**DIFF-030**).
pub const FOLDER_EDIT: Route = Route::new("catalog.folder_edit", "PUT", "/api/folder/edit");
/// `catalog.folder_delete` — `POST /api/folder/delete`.
///
/// The one catalog command 03-contracts.md §4.2 marks as needing a lease: it
/// deletes a whole subtree, which crosses row and table boundaries.
pub const FOLDER_DELETE: Route = Route::new("catalog.folder_delete", "POST", "/api/folder/delete");
/// `catalog.folder_watched` — `POST /api/folder/watched`.
pub const FOLDER_WATCHED: Route =
    Route::new("catalog.folder_watched", "POST", "/api/folder/watched");
/// `catalog.folder_specials.save` — `POST /api/folder/specials`.
pub const FOLDER_SPECIALS_SAVE: Route = Route::new(
    "catalog.folder_specials.save",
    "POST",
    "/api/folder/specials",
);
/// `catalog.movie_edit` — `PUT /api/movies/{movie_id}`.
pub const MOVIE_EDIT: Route = Route::new("catalog.movie_edit", "PUT", "/api/movies/{movie_id}");
/// `catalog.movie_delete` — `DELETE /api/movies/{movie_id}`.
pub const MOVIE_DELETE: Route =
    Route::new("catalog.movie_delete", "DELETE", "/api/movies/{movie_id}");
/// `catalog.library_passwords.save` — `POST /api/library-passwords`.
pub const LIBRARY_PASSWORDS_SAVE: Route = Route::new(
    "catalog.library_passwords.save",
    "POST",
    "/api/library-passwords",
);
/// `catalog.categories.create` — `POST /api/categories` (DIFF-051).
pub const CATEGORIES_CREATE: Route =
    Route::new("catalog.categories.create", "POST", "/api/categories");
/// `catalog.categories.update` — `PUT /api/categories/{cat_id}` (DIFF-051).
pub const CATEGORIES_UPDATE: Route = Route::new(
    "catalog.categories.update",
    "PUT",
    "/api/categories/{cat_id}",
);
/// `catalog.categories.delete` — `DELETE /api/categories/{cat_id}`.
pub const CATEGORIES_DELETE: Route = Route::new(
    "catalog.categories.delete",
    "DELETE",
    "/api/categories/{cat_id}",
);
/// `catalog.movie_tags.add` — `POST /api/movies/{movie_id}/tags`.
pub const MOVIE_TAGS_ADD: Route = Route::new(
    "catalog.movie_tags.add",
    "POST",
    "/api/movies/{movie_id}/tags",
);
/// `catalog.movie_tags.remove` — `DELETE /api/movies/{movie_id}/tags/{tag}`.
pub const MOVIE_TAGS_REMOVE: Route = Route::new(
    "catalog.movie_tags.remove",
    "DELETE",
    "/api/movies/{movie_id}/tags/{tag}",
);
/// `catalog.review_queue.approve` — `POST /api/review-queue/{movie_id}/approve`
/// (**DIFF-019**).
pub const REVIEW_QUEUE_APPROVE: Route = Route::new(
    "catalog.review_queue.approve",
    "POST",
    "/api/review-queue/{movie_id}/approve",
);
/// `catalog.review_queue.clear` — `POST /api/review-queue/clear` (**DIFF-019**).
pub const REVIEW_QUEUE_CLEAR: Route = Route::new(
    "catalog.review_queue.clear",
    "POST",
    "/api/review-queue/clear",
);

/// The 13 read rows E1a delivered, in `routes.yaml` order.
pub const READ_ROUTES: [Route; 13] = [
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

/// The 16 write rows E1b adds, in `routes.yaml` order.
pub const WRITE_ROUTES: [Route; 16] = [
    SETUP_SAVE,
    LIBRARY_SETTINGS_SAVE,
    FOLDER_EDIT,
    FOLDER_DELETE,
    FOLDER_WATCHED,
    FOLDER_SPECIALS_SAVE,
    MOVIE_EDIT,
    MOVIE_DELETE,
    LIBRARY_PASSWORDS_SAVE,
    CATEGORIES_CREATE,
    CATEGORIES_UPDATE,
    CATEGORIES_DELETE,
    MOVIE_TAGS_ADD,
    MOVIE_TAGS_REMOVE,
    REVIEW_QUEUE_APPROVE,
    REVIEW_QUEUE_CLEAR,
];

/// Every route this module serves, in `routes.yaml` order.
///
/// The order is the contract's, not the registration order: `sdk::verify_routes`
/// mounts in manifest order, and `tests/manifest_file.rs` compares the shipped
/// `module.json` against [`crate::manifest::catalog_manifest_json`], which walks
/// this array.
pub const ROUTES: [Route; CONTRACT_ROUTE_COUNT] = [
    SETUP_STATUS,
    SETUP_SAVE,
    LIBRARY_SETTINGS_LIST,
    LIBRARY_SETTINGS_SAVE,
    FOLDERS,
    SEARCH,
    MOVIES,
    FAVORITES,
    DETAIL,
    FOLDER_EDIT,
    FOLDER_DELETE,
    FOLDER_WATCHED,
    FOLDER_SPECIALS_GET,
    FOLDER_SPECIALS_SAVE,
    MOVIE_EDIT,
    MEDIA_ROOTS,
    LIBRARY_PASSWORDS_LIST,
    LIBRARY_PASSWORDS_SAVE,
    LIBRARY_VERIFY,
    CATEGORIES_LIST,
    CATEGORIES_CREATE,
    CATEGORIES_UPDATE,
    CATEGORIES_DELETE,
    MOVIE_TAGS_ADD,
    MOVIE_TAGS_REMOVE,
    MOVIE_DELETE,
    REVIEW_QUEUE_LIST,
    REVIEW_QUEUE_APPROVE,
    REVIEW_QUEUE_CLEAR,
];

/// How many rows `contracts/routes.yaml` assigns to `catalog`.
///
/// E1a served 13, E1b adds the other 16; the constant exists so the status file,
/// the tests and a reviewer can state the ratio without counting the table above.
pub const CONTRACT_ROUTE_COUNT: usize = 29;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn route_ids_and_signatures_are_unique() {
        let mut ids = BTreeSet::new();
        let mut signatures = BTreeSet::new();
        for route in ROUTES {
            assert!(ids.insert(route.id), "duplicate route id {}", route.id);
            assert!(
                signatures.insert(route.signature()),
                "duplicate route {}",
                route.signature()
            );
            assert!(
                route.path.starts_with("/api/"),
                "{} not under /api",
                route.path
            );
            assert!(
                matches!(route.method, "GET" | "POST" | "PUT" | "DELETE"),
                "{} has an unexpected method {}",
                route.id,
                route.method
            );
            assert!(
                route.id.starts_with("catalog."),
                "{} is not a catalog id",
                route.id
            );
        }
        assert_eq!(ids.len(), CONTRACT_ROUTE_COUNT);
    }

    #[test]
    fn the_table_is_the_contract_total() {
        assert_eq!(ROUTES.len(), CONTRACT_ROUTE_COUNT);
        assert_eq!(ROUTES.len(), 29);
        assert_eq!(READ_ROUTES.len() + WRITE_ROUTES.len(), ROUTES.len());
    }

    /// The read and write halves partition the table: every row is in exactly one,
    /// and the concatenation is `ROUTES` as a set.
    #[test]
    fn read_and_write_halves_partition_the_table() {
        let partitioned: BTreeSet<&str> = READ_ROUTES
            .iter()
            .chain(WRITE_ROUTES.iter())
            .map(|route| route.id)
            .collect();
        let whole: BTreeSet<&str> = ROUTES.iter().map(|route| route.id).collect();
        assert_eq!(partitioned, whole);
        for route in READ_ROUTES {
            assert!(!route.is_write(), "{} is in the read half", route.id);
        }
        for route in WRITE_ROUTES {
            assert!(route.is_write(), "{} is in the write half", route.id);
        }
    }

    /// `library_verify` is the only `POST` in the read half: it is a question, not
    /// a mutation. Its hash upgrade needs a storaged command, which is why it is
    /// classified by behaviour rather than by method.
    #[test]
    fn library_verify_is_the_only_read_post() {
        let posts: Vec<&str> = READ_ROUTES
            .iter()
            .filter(|route| route.method == "POST")
            .map(|route| route.id)
            .collect();
        assert_eq!(posts, ["catalog.library_verify"]);
    }

    /// Every write row carries a method that is not `GET`, and `DELETE` rows have
    /// no request body in the contract (`body: none`), which is what lets the
    /// handlers skip body parsing entirely.
    #[test]
    fn write_methods_match_the_contract() {
        let counts = |method: &str| {
            WRITE_ROUTES
                .iter()
                .filter(|route| route.method == method)
                .count()
        };
        assert_eq!(counts("POST"), 10);
        assert_eq!(counts("PUT"), 3);
        assert_eq!(counts("DELETE"), 3);
        assert_eq!(counts("GET"), 0);
    }
}
