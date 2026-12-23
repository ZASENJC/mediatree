//! The frozen route table (03-contracts.md §1).
//!
//! [`ROUTES`] is generated from `contracts/routes.yaml` by
//! `tools/generate_routes.py` and committed, so the Rust build needs no YAML
//! parser. `tests/routes_parity.rs` re-reads the YAML with the project's subset
//! parser and compares every field, which is what keeps the two in step.
//!
//! # Why the table lives in the contract crate
//!
//! Two independent consumers must agree on it:
//!
//! * **C5 (gateway)** dispatches by `(method, path)` and enforces the frozen
//!   public allowlist. A module cannot make its own route public because the
//!   allowlist comes from here, not from `module.json` (ADR-007).
//! * **C3 (SDK)** checks that a module implements exactly the routes its manifest
//!   claims. 03 §1 says the host refuses to activate a module whose declared
//!   `routes` differ from the contract's, and this table is the contract side.
//!
//! Counts (ADR-013): 103 rows, 101 handler functions, 11 public rows, 2 GET+HEAD
//! pairs. `subtitles` has 11 rows for 9 handlers for exactly that reason.

/// The generated route table.
///
/// `ROUTES` and the two constants are re-exported from here, so callers use
/// `contracts::routes::ROUTES` rather than reaching into the generated module.
pub mod generated;

pub use generated::{
    BASELINE_COMMIT, CONTRACT_VERSION, NATIVE_ROUTES, ROUTES, STATIC_PUBLIC_PATHS,
};

/// Who may call a route, as declared by `routes[].auth` (03 §1).
///
/// The variants map one-to-one onto the values `contracts/routes.yaml` allows and
/// onto the `X-MT-Auth` header the gateway injects (03 §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Auth {
    /// A row on the gateway's frozen allowlist (ADR-007). Nothing under `/api`
    /// is public unless it appears here *and* in the gateway table.
    Public,
    /// An app session (Basic credentials or a signed Bearer token).
    App,
    /// An app session **or** a media token via `?token=` /
    /// `X-MediaTree-Media-Token` (`security.py` `MEDIA_ROUTE_PREFIXES`).
    Media,
    /// The DIFF-003 download-token level, used by `/api/backup`.
    Download,
}

impl Auth {
    /// The wire spelling, identical to the `auth` value in `routes.yaml` and to
    /// the `X-MT-Auth` header value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Auth::Public => "public",
            Auth::App => "app",
            Auth::Media => "media",
            Auth::Download => "download",
        }
    }

    /// Parses the wire spelling. Case-sensitive, because the contract is.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "public" => Some(Auth::Public),
            "app" => Some(Auth::App),
            "media" => Some(Auth::Media),
            "download" => Some(Auth::Download),
            _ => None,
        }
    }

    /// Whether a module has to implement authentication for this level.
    ///
    /// Always `false`: 03 §3.2 states modules do no authentication, the gateway
    /// does. A module only re-checks that `X-MT-Auth` is at least as strong as
    /// what its manifest declared, which is [`Auth::satisfies`].
    #[must_use]
    pub fn is_public(self) -> bool {
        matches!(self, Auth::Public)
    }

    /// Whether a request carrying `self` satisfies a route requiring `required`.
    ///
    /// The ordering is *not* a lattice: a media token proves media access, not an
    /// app session, so [`Auth::Media`] does not satisfy an [`Auth::App`] route even
    /// though it is "stronger" for playback. `download` is a single-use scoped
    /// token that only ever satisfies a download route. Public routes accept
    /// anything because the gateway already decided to forward the request.
    #[must_use]
    pub fn satisfies(self, required: Auth) -> bool {
        match required {
            Auth::Public => true,
            Auth::App => matches!(self, Auth::App),
            Auth::Media => matches!(self, Auth::App | Auth::Media),
            Auth::Download => matches!(self, Auth::Download),
        }
    }
}

/// One `(name, type)` path parameter, e.g. `("movie_id", "int")`.
pub type PathParam = (&'static str, &'static str);

