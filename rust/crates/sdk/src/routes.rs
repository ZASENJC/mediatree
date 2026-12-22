//! 模块的路由声明，以及与清单的核对：id、方法、路径必须完全一致，否则拒绝启动。
//! 鉴权级别只从清单读取，注册时没有地方可以改。

use std::collections::{BTreeMap, BTreeSet};

use axum::handler::Handler;
use axum::http::Method;
use axum::routing::{on, MethodFilter, MethodRouter};

use crate::error::MountError;
use crate::ModuleManifest;

/// One route a module registers, as both the router and the manifest see it.
///
/// `method` is upper-case; `path` is the axum path (`/api/movies`,
/// `/api/detail/{movie_id}`). [`DeclaredRoute::new`] normalises the method so a
/// caller cannot register `get` and compare against `GET`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct DeclaredRoute {
    /// HTTP method, upper-case.
    pub method: String,
    /// axum-syntax path.
    pub path: String,
}

impl DeclaredRoute {
    /// Builds a declared route, upper-casing the method.
    #[must_use]
    pub fn new(method: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            method: method.into().to_uppercase(),
            path: path.into(),
        }
    }

    /// `"GET /api/movies"` — kept identical to
    /// [`contracts::routes::Route::signature`] so log lines and error messages read
    /// the same across the gateway, the host and a module.
    #[must_use]
    pub fn signature(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

impl std::fmt::Display for DeclaredRoute {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.signature())
    }
}

/// One registered handler.
#[derive(Clone)]
struct Registration {
    route: DeclaredRoute,
    handler: MethodRouter,
}

/// A module's business routes, keyed by contract route id.
///
/// Built with [`ModuleRoutes::new`] then one [`ModuleRoutes::route`] per manifest
/// row, in any order. The builder is the only way a module's handlers reach the
/// router, which is what makes [`verify_routes`] total: there is no second path
/// into the axum router for a handler to sneak through.
///
/// ```
/// use axum::routing::get;
/// use sdk::ModuleRoutes;
///
/// let routes = ModuleRoutes::new()
///     .route("demo.ping", "GET", "/api/ping", get(|| async { "pong" }))
///     .route("demo.items", "POST", "/api/items", get(|| async { "[]" }));
/// assert_eq!(routes.len(), 2);
/// ```
#[derive(Clone)]
pub struct ModuleRoutes {
    registrations: Vec<(String, Registration)>,
    internal: Vec<(String, MethodRouter)>,
}

impl std::fmt::Debug for ModuleRoutes {
    /// `MethodRouter` is `Debug`; printing the ids and signatures is what makes a
    /// failed mount readable without dumping handler internals.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModuleRoutes")
            .field(
                "routes",
                &self
                    .registrations
                    .iter()
                    .map(|(id, registration)| format!("{id} -> {}", registration.route.signature()))
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Default for ModuleRoutes {
    fn default() -> Self {
        Self::new()
    }
}

impl ModuleRoutes {
    /// An empty set. A module must add at least one route to mount
    /// (03 §2: a `native-module` with no routes is a manifest error).
    #[must_use]
    pub fn new() -> Self {
        Self {
            registrations: Vec::new(),
            internal: Vec::new(),
        }
    }

    /// Registers one route under its contract route id.
    ///
    /// `method` and `path` are what the caller believes the manifest declares; the
    /// mount verifies both, so a typo here fails the mount instead of serving the
    /// wrong URL. `handler` is an axum [`MethodRouter`], e.g. `get(handle)`.
    #[must_use]
    pub fn route(
        mut self,
        id: impl Into<String>,
        method: impl Into<String>,
        path: impl Into<String>,
        handler: MethodRouter,
    ) -> Self {
        self.registrations.push((
            id.into(),
            Registration {
                route: DeclaredRoute::new(method, path),
                handler,
            },
        ));
        self
    }

    /// 登记给其他模块调用的内部接口，路径形如 `/internal/<模块>/…`。
    ///
    /// 不进清单，网关不会转发；调用方要先通过 host 解析能力拿到令牌。
    /// `/internal/health` 等五个端点由 SDK 提供，不能占用。
    #[must_use]
    pub fn internal(mut self, path: impl Into<String>, handler: MethodRouter) -> Self {
        self.internal.push((path.into(), handler));
        self
    }

    pub(crate) fn internal_routes(&self) -> &[(String, MethodRouter)] {
        &self.internal
    }

    /// Number of registered routes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.registrations.len()
    }

    /// Whether no route was registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.registrations.is_empty()
    }

