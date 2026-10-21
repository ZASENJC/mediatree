//! The immutable routing snapshot behind [`arc_swap::ArcSwap`].
//!
//! 04-hot-swap.md section 4: "the route table is an immutable snapshot, swapped
//! atomically through `ArcSwap`; requests already being forwarded hold the old
//! snapshot and a swap does not interrupt them" and "the gateway uses a UDS
//! connection pool **per generation**, and an old generation's pool is closed when
//! its drain completes".
//!
//! So a [`RoutingTable`] carries two things per module:
//!
//! * the *generation* and the socket path of the process currently serving it, and
//! * whether the host currently considers that module usable.
//!
//! Both live in the same snapshot on purpose. Reading "which generation" and "is it
//! ready" from two different structures is how a request ends up forwarded to a
//! process the host has just declared degraded (04 section 1: `degraded` means the
//! gateway stops forwarding and answers 503).
//!
//! # What the gateway does *not* decide
//!
//! Which module owns a path comes from `contracts::routes::ROUTES`, generated from
//! `contracts/routes.yaml` (03-contracts.md section 1). The gateway never invents a
//! route and never derives one by prefix: a path that is not in the contract has no
//! owner, which is exactly what a 404 for `/assetsfoo/api/folders` needs after
//! DIFF-068 made it app-authenticated.

use std::collections::BTreeMap;
use std::sync::Arc;

use contracts::{Auth, Route, ROUTES};

/// Lifecycle states that change what the gateway does with a module's routes
/// (04-hot-swap.md section 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleState {
    /// Process is up and `/internal/ready` passed: forward.
    Ready,
    /// Alive but failing readiness, or restarting.
    ///
    /// `starting` and `degraded` both land here: neither may receive traffic, and
    /// 04 section 4 requires a `503` rather than a connection error (a 502 would
    /// look like a gateway bug to the frontend and to the harness).
    Unavailable,
    /// Explicitly `disabled` by an operator: also a 503, but logged differently.
    Disabled,
    /// `draining` after a swap: the *old* generation still serves requests it
    /// already accepted, but new ones go to the new generation, so the routing
    /// table would point at the new socket already.
    Draining,
}

impl ModuleState {
    /// May a new request be forwarded?
    #[must_use]
    pub fn accepts_traffic(self) -> bool {
        matches!(self, Self::Ready)
    }

    /// The `state` value `/api/modules` reports (03 section 7).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Unavailable => "degraded",
            Self::Disabled => "disabled",
            Self::Draining => "draining",
        }
    }
}

/// One module's current generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleEndpoint {
    /// Module id, e.g. `catalog`.
    pub id: String,
    /// Generation, monotonically increasing (03-contracts.md section 3.1).
    pub gen: u64,
    /// The UDS path: `/run/mediatree/<id>/<gen>.sock`.
    pub socket: String,
    /// Whether it may receive traffic right now.
    pub state: ModuleState,
}

impl ModuleEndpoint {
    /// Build one.
    #[must_use]
    pub fn new(id: impl Into<String>, gen: u64, socket: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            gen,
            socket: socket.into(),
            state: ModuleState::Ready,
        }
    }

    /// The path 03-contracts.md section 3.1 fixes.
    #[must_use]
    pub fn socket_for(id: &str, gen: u64) -> String {
        format!("/run/mediatree/{id}/{gen}.sock")
    }
}

/// An immutable snapshot: route ownership plus the module generations.
///
/// Cheap to clone (`Arc`), which is what makes it safe to hold one across a long
/// streaming response: the snapshot cannot change underneath, and the generation it
/// names stays alive until the drain completes.
#[derive(Debug, Clone, Default)]
pub struct RoutingTable {
    modules: BTreeMap<String, ModuleEndpoint>,
}

impl RoutingTable {
    /// An empty table: every API route answers 503 `module_unavailable`.
    ///
    /// This is the correct state at boot, before the host has reported anything: a
    /// gateway that guessed "ready" would forward into sockets that do not exist.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Build from a list of endpoints.
    #[must_use]
    pub fn with_modules(modules: impl IntoIterator<Item = ModuleEndpoint>) -> Self {
        let mut table = Self::default();
        for endpoint in modules {
            table.modules.insert(endpoint.id.clone(), endpoint);
        }
        table
    }

    /// Insert or replace one module (used when building a new snapshot).
    pub fn set(&mut self, endpoint: ModuleEndpoint) {
        self.modules.insert(endpoint.id.clone(), endpoint);
    }

    /// The endpoint for `module`, if the host has reported one.
    #[must_use]
    pub fn module(&self, module: &str) -> Option<&ModuleEndpoint> {
        self.modules.get(module)
    }

