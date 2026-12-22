//! Which module serves a request, and where it listens.
//!
//! Ownership comes from the contract (`contracts::routes::all()`); the host only says which
//! generation of a module is running and in what state. Both facts about a module live in
//! one immutable snapshot, so a request never sees the state of one generation together with
//! the socket of another.

use std::collections::BTreeMap;
use std::sync::Arc;

use contracts::{routes, Auth, Route};

/// What the host says about a module, reduced to what the gateway does with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleState {
    /// Forward.
    Ready,
    /// Starting, failing its readiness check, crashed or stopped.
    Unavailable,
    /// Switched off by the administrator.
    Disabled,
    /// Finishing old requests only.
    Draining,
}

impl ModuleState {
    /// May a new request be forwarded?
    #[must_use]
    pub fn accepts_traffic(self) -> bool {
        matches!(self, Self::Ready)
    }

    /// The host's spelling. Anything unknown gets no traffic.
    #[must_use]
    pub fn parse(state: &str) -> Self {
        match state {
            "ready" => Self::Ready,
            "disabled" => Self::Disabled,
            "draining" => Self::Draining,
            _ => Self::Unavailable,
        }
    }
}

/// One module's current generation.
#[derive(Clone, PartialEq, Eq)]
pub struct ModuleEndpoint {
    /// Module id, e.g. `catalog`.
    pub id: String,
    /// Generation.
    pub gen: u64,
    /// The Unix socket path.
    pub socket: String,
    /// Whether it may receive traffic right now.
    pub state: ModuleState,
    /// The token this generation expects. `None` for the host and storaged, which check the
    /// caller's own identity instead.
    pub token: Option<String>,
}

impl ModuleEndpoint {
    /// A ready endpoint that is called with the gateway's own token.
    #[must_use]
    pub fn new(id: impl Into<String>, gen: u64, socket: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            gen,
            socket: socket.into(),
            state: ModuleState::Ready,
            token: None,
        }
    }
}

impl std::fmt::Debug for ModuleEndpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModuleEndpoint")
            .field("id", &self.id)
            .field("gen", &self.gen)
            .field("socket", &self.socket)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// An immutable snapshot of the modules the host reported.
#[derive(Debug, Clone, Default)]
pub struct RoutingTable {
    modules: BTreeMap<String, ModuleEndpoint>,
}

impl RoutingTable {
    /// Nothing reported yet: every module route answers 503.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Build from a list of endpoints.
    #[must_use]
    pub fn with_modules(modules: impl IntoIterator<Item = ModuleEndpoint>) -> Self {
        let mut table = Self::default();
        for endpoint in modules {
            table.set(endpoint);
        }
        table
    }

    /// Insert or replace one module.
    pub fn set(&mut self, endpoint: ModuleEndpoint) {
        self.modules.insert(endpoint.id.clone(), endpoint);
    }

    /// The endpoint for `module`, if the host has reported one.
    #[must_use]
    pub fn module(&self, module: &str) -> Option<&ModuleEndpoint> {
        self.modules.get(module)
    }

    /// Where to forward `route`, or `None` while its owner takes no traffic.
    #[must_use]
    pub fn endpoint_for(&self, route: &Route) -> Option<&ModuleEndpoint> {
        self.module(route.owner)
            .filter(|endpoint| endpoint.state.accepts_traffic())
    }
}

/// The shared snapshot handle the router holds.
pub type SharedRoutes = Arc<arc_swap::ArcSwap<RoutingTable>>;