/// One query parameter, in the order `routes.yaml` declares it.
///
/// `default` is the Python default as a string (`""`, `"0"`, `"created_desc"`, …)
/// so the table stays dependency-free; callers parse it with the declared `kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryParam {
    /// Parameter name as it appears in the query string.
    pub name: &'static str,
    /// `str` | `int` | `float` | `bool` — FastAPI's annotation.
    pub kind: &'static str,
    /// `required` in `routes.yaml` (a bare `name: int` with no default).
    pub required: bool,
    /// The Python default, rendered; `None` when the parameter is required.
    pub default: Option<&'static str>,
    /// `declared` (an explicit FastAPI `Query(...)`) or `implicit` (FastAPI
    /// infers it, e.g. `token` on media routes).
    pub source: &'static str,
}

/// One route row.
///
/// # What is *not* here
///
/// `routes.yaml`'s `notes` field is hand-written evidence for a reviewer: Python
/// snippets, `file:line` references and one literal SQL statement. It is not part
/// of the machine-readable contract, and compiling it would put SQL text inside a
/// non-storage crate — red line 3 of `06-collaboration.md`, which
/// `cargo xtask check-sql` enforces. The evidence stays in `routes.yaml`, which is
/// where 03 §1 says a reader looks for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// Stable contract id, e.g. `catalog.movies`. Also the harness case prefix.
    pub id: &'static str,
    /// HTTP method, upper-case.
    pub method: &'static str,
    /// Path in **axum 0.8** syntax (`{name}`, `{*name}`), per 03 §1.
    pub path: &'static str,
    /// Owning module id (02-architecture.md §2).
    pub owner: &'static str,
    /// Required auth level.
    pub auth: Auth,
    /// `0` means "no gateway timeout" (02 §7).
    pub timeout_ms: u32,
    /// `true` when the response is a byte stream (file, media, archive).
    pub stream: bool,
    /// `file:line` of the Python **decorator** at the baseline commit.
    pub python_handler: &'static str,
    /// `none` | `json-object` | `multipart`.
    pub request_body: &'static str,
    /// Path parameters, in declaration order.
    pub path_params: &'static [PathParam],
    /// Query parameters, in declaration order.
    pub query_params: &'static [QueryParam],
    /// Accepted JSON body keys. Empty for `none`; for `multipart` it lists the
    /// form fields (`file`, `data`).
    pub body_fields: &'static [&'static str],
    /// `endpoints.ts` method names that call this route.
    pub frontend_callers: &'static [&'static str],
    /// Approved DIFF ids that apply (09-diff-registry.md).
    pub diffs: &'static [&'static str],
}

impl Route {
    /// `"GET /api/movies"` — the form used in logs and error messages.
    #[must_use]
    pub fn signature(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    /// Route ids of the eleven public rows, in table order.
    #[must_use]
    pub fn is_public(&self) -> bool {
        self.auth.is_public()
    }

    /// Whether the response is a byte stream rather than JSON.
    #[must_use]
    pub fn is_stream(&self) -> bool {
        self.stream
    }

    /// The Python source file of the decorated handler, from `python_handler`.
    #[must_use]
    pub fn python_file(&self) -> &'static str {
        self.python_handler
            .rsplit_once(':')
            .map_or(self.python_handler, |(file, _)| file)
    }

    /// The decorator's line number, from `python_handler`.
    #[must_use]
    pub fn python_line(&self) -> Option<u32> {
        self.python_handler
            .rsplit_once(':')
            .and_then(|(_, line)| line.parse().ok())
    }
}

/// The Python-compatible routes followed by the ones only the Rust server has.
pub fn all() -> impl Iterator<Item = &'static Route> {
    ROUTES.iter().chain(NATIVE_ROUTES)
}

/// The route with `id`, if any.
#[must_use]
pub fn by_id(id: &str) -> Option<&'static Route> {
    all().find(|route| route.id == id)
}

/// The route for `(method, path)` in axum syntax, if any.
///
/// This is the gateway's dispatch lookup (C5). `method` is matched
/// case-insensitively because HTTP methods arrive upper-case but the signature is
/// also used against `routes.yaml`.
#[must_use]
pub fn by_method_path(method: &str, path: &str) -> Option<&'static Route> {
    all().find(|route| route.method.eq_ignore_ascii_case(method) && route.path == path)
}

/// Every row owned by `owner`, in table order: what its `module.json` must declare.
#[must_use]
pub fn by_owner(owner: &str) -> Vec<&'static Route> {
    all().filter(|route| route.owner == owner).collect()
}