    /// Every module, for `/api/modules`.
    pub fn modules(&self) -> impl Iterator<Item = &ModuleEndpoint> {
        self.modules.values()
    }

    /// Number of known modules.
    #[must_use]
    pub fn len(&self) -> usize {
        self.modules.len()
    }

    /// Is the table empty?
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Which route owns `(method, path)` and where to send it.
    ///
    /// Matching is on the **concrete request path**, against the axum templates in
    /// `contracts::ROUTES`, so `{movie_id}` and `{*file_path}` are resolved here
    /// rather than by the router: the gateway has to know the owner *before* it can
    /// choose a socket, and it deliberately has no axum router of its own for
    /// public paths (the modules serve them).
    ///
    /// The returned route is the contract row, which is where `auth`, `timeout_ms`
    /// and `stream` come from - one authoritative place, per 03 section 1.
    #[must_use]
    pub fn resolve(&self, method: &str, path: &str) -> Resolution<'_> {
        let Some(route) = match_route(method, path) else {
            return Resolution::Unknown;
        };
        let Some(endpoint) = self.modules.get(route.owner) else {
            // The contract names an owner the host has never reported. 02 section 4
            // makes that a 503 rather than a 404: the route exists, its module just
            // is not running.
            return Resolution::Unavailable {
                route,
                module: route.owner,
                endpoint: None,
            };
        };
        if !endpoint.state.accepts_traffic() {
            return Resolution::Unavailable {
                route,
                module: route.owner,
                endpoint: Some(endpoint),
            };
        }
        Resolution::Owned { route, endpoint }
    }
}

/// What [`RoutingTable::resolve`] found.
#[derive(Debug)]
pub enum Resolution<'a> {
    /// Forward to this module.
    Owned {
        /// The contract row (auth level, timeout, stream flag).
        route: &'static Route,
        /// Where to forward.
        endpoint: &'a ModuleEndpoint,
    },
    /// The path is not in `contracts/routes.yaml`: 404.
    Unknown,
    /// The path belongs to a module that may not receive traffic: 503.
    Unavailable {
        /// The contract row.
        route: &'static Route,
        /// Module id, for the `module` field of the envelope.
        module: &'static str,
        /// The host's endpoint, when it has one at all.
        endpoint: Option<&'a ModuleEndpoint>,
    },
}

/// Match `(method, path)` against the contract's axum templates.
///
/// `HEAD` falls back to a `GET` row when no `HEAD` row exists, which is the only
/// method fallback the contract needs: `subtitles.fonts.default` declares both, and
/// every other route relies on axum's automatic `GET` → `HEAD` handling.
#[must_use]
pub fn match_route(method: &str, path: &str) -> Option<&'static Route> {
    if let Some(route) = ROUTES.iter().find(|route| {
        route.method.eq_ignore_ascii_case(method) && template_matches(route.path, path)
    }) {
        return Some(route);
    }
    if method.eq_ignore_ascii_case("HEAD") {
        return ROUTES
            .iter()
            .find(|route| route.method == "GET" && template_matches(route.path, path));
    }
    None
}

/// Does an axum template match a concrete path?
///
/// Two parameter shapes exist in `contracts/routes.yaml`: `{name}` (one segment) and
/// `{*name}` (one or more segments, i.e. a catch-all). A `{*name}` template also
/// matches the empty remainder? It does not: `/api/media/` with nothing after the
/// slash is not a media file, and Python's route for it is the catch-all with an
/// empty path, which the module answers with its own 404. Matching it here keeps the
/// *auth* decision identical either way, because `/api/media/` is in
/// `MEDIA_ROUTE_PREFIXES` too.
#[must_use]
pub fn template_matches(template: &str, path: &str) -> bool {
    let mut template_segments = template.split('/');
    let mut path_segments = path.split('/');
    loop {
        match (template_segments.next(), path_segments.next()) {
            (None, None) => return true,
            (Some(template_segment), Some(path_segment)) => {
                if let Some(name) = template_segment.strip_prefix("{*") {
                    debug_assert!(name.ends_with('}'), "malformed catch-all in {template}");
                    // A catch-all consuming the rest is fine; it must consume at
                    // least one segment.
                    return !path_segment.is_empty();
                }
                if template_segment.starts_with('{') && template_segment.ends_with('}') {
                    // A single-segment parameter never matches an empty segment:
                    // `/api/movies/` is not `/api/movies/{id}`.
                    if path_segment.is_empty() {
                        return false;
                    }
                    continue;
                }
                if template_segment != path_segment {
                    return false;
                }
            }
            // One side ran out before the other.
            _ => return false,
        }
    }
}

/// The shared snapshot handle the router holds.
pub type SharedRoutes = Arc<arc_swap::ArcSwap<RoutingTable>>;