    /// The registered route ids, in registration order.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.registrations.iter().map(|(id, _)| id.as_str())
    }
}

/// 按路由 id 登记处理函数，方法和路径从清单里取。
///
/// ```
/// # use sdk::{ModuleManifest, ModuleRoutes, Routes};
/// # async fn list() -> &'static str { "[]" }
/// # fn routes(manifest: &ModuleManifest) -> ModuleRoutes {
/// Routes::new(manifest, ())
///     .add("catalog.categories", list)
///     .finish()
/// # }
/// ```
pub struct Routes<'a, S> {
    manifest: &'a ModuleManifest,
    state: S,
    routes: ModuleRoutes,
}

impl<S> std::fmt::Debug for Routes<'_, S> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.routes.fmt(formatter)
    }
}

impl<'a, S: Clone + Send + Sync + 'static> Routes<'a, S> {
    /// `state` 会交给每个处理函数的 `State` 参数，通常是模块自己的 `Arc`。
    #[must_use]
    pub fn new(manifest: &'a ModuleManifest, state: S) -> Self {
        Self {
            manifest,
            state,
            routes: ModuleRoutes::new(),
        }
    }

    /// 登记清单里 id 为 `id` 的路由。清单没有这个 id 时，挂载会报错并指出它。
    #[must_use]
    pub fn add<H, T>(self, id: &str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.add_with(id, handler, |route| route)
    }

    /// 同 [`Routes::add`]，另外给这条路由加层，例如放宽请求体上限的 `DefaultBodyLimit`。
    #[must_use]
    pub fn add_with<H, T>(
        mut self,
        id: &str,
        handler: H,
        layers: impl FnOnce(MethodRouter) -> MethodRouter,
    ) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        let declared = self.manifest.routes.iter().find(|route| route.id == id);
        let (method, path) = declared.map_or(("", ""), |route| {
            (route.method.as_str(), route.path.as_str())
        });
        let filter = Method::from_bytes(method.to_uppercase().as_bytes())
            .ok()
            .and_then(|method| MethodFilter::try_from(method).ok())
            .unwrap_or(MethodFilter::GET);
        let route = layers(on(filter, handler).with_state(self.state.clone()));
        self.routes = self.routes.route(id, method, path, route);
        self
    }

    /// 登记给其他模块调用的内部接口，见 [`ModuleRoutes::internal`]。
    #[must_use]
    pub fn internal(mut self, path: &str, route: MethodRouter<S>) -> Self {
        self.routes = self
            .routes
            .internal(path, route.with_state(self.state.clone()));
        self
    }

    /// 交给 [`crate::Module::routes`]。
    #[must_use]
    pub fn finish(self) -> ModuleRoutes {
        self.routes
    }
}