/// Every `auth: public` row, in table order.
#[must_use]
pub fn public_routes() -> Vec<&'static Route> {
    ROUTES.iter().filter(|route| route.is_public()).collect()
}

/// Distinct owner ids, in first-appearance order.
#[must_use]
pub fn owners() -> Vec<&'static str> {
    let mut seen = Vec::new();
    for route in ROUTES {
        if !seen.contains(&route.owner) {
            seen.push(route.owner);
        }
    }
    seen
}

/// The `(file, path)` of every GET+HEAD pair: one Python handler carrying two
/// decorators (ADR-013 item 1).
///
/// The two rows carry *different* decorator line numbers (`…:202` for the HEAD
/// decorator, `…:203` for the GET one), so a pair is identified by file + path,
/// exactly as `rust/xtask/src/routes.rs:get_head_pairs` does. This is the rule
/// that makes 103 rows mean 101 handler functions.
#[must_use]
pub fn get_head_pairs() -> Vec<(&'static str, &'static str)> {
    let mut pairs = Vec::new();
    for head in ROUTES.iter().filter(|route| route.method == "HEAD") {
        let paired = ROUTES.iter().any(|other| {
            other.method == "GET"
                && other.python_file() == head.python_file()
                && other.path == head.path
        });
        if paired {
            pairs.push((head.python_file(), head.path));
        }
    }
    pairs
}