/// Build the shared handle.
#[must_use]
pub fn shared(table: RoutingTable) -> SharedRoutes {
    Arc::new(arc_swap::ArcSwap::from_pointee(table))
}

/// Load the current snapshot. The `Guard` keeps it alive for the request, which is
/// the property 04 section 4 asks for.
#[must_use]
pub fn load(routes: &SharedRoutes) -> arc_swap::Guard<Arc<RoutingTable>> {
    routes.load()
}

/// Which auth level the contract assigns to `(method, path)`.
///
/// This is the *declared* level, used to sanity-check the allowlist: a path the
/// contract marks `public` must be on the frozen table, and one it does not must not
/// be. `cargo xtask check-public` proves the same thing statically; this is the
/// runtime half that makes an accidental allowlist edit impossible to ship quietly.
#[must_use]
pub fn declared_auth(method: &str, path: &str) -> Option<Auth> {
    match_route(method, path).map(|route| route.auth)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_match_the_way_the_contract_needs() {
        assert!(template_matches("/api/folders", "/api/folders"));
        assert!(!template_matches("/api/folders", "/api/folders/x"));
        assert!(template_matches("/api/detail/{movie_id}", "/api/detail/5"));
        assert!(!template_matches(
            "/api/detail/{movie_id}",
            "/api/detail/5/x"
        ));
        assert!(!template_matches("/api/detail/{movie_id}", "/api/detail/"));
        assert!(template_matches(
            "/api/media/{*file_path}",
            "/api/media/media/JAV/SNIS-001/poster.jpg"
        ));
        assert!(!template_matches("/api/media/{*file_path}", "/api/media/"));
        assert!(template_matches(
            "/api/subtitle-fonts/{*name}",
            "/api/subtitle-fonts/SourceHanSansCN-Bold.ttf"
        ));
    }

    #[test]
    fn the_contract_lookup_finds_the_public_rows() {
        // Every one of the eleven public rows must resolve to a contract entry,
        // otherwise the gateway would 404 a route Python serves.
        for (method, path) in contracts::routes::public_routes()
            .iter()
            .map(|route| (route.method, route.path))
        {
            // Substitute a plausible value for the parameters.
            let concrete = path
                .replace("{cache_key}", "4bcf61ea241051a2")
                .replace("{*name}", "SourceHanSansCN-Bold.ttf");
            assert!(
                match_route(method, &concrete).is_some(),
                "{method} {path} does not resolve"
            );
        }
    }

    #[test]
    fn head_falls_back_to_get() {
        assert!(match_route("HEAD", "/api/subtitle-fonts/default").is_some());
        assert!(match_route("HEAD", "/api/health").is_some());
    }

    #[test]
    fn unknown_paths_have_no_owner() {
        assert!(match_route("GET", "/assets/index-abc.js").is_none());
        assert!(match_route("GET", "/api/nope").is_none());
        assert!(match_route("GET", "/assetsfoo/api/folders").is_none());
    }

    #[test]
    fn a_missing_module_is_unavailable_not_unknown() {
        let table = RoutingTable::empty();
        match table.resolve("GET", "/api/folders") {
            Resolution::Unavailable {
                module, endpoint, ..
            } => {
                assert_eq!(module, "catalog");
                assert!(endpoint.is_none());
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
    }

    #[test]
    fn a_degraded_module_is_not_forwarded_to() {
        let mut endpoint =
            ModuleEndpoint::new("catalog", 3, ModuleEndpoint::socket_for("catalog", 3));
        endpoint.state = ModuleState::Unavailable;
        let table = RoutingTable::with_modules([endpoint]);
        match table.resolve("GET", "/api/folders") {
            Resolution::Unavailable {
                module, endpoint, ..
            } => {
                assert_eq!(module, "catalog");
                // The socket is known but must not be used.
                assert_eq!(
                    endpoint.map(|e| e.socket.as_str()),
                    Some("/run/mediatree/catalog/3.sock")
                );
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
    }

    #[test]
    fn a_ready_module_owns_its_routes() {
        let table = RoutingTable::with_modules([ModuleEndpoint::new(
            "catalog",
            4,
            ModuleEndpoint::socket_for("catalog", 4),
        )]);
        match table.resolve("GET", "/api/folders") {
            Resolution::Owned { route, endpoint } => {
                assert_eq!(route.id, "catalog.folders");
                assert_eq!(endpoint.gen, 4);
            }
            other => panic!("expected Owned, got {other:?}"),
        }
    }

    #[test]
    fn the_socket_path_shape_is_the_contract_one() {
        assert_eq!(
            ModuleEndpoint::socket_for("catalog", 7),
            "/run/mediatree/catalog/7.sock"
        );
    }
}