/// What the contract says about a method and path.
#[derive(Debug, Clone, Copy)]
pub enum Lookup {
    /// A route of the application.
    Found(&'static Route),
    /// The path exists with another method: `405` with this `Allow` value.
    WrongMethod(&'static str),
    /// The path exists without its trailing slash.
    TrailingSlash,
    /// No such path.
    Unknown,
}

/// Find the route for a normalised path the way Starlette's router does.
#[must_use]
pub fn lookup(method: &str, path: &str) -> Lookup {
    if let Some(route) = match_route(method, path) {
        return Lookup::Found(route);
    }
    // Python's handlers receive an empty catch-all name, so it is never redirected. Nothing
    // has that name.
    let unnamed = |method: &str| {
        routes::all().any(|route| {
            let parent = route.path.split_once("{*").map(|(parent, _)| parent);
            route.method == method && parent == Some(path)
        })
    };
    if unnamed(method) || (method == "HEAD" && unnamed("GET")) {
        return Lookup::Unknown;
    }
    if unnamed("GET") {
        return Lookup::WrongMethod("GET");
    }
    if let Some(route) = routes::all().find(|route| template_matches(route.path, path)) {
        // Starlette names only the first route of the path. GET and HEAD of a font are two
        // rows here and GET comes first there.
        return Lookup::WrongMethod(match route.method {
            "HEAD" => "GET",
            method => method,
        });
    }
    let bare = path.trim_end_matches('/');
    if bare.len() < path.len() && routes::all().any(|route| template_matches(route.path, bare)) {
        return Lookup::TrailingSlash;
    }
    Lookup::Unknown
}

/// Match `(method, path)` against the contract. `HEAD` falls back to the `GET` row.
#[must_use]
pub fn match_route(method: &str, path: &str) -> Option<&'static Route> {
    let find = |method: &str| {
        routes::all().find(|route| route.method == method && template_matches(route.path, path))
    };
    find(method).or_else(|| (method == "HEAD").then(|| find("GET")).flatten())
}

/// Does an axum template match a concrete path? `{name}` takes one non-empty segment,
/// `{*name}` one or more.
#[must_use]
pub fn template_matches(template: &str, path: &str) -> bool {
    let mut path = path.split('/');
    for expected in template.split('/') {
        let Some(segment) = path.next() else {
            return false;
        };
        if expected.starts_with("{*") {
            return !segment.is_empty();
        }
        let matches = if expected.starts_with('{') {
            !segment.is_empty()
        } else {
            segment == expected
        };
        if !matches {
            return false;
        }
    }
    path.next().is_none()
}

/// The auth level the contract declares for `(method, path)`.
#[must_use]
pub fn declared_auth(method: &str, path: &str) -> Option<Auth> {
    match_route(method, path).map(|route| route.auth)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_match_whole_paths() {
        for (template, path, expected) in [
            ("/api/folders", "/api/folders", true),
            ("/api/folders", "/api/folders/x", false),
            ("/api/folders", "/api/folders/", false),
            ("/api/detail/{movie_id}", "/api/detail/5", true),
            ("/api/detail/{movie_id}", "/api/detail/5/x", false),
            ("/api/detail/{movie_id}", "/api/detail/", false),
            ("/api/detail/{movie_id}", "/api/detail", false),
            ("/api/media/{*file_path}", "/api/media/JAV/a/b.jpg", true),
            ("/api/media/{*file_path}", "/api/media/", false),
        ] {
            assert_eq!(template_matches(template, path), expected, "{path}");
        }
    }

    #[test]
    fn every_contract_route_is_reachable_including_the_native_ones() {
        let mut count = 0;
        for route in routes::all() {
            let concrete: Vec<&str> = route
                .path
                .split('/')
                .map(|part| if part.starts_with('{') { "7" } else { part })
                .collect();
            let found = match_route(route.method, &concrete.join("/")).unwrap();
            assert_eq!(found.owner, route.owner, "{} {}", route.method, route.path);
            count += 1;
        }
        assert!(count > contracts::ROUTES.len());
    }

    /// Measured on the Python app with a signed-in client.
    #[test]
    fn wrong_methods_and_trailing_slashes_answer_like_starlette() {
        for (method, path, allow) in [
            ("DELETE", "/api/folders", "GET"),
            ("PATCH", "/api/movies/5", "PUT"),
            ("GET", "/api/auth/login", "POST"),
            ("POST", "/api/subtitle-fonts/default", "GET"),
            ("PUT", "/api/subtitle-fonts/x", "DELETE"),
            ("PUT", "/api/library-settings", "GET"),
            ("POST", "/api/subtitle-fonts/", "GET"),
            ("DELETE", "/api/media/", "GET"),
        ] {
            match lookup(method, path) {
                Lookup::WrongMethod(actual) => assert_eq!(actual, allow, "{method} {path}"),
                other => panic!("{method} {path}: {other:?}"),
            }
        }
        for path in ["/api/folders/", "/api/progress/5/", "/api/auth/login/"] {
            assert!(matches!(lookup("GET", path), Lookup::TrailingSlash));
        }
        for method in ["GET", "HEAD", "DELETE"] {
            let found = lookup(method, "/api/subtitle-fonts/");
            assert!(matches!(found, Lookup::Unknown), "{method}: {found:?}");
        }
        for path in [
            "/api/media/",
            "/api/stream/",
            "/api/stream",
            "/api/nope",
            "/",
        ] {
            assert!(matches!(lookup("GET", path), Lookup::Unknown), "{path}");
        }
    }

    #[test]
    fn head_uses_the_get_row() {
        assert_eq!(match_route("HEAD", "/api/health").unwrap().method, "GET");
        assert!(match_route("HEAD", "/api/auth/login").is_none());
    }

    #[test]
    fn only_a_ready_owner_receives_requests() {
        let route = match_route("GET", "/api/folders").unwrap();
        assert!(RoutingTable::empty().endpoint_for(route).is_none());
        for (state, forwards) in [
            ("ready", true),
            ("starting", false),
            ("degraded", false),
            ("draining", false),
            ("stopped", false),
            ("crashloop", false),
            ("disabled", false),
            ("something new", false),
        ] {
            let mut endpoint = ModuleEndpoint::new("catalog", 3, "/run/catalog.sock");
            endpoint.state = ModuleState::parse(state);
            let table = RoutingTable::with_modules([endpoint]);
            assert_eq!(table.endpoint_for(route).is_some(), forwards, "{state}");
        }
    }

    #[test]
    fn debug_output_hides_the_token() {
        let mut endpoint = ModuleEndpoint::new("catalog", 3, "/run/catalog.sock");
        endpoint.token = Some("feedface".to_owned());
        assert!(!format!("{endpoint:?}").contains("feedface"));
    }
}