/// Number of distinct handler functions (ADR-013): `103 rows - 2 GET+HEAD pairs
/// = 101`.
#[must_use]
pub fn handler_function_count() -> usize {
    ROUTES.len() - get_head_pairs().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR-013 fixes all four numbers; a route change must go through a CCR and
    /// update them deliberately.
    #[test]
    fn adr_013_counts_hold() {
        assert_eq!(ROUTES.len(), 103, "route rows");
        assert_eq!(handler_function_count(), 101, "handler functions");
        assert_eq!(public_routes().len(), 11, "public rows");
        assert_eq!(
            STATIC_PUBLIC_PATHS.len(),
            4,
            "static public paths outside the 101"
        );
    }

    #[test]
    fn route_ids_are_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for route in ROUTES {
            assert!(seen.insert(route.id), "duplicate route id {}", route.id);
        }
    }

    #[test]
    fn method_path_pairs_are_unique() {
        // ADR-013 deliberately allows one *handler* to own GET+HEAD, but never
        // the same (method, path) twice: the gateway dispatches by that pair.
        let mut seen = std::collections::BTreeSet::new();
        for route in ROUTES {
            assert!(
                seen.insert((route.method, route.path)),
                "duplicate method+path {} {}",
                route.method,
                route.path
            );
        }
    }

    #[test]
    fn lookups_work() {
        let route = by_id("catalog.movies").expect("catalog.movies is in the table");
        assert_eq!(route.method, "GET");
        assert_eq!(route.path, "/api/movies");
        assert_eq!(route.owner, "catalog");
        assert_eq!(route.auth, Auth::App);
        assert_eq!(
            by_method_path("get", "/api/movies").map(|r| r.id),
            Some("catalog.movies")
        );
        assert!(by_method_path("POST", "/api/movies").is_none());
        assert!(by_id("no.such.route").is_none());
    }

    #[test]
    fn owner_totals_match_02_architecture() {
        // 02-architecture.md §2: subtitles has 11 rows for 9 handlers because of
        // its two GET+HEAD endpoints; every other owner's row count is its
        // handler count.
        let expected = [
            ("gateway", 6),
            ("host", 3),
            ("catalog", 29),
            ("user-state", 3),
            ("scan", 3),
            ("metadata", 27),
            ("artwork", 9),
            ("media-probe", 1),
            ("playback", 3),
            ("subtitles", 11),
            ("backup", 3),
            ("updater", 5),
        ];
        let mut total = 0;
        for (owner, rows) in expected {
            let actual = ROUTES.iter().filter(|route| route.owner == owner).count();
            assert_eq!(actual, rows, "{owner} row count");
            total += rows;
        }
        assert_eq!(total, 103);
        assert_eq!(owners().len(), expected.len());
    }

    /// The frozen public allowlist, byte for byte (security.py:37-44 and
    /// `EXPECTED_PUBLIC_ROUTES` in `rust/xtask/src/routes.rs`).
    #[test]
    fn public_allowlist_is_frozen() {
        let mut actual: Vec<String> = public_routes()
            .iter()
            .map(|route| format!("{} {}", route.method, route.path))
            .collect();
        actual.sort();
        let mut expected: Vec<String> = [
            "GET /api/health",
            "POST /api/auth/login",
            "POST /api/auth/setup",
            "GET /api/auth/status",
            "GET /api/cached-cover/{cache_key}",
            "GET /api/subtitle-fonts",
            "GET /api/subtitle-fonts/default",
            "HEAD /api/subtitle-fonts/default",
            "GET /api/subtitle-fonts/{*name}",
            "HEAD /api/subtitle-fonts/{*name}",
            "GET /api/version",
        ]
        .iter()
        .map(|entry| (*entry).to_string())
        .collect();
        expected.sort();
        assert_eq!(actual, expected);
    }

    #[test]
    fn public_routes_are_entirely_outside_the_api_scan_surface() {
        // Nothing that mutates data may be public; the allowlist above pins the
        // exact set, and this states the intent in behavioural terms.
        for route in public_routes() {
            assert_ne!(route.method, "DELETE", "{} must not be public", route.id);
            assert_ne!(route.method, "PUT", "{} must not be public", route.id);
            assert_ne!(route.method, "PATCH", "{} must not be public", route.id);
        }
    }

    /// `auth` is a *contract* ordering, not a strength ordering; pin the table.
    #[test]
    fn auth_satisfaction_rules() {
        assert!(Auth::Public.satisfies(Auth::Public));
        assert!(!Auth::Public.satisfies(Auth::App));

        assert!(Auth::App.satisfies(Auth::App));
        assert!(Auth::App.satisfies(Auth::Media));
        assert!(!Auth::App.satisfies(Auth::Download));

        // A media token is scoped to media delivery and must not unlock app
        // routes: `has_media_access()` and `has_app_auth()` are separate checks.
        assert!(Auth::Media.satisfies(Auth::Media));
        assert!(!Auth::Media.satisfies(Auth::App));

        assert!(Auth::Download.satisfies(Auth::Download));
        assert!(!Auth::Download.satisfies(Auth::App));
    }

    #[test]
    fn auth_wire_names_round_trip() {
        for auth in [Auth::Public, Auth::App, Auth::Media, Auth::Download] {
            assert_eq!(Auth::parse(auth.as_str()), Some(auth));
        }
        assert_eq!(Auth::parse("Public"), None);
        assert_eq!(Auth::parse(""), None);
    }

    /// §7 of 02-architecture.md: the long blocking routes have no gateway timeout.
    #[test]
    fn timeout_zero_covers_the_long_blocking_routes() {
        for id in [
            "scan.run",
            "playback.media_file",
            "playback.stream",
            "backup.create",
            "backup.restore",
            "backup.restore_upload",
            "updater.perform",
        ] {
            let route = by_id(id).unwrap_or_else(|| panic!("{id} missing"));
            assert_eq!(route.timeout_ms, 0, "{id} must not time out at the gateway");
        }
        // ADR-013 item 4: the five scrape endpoints stay at 120000.
        for id in [
            "metadata.movie_rescrape",
            "metadata.rescrape_folder",
            "metadata.search_scrape",
            "metadata.rescrape_folder_manual",
            "metadata.apply_folder_scrape",
        ] {
            let route = by_id(id).unwrap_or_else(|| panic!("{id} missing"));
            assert_eq!(route.timeout_ms, 120_000, "{id}");
        }
    }

    #[test]
    fn stream_routes_are_the_byte_serving_ones() {
        let streaming: Vec<&str> = ROUTES
            .iter()
            .filter(|route| route.is_stream())
            .map(|route| route.id)
            .collect();
        for id in ["playback.media_file", "playback.stream", "backup.create"] {
            assert!(streaming.contains(&id), "{id} must be a stream route");
        }
        for id in ["catalog.movies", "catalog.detail", "scan.status"] {
            assert!(!streaming.contains(&id), "{id} must not be a stream route");
        }
    }
}