/// Compares a module's registration against its manifest (03 §1).
///
/// Returns the routes to mount, in **manifest order**, each as
/// `(id, method, path, handler)`, or a [`MountError`] naming every difference at
/// once (so a module with three typos needs one build, not three).
///
/// # Errors
///
/// See the module documentation's table. `module_id` is only used to make the
/// message readable.
pub fn verify_routes(
    module_id: &str,
    manifest: &ModuleManifest,
    registered: &ModuleRoutes,
) -> Result<Vec<(String, DeclaredRoute, MethodRouter)>, MountError> {
    let declared_by_id: BTreeMap<&str, &contracts::manifest::ModuleRoute> = manifest
        .routes
        .iter()
        .map(|route| (route.id.as_str(), route))
        .collect();

    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut extra: Vec<String> = Vec::new();
    let mut mismatch: Vec<String> = Vec::new();
    for (id, registration) in &registered.registrations {
        if !seen.insert(id.as_str()) {
            return Err(MountError::DuplicateRouteId {
                module: module_id.to_string(),
                id: id.clone(),
            });
        }
        match declared_by_id.get(id.as_str()) {
            None => extra.push(format!("{id} ({})", registration.route.signature())),
            Some(declared) => {
                let declared = DeclaredRoute::new(declared.method.clone(), declared.path.clone());
                if declared != registration.route {
                    mismatch.push(format!(
                        "{id}: registered `{}`, manifest declares `{}`",
                        registration.route.signature(),
                        declared.signature()
                    ));
                }
            }
        }
    }

    let missing: Vec<String> = manifest
        .routes
        .iter()
        .filter(|route| !seen.contains(route.id.as_str()))
        .map(|route| {
            format!(
                "{} ({})",
                route.id,
                DeclaredRoute::new(route.method.clone(), route.path.clone()).signature()
            )
        })
        .collect();

    let mut problems = Vec::new();
    if !extra.is_empty() {
        problems.push(format!(
            "registered but not declared in the manifest: {}",
            extra.join(", ")
        ));
    }
    if !mismatch.is_empty() {
        problems.push(format!("method or path differs: {}", mismatch.join("; ")));
    }
    if !missing.is_empty() {
        problems.push(format!(
            "declared in the manifest but not registered: {}",
            missing.join(", ")
        ));
    }
    if !problems.is_empty() {
        return Err(MountError::RouteSetMismatch {
            module: module_id.to_string(),
            problems,
        });
    }

    // Manifest order, so the mounted router is deterministic regardless of the
    // order the module registered its handlers in.
    let mut by_id: BTreeMap<&str, (&DeclaredRoute, MethodRouter)> = registered
        .registrations
        .iter()
        .map(|(id, registration)| {
            (
                id.as_str(),
                (&registration.route, registration.handler.clone()),
            )
        })
        .collect();
    Ok(manifest
        .routes
        .iter()
        .map(|route| {
            let (declared, handler) = by_id
                .remove(route.id.as_str())
                .expect("presence established above");
            (route.id.clone(), declared.clone(), handler)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;

    fn handler() -> MethodRouter {
        get(|| async { "" })
    }

    fn registers(manifest: &ModuleManifest) -> ModuleRoutes {
        let mut routes = ModuleRoutes::new();
        for route in &manifest.routes {
            routes = routes.route(
                route.id.clone(),
                route.method.clone(),
                route.path.clone(),
                handler(),
            );
        }
        routes
    }

    #[test]
    fn signatures_match_the_contract_spelling() {
        let route = DeclaredRoute::new("get", "/api/movies");
        assert_eq!(route.method, "GET");
        assert_eq!(route.signature(), "GET /api/movies");
        assert_eq!(route.to_string(), "GET /api/movies");
    }

    #[test]
    fn matching_sets_are_accepted_and_returned_in_manifest_order() {
        let manifest = crate::example_manifest();
        // Register in reverse: the mounted order must still be manifest order.
        let mut routes = ModuleRoutes::new();
        for route in manifest.routes.iter().rev() {
            routes = routes.route(
                route.id.clone(),
                route.method.clone(),
                route.path.clone(),
                handler(),
            );
        }
        let ordered = verify_routes("demo", &manifest, &routes).expect("sets match");
        assert_eq!(ordered.len(), manifest.routes.len());
        for (index, (id, route, _)) in ordered.iter().enumerate() {
            assert_eq!(*id, manifest.routes[index].id);
            assert_eq!(route.method, manifest.routes[index].method);
            assert_eq!(route.path, manifest.routes[index].path);
        }
    }

    #[test]
    fn an_extra_registered_route_is_refused() {
        let manifest = crate::example_manifest();
        let routes =
            registers(&manifest).route("demo.secret", "GET", "/api/internal-only", handler());
        let error = verify_routes("demo", &manifest, &routes).expect_err("extra route");
        assert_eq!(error.code(), "route_set_mismatch");
        let text = error.to_string();
        assert!(text.contains("demo.secret"), "{text}");
        assert!(text.contains("not declared"), "{text}");
    }

    #[test]
    fn a_missing_handler_is_refused() {
        let manifest = crate::example_manifest();
        let truncated = ModuleManifest {
            routes: manifest.routes[1..].to_vec(),
            ..manifest.clone()
        };
        // Register everything except the first manifest row.
        let mut routes = ModuleRoutes::new();
        for route in manifest.routes.iter().skip(1) {
            routes = routes.route(
                route.id.clone(),
                route.method.clone(),
                route.path.clone(),
                handler(),
            );
        }
        let error = verify_routes("demo", &manifest, &routes).expect_err("missing handler");
        assert_eq!(error.code(), "route_set_mismatch");
        assert!(
            error.to_string().contains(&manifest.routes[0].id),
            "error must name the unimplemented route: {error}"
        );
        // The mirror image (manifest truncated) must also be refused.
        let error = verify_routes("demo", &truncated, &registers(&manifest))
            .expect_err("registered route outside truncated manifest");
        assert_eq!(error.code(), "route_set_mismatch");
    }

    #[test]
    fn a_different_path_for_the_same_id_is_refused() {
        let manifest = crate::example_manifest();
        let first = &manifest.routes[0];
        let mut routes = ModuleRoutes::new();
        for route in manifest.routes.iter().skip(1) {
            routes = routes.route(
                route.id.clone(),
                route.method.clone(),
                route.path.clone(),
                handler(),
            );
        }
        routes = routes.route(
            first.id.clone(),
            first.method.clone(),
            "/api/somewhere-else",
            handler(),
        );
        let error = verify_routes("demo", &manifest, &routes).expect_err("path differs");
        let text = error.to_string();
        assert!(text.contains("differs"), "{text}");
        assert!(text.contains("/api/somewhere-else"), "{text}");
        assert!(text.contains(first.path.as_str()), "{text}");
    }

    #[test]
    fn a_different_method_for_the_same_id_is_refused() {
        let manifest = crate::example_manifest();
        let first = &manifest.routes[0];
        let mut routes = ModuleRoutes::new();
        for route in manifest.routes.iter().skip(1) {
            routes = routes.route(
                route.id.clone(),
                route.method.clone(),
                route.path.clone(),
                handler(),
            );
        }
        routes = routes.route(first.id.clone(), "POST", first.path.clone(), handler());
        let error = verify_routes("demo", &manifest, &routes).expect_err("method differs");
        assert!(error.to_string().contains("POST"), "{error}");
        assert!(error.to_string().contains("GET"), "{error}");
    }

    #[test]
    fn a_duplicate_id_is_refused_before_anything_else() {
        let manifest = crate::example_manifest();
        let first = &manifest.routes[0];
        let mut routes = ModuleRoutes::new();
        for route in manifest.routes.iter().skip(1) {
            routes = routes.route(
                route.id.clone(),
                route.method.clone(),
                route.path.clone(),
                handler(),
            );
        }
        routes = routes
            .route(
                first.id.clone(),
                first.method.clone(),
                first.path.clone(),
                handler(),
            )
            .route(
                first.id.clone(),
                first.method.clone(),
                first.path.clone(),
                handler(),
            );
        let error = verify_routes("demo", &manifest, &routes).expect_err("duplicate");
        assert_eq!(error.code(), "duplicate_route_id");
    }

    #[test]
    fn an_unimplemented_route_owner_is_refused_entirely() {
        let manifest = crate::example_manifest();
        let error = verify_routes("demo", &manifest, &ModuleRoutes::new())
            .expect_err("an empty registration cannot satisfy a manifest with routes");
        assert_eq!(error.code(), "route_set_mismatch");
        assert!(error.to_string().contains("not registered"), "{error}");
    }

    #[test]
    fn the_builder_keeps_ids_and_reports_its_size() {
        let routes = ModuleRoutes::new()
            .route("a", "GET", "/a", handler())
            .route("b", "POST", "/b", handler());
        assert_eq!(routes.len(), 2);
        assert!(!routes.is_empty());
        assert_eq!(routes.ids().collect::<Vec<_>>(), ["a", "b"]);
        let text = format!("{routes:?}");
        assert!(
            text.contains("GET /a") && text.contains("POST /b"),
            "{text}"
        );
        assert!(ModuleRoutes::default().is_empty());
    }

    #[test]
    fn two_rows_on_one_path_each_verify_independently() {
        // The GET+HEAD pairs of ADR-013 item 1 are two ids on one path.
        let mut manifest = crate::example_manifest();
        let get_row = manifest.routes[0].clone();
        let mut head_row = get_row.clone();
        head_row.id = format!("{}.head", get_row.id);
        head_row.method = "HEAD".to_string();
        manifest.routes[1] = head_row.clone();
        let routes = registers(&manifest);
        let ordered = verify_routes("demo", &manifest, &routes).expect("both rows verified");
        assert!(ordered
            .iter()
            .any(|(id, route, _)| id == &head_row.id && route.method == "HEAD"));
        assert!(ordered
            .iter()
            .any(|(id, route, _)| id == &get_row.id && route.method == "GET"));
    }
}
