//! The two runners: [`Sdk::mount`] (in-process) and [`Sdk::serve_uds`] (standalone
//! process), plus the assembly they share.
//!
//! # One router, two transports
//!
//!```text
//! ModuleRoutes ──verify_routes──┐
//!                               ├─▶ Router (business + /internal) ─┬─▶ Mounted  (tower::Service)
//! manifest ──RouteTable─────────┘                                  └─▶ serve_uds (HTTP/1.1 over UDS)
//!```
//!
//! The layers are the same in both modes, in this order (innermost first):
//!
//! 1. `observe` — duration, status and the in-flight counter.
//! 2. `route_auth` — the `X-MT-Auth` re-check (03 §3.2).
//! 3. `internal_token` — the token check (03 §3.2).
//! 4. `trace_request` — one log line per business request.
//!
//! and the `/internal/*` router carries only `internal_token`. Applying
//! `internal_token` *outside* `route_auth` matters: it is what makes the
//! `X-MT-Auth` header trustworthy (see [`crate::middleware`]).
//!
//! # Why `mount` returns a `Service` and not a raw `Router`
//!
//! ADR "对原规划的优化" #5 wants a module testable without the full orchestration.
//! A `Router` is already a `Service`, but handing back [`Mounted`] gives this crate
//! one place to hold the lifecycle objects and to expose the in-process helpers a
//! test needs (the token, the manifest, the handle) without re-deriving them. It
//! also keeps `axum` out of a module's public API, so a later transport change is
//! not a breaking change for every module.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use tokio::net::UnixListener;
use tracing::{debug, info, warn};

use crate::context::ModuleContext;
use crate::drain::DrainRegistry;
use crate::error::{MountError, ServeError};
use crate::internal::{self, ProbeFor};
use crate::metrics::Metrics;
use crate::middleware::{self, GuardState};
use crate::module::{Module, ModuleHandle};
use crate::routes::{verify_routes, DeclaredRoute};
use crate::token::InternalToken;
use crate::ModuleManifest;

/// What actually happened when the standalone runner stopped.
///
/// Not an error: both outcomes are the expected end of a generation (04 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeExit {
    /// The shutdown signal fired (a `SIGTERM` or
    /// [`ModuleHandle::request_shutdown`]).
    Shutdown,
    /// `POST /internal/drain` was called and every in-flight request finished
    /// before the host stopped us (04 §2 step 6/7).
    Drained,
}

impl ServeExit {
    /// The wire spelling, for the process's last log line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ServeExit::Shutdown => "shutdown",
            ServeExit::Drained => "drained",
        }
    }
}

/// Options for [`Sdk::serve_uds`].
#[derive(Debug, Clone)]
pub struct ServeOptions {
    /// Where to listen. `$MT_SOCKET` by default (03 §3.1).
    pub socket: PathBuf,
    /// Remove an existing socket file before binding.
    ///
    /// `true` by default: after a `kill -9` the socket file is left behind and a
    /// second bind fails with `EADDRINUSE`, which would make crash recovery depend
    /// on an external cleanup step. Set `false` in a test that wants to assert on
    /// the collision instead.
    pub remove_stale: bool,
    /// Chmod the socket to `0o600` after binding.
    ///
    /// The `/run/mediatree` directory is `0700` owned by the runtime user (03
    /// §3.1), which already keeps other users out; this narrows it further to the
    /// owner in case the directory mode is ever loosened by an operator.
    pub restrict_permissions: bool,
}

impl ServeOptions {
    /// Defaults for `socket`.
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            remove_stale: true,
            restrict_permissions: true,
        }
    }
}

/// A mounted module: the router plus the objects a caller may want to inspect.
///
/// Implements `tower::Service<axum::extract::Request>`, so both
/// `tower::ServiceExt::oneshot` and `axum::serve` accept it.
#[derive(Clone)]
pub struct Mounted {
    router: Router,
    manifest: Arc<ModuleManifest>,
    handle: ModuleHandle,
    drain: DrainRegistry,
    metrics: Metrics,
    token: InternalToken,
    generation: u64,
}

impl std::fmt::Debug for Mounted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Mounted")
            .field("module_id", &self.manifest.id)
            .field("generation", &self.generation)
            .field("phase", &self.handle.phase())
            .field("routes", &self.manifest.routes.len())
            .finish()
    }
}

impl Mounted {
    /// The manifest the mount was verified against.
    #[must_use]
    pub fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    /// The lifecycle handle.
    #[must_use]
    pub fn handle(&self) -> &ModuleHandle {
        &self.handle
    }

    /// The in-flight counter.
    #[must_use]
    pub fn drain(&self) -> &DrainRegistry {
        &self.drain
    }

    /// The metrics.
    #[must_use]
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// The internal token, for an in-process caller that has to present it.
    ///
    /// This is not a leak: an in-process caller *is* the host as far as this
    /// process is concerned, and it already has the token by construction.
    #[must_use]
    pub fn token(&self) -> &InternalToken {
        &self.token
    }

    /// The generation from `MT_GEN`.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The underlying router, for a caller that needs to nest it under a prefix.
    ///
    /// No `#[must_use]` here: `&Router` already carries it, and the duplicate
    /// trips `clippy::double_must_use` on newer toolchains (1.99 warns, 1.98 does
    /// not, which is why C3 did not see it).
    pub fn router(&self) -> &Router {
        &self.router
    }
}

impl tower::Service<axum::extract::Request> for Mounted {
    type Response = axum::response::Response;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn poll_ready(
        &mut self,
        _context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        use tower::ServiceExt as _;
        let router = self.router.clone();
        Box::pin(async move { router.oneshot(request).await })
    }
}

/// The assembled module: a manifest, its routes and the lifecycle objects.
///
/// Constructing one is where 03 §1's route check happens, so a module that
/// misdeclares its routes cannot reach either runner.
pub struct Sdk<M: Module> {
    module: Arc<M>,
    context: ModuleContext,
    manifest: Arc<ModuleManifest>,
    /// The route set, verified once at construction and reused by every `router()`
    /// call. Building it here rather than per call is what lets `mount()` and
    /// `serve_uds()` be `&self` methods, and it means a handler set can never differ
    /// between two runs of the same SDK.
    routes: Arc<Vec<(String, DeclaredRoute, axum::routing::MethodRouter)>>,
    handle: ModuleHandle,
    drain: DrainRegistry,
    metrics: Metrics,
    probe: Arc<ProbeFor<M>>,
}

impl<M: Module> std::fmt::Debug for Sdk<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Sdk")
            .field("module_id", &self.manifest.id)
            .field("generation", &self.context.generation)
            .field("phase", &self.handle.phase())
            .finish()
    }
}

impl<M: Module> Sdk<M> {
    /// Verifies the module's routes against its manifest and prepares the runner.
    ///
    /// # Errors
    ///
    /// * [`MountError::InvalidManifest`] when the manifest fails C2's validator.
    /// * [`MountError::NoRoutes`] when a `native-module` declares no routes.
    /// * [`MountError::ReservedPath`] when a route lands inside `/internal/`.
    /// * [`MountError::RouteSetMismatch`] / [`MountError::DuplicateRouteId`] when
    ///   the registration and the manifest disagree (03 §1).
    pub fn new(module: Arc<M>, context: ModuleContext) -> Result<Self, MountError> {
        let manifest = module.manifest().clone();
        manifest
            .validate()
            .map_err(|error| MountError::InvalidManifest {
                module: manifest.id.clone(),
                reason: error.to_string(),
            })?;
        if manifest.routes.is_empty() {
            return Err(MountError::NoRoutes {
                module: manifest.id.clone(),
            });
        }
        for route in &manifest.routes {
            if internal::is_reserved(&route.path) {
                return Err(MountError::ReservedPath {
                    path: route.path.clone(),
                });
            }
        }

        let routes = verify_routes(&manifest.id, &manifest, &module.clone().routes())?;

        let handle = ModuleHandle::new(manifest.id.clone());
        let drain = DrainRegistry::new();
        let metrics = Metrics::new();
        metrics.set_generation(context.generation);
        let probe = Arc::new(ProbeFor::new(Arc::clone(&module)));

        info!(
            module = %manifest.id,
            generation = context.generation,
            routes = manifest.routes.len(),
            state_version = manifest.state_version,
            drain_mode = manifest.drain.mode.as_str(),
            "module starting"
        );

        Ok(Self {
            module,
            context,
            manifest: Arc::new(manifest),
            routes: Arc::new(routes),
            handle,
            drain,
            metrics,
            probe,
        })
    }

    /// The module behind the SDK.
    #[must_use]
    pub fn module(&self) -> &Arc<M> {
        &self.module
    }

    /// The manifest the mount was verified against.
    #[must_use]
    pub fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    /// The lifecycle handle, for a module that finishes an asynchronous start-up by
    /// calling [`ModuleHandle::mark_ready`].
    #[must_use]
    pub fn handle(&self) -> &ModuleHandle {
        &self.handle
    }

    /// The in-flight counter.
    #[must_use]
    pub fn drain_registry(&self) -> &DrainRegistry {
        &self.drain
    }

    /// The metrics.
    #[must_use]
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// The context the module was started with.
    #[must_use]
    pub fn context(&self) -> &ModuleContext {
        &self.context
    }

    /// The object-safe probe, which the config watcher needs to deliver snapshots.
    #[must_use]
    pub fn probe(&self) -> &Arc<ProbeFor<M>> {
        &self.probe
    }

    /// Builds the router with every layer applied.
    ///
    /// Both runners go through this function, which is what makes an in-process
    /// test meaningful: the assertions exercise the same layer stack the gateway
    /// talks to.
    pub fn router(&self) -> Router {
        let state = GuardState::new(
            &self.manifest,
            self.context.internal_token.clone(),
            self.handle.clone(),
            self.drain.clone(),
            self.metrics.clone(),
            self.context.generation,
            Arc::clone(&self.probe) as Arc<dyn internal::ModuleProbe>,
        );

        let business = self.business_router();
        let internal = internal::router(state.clone());

        // Layer order: the outermost is written last. `internal_token` must be
        // outside `route_auth` so the auth header is only read from a request the
        // gateway actually sent (see the module docs).
        let business = business
            // Innermost first: `route_auth` sees the matched route and must run
            // *inside* the token check so the `X-MT-Auth` header it trusts was
            // written by the gateway (see `crate::middleware`).
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                middleware::route_auth,
            ))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                middleware::drain,
            ))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                middleware::internal_token,
            ))
            // `observe` sits outside the checks so a rejected request is still
            // counted: a 401 rate is exactly what an operator needs to see, and the
            // drain counter must include a request that was being served when the
            // host began stopping this generation.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                middleware::observe,
            ))
            .layer(axum::middleware::from_fn_with_state(
                state,
                middleware::trace_request,
            ));

        Router::new().merge(business).merge(internal)
    }

    /// The business routes only, with the SDK's layers applied.
    ///
    /// Kept separate from [`Sdk::router`] so a test can assert on the business half
    /// without the `/internal/*` half, and so the layer order is written once.
    fn business_router(&self) -> Router {
        let mut router = Router::new();
        for (id, declared, handler) in self.routes.iter() {
            debug!(route = %id, method = %declared.method, path = %declared.path, "mounting");
            router = router.route(&declared.path, handler.clone());
        }
        router
    }

    /// **In-process mode.** Returns a [`Mounted`] whose `tower::Service` runs the
    /// full layer stack without a socket.
    ///
    /// The caller decides what to do with it: `oneshot` it in a test, or hand it to
    /// `axum::serve` on a TCP listener in a development harness.
    #[must_use]
    pub fn mount(&self) -> Mounted {
        Mounted {
            router: self.router(),
            manifest: Arc::clone(&self.manifest),
            handle: self.handle.clone(),
            drain: self.drain.clone(),
            metrics: self.metrics.clone(),
            token: self.context.internal_token.clone(),
            generation: self.context.generation,
        }
    }

    /// **Standalone mode.** Binds `options.socket` and serves HTTP/1.1 over it until
    /// the process is told to stop.
    ///
    /// # When it returns
    ///
    /// Only on a shutdown signal ([`ModuleHandle::request_shutdown`], which is what a
    /// `SIGTERM` handler calls). It deliberately does **not** return when a drain
    /// completes: 03 §3.3 requires `POST /internal/drain` to stay answerable ("之后
    /// 可以反复调用来查询进度") and 04 §2 step 7 gives the host the decision to stop
    /// the old process, after it has switched the gateway to the new generation and
    /// waited out `drain.timeout_ms`. A module that exited by itself would take that
    /// decision away and could die before the host had finished the swap.
    ///
    /// The handover point is still observable: once a draining generation reaches zero
    /// in-flight requests, one `info!` line records it, which is the signal the host is
    /// waiting for.
    ///
    /// # Errors
    ///
    /// [`ServeError`] when the socket cannot be prepared or bound. An `accept` error is
    /// retried by axum's serve loop and never surfaces here.
    pub async fn serve_uds(&self, options: ServeOptions) -> Result<ServeExit, ServeError> {
        let listener = bind_socket(&options).await?;
        let router = self.router();
        let mut shutdown = self.handle.shutdown_signal();
        let drained = self.drain.drained_signal();
        let handle = self.handle.clone();
        let module_id = self.manifest.id.clone();
        let generation = self.context.generation;

        info!(
            module = %module_id,
            generation,
            socket = %options.socket.display(),
            "listening"
        );

        let served = axum::serve(listener, router).with_graceful_shutdown(async move {
            // The drain signal is logged, never acted on: see this method's docs.
            let mut announce_drained = drained.clone();
            let drained_task = tokio::spawn(async move {
                loop {
                    if announce_drained.changed().await.is_err() {
                        return;
                    }
                    if *announce_drained.borrow() {
                        info!(
                            module = %module_id,
                            generation,
                            "drain reached zero in-flight requests; waiting for the host to stop this \
                             generation (03 section 3.3, 04 section 2 step 7)"
                        );
                        // A further drain cycle should log again, so keep listening.
                        announce_drained.mark_unchanged();
                    }
                }
            });

            let _ = shutdown.changed().await;
            drained_task.abort();
            handle.mark_stopped();
        });

        let result = served.await;
        if options.remove_stale {
            // Best effort: the host may have already unlinked it, and a leftover
            // socket in a `0700` directory is not a security problem on its own.
            if let Err(error) = std::fs::remove_file(&options.socket) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    warn!(
                        module = %self.manifest.id,
                        socket = %options.socket.display(),
                        %error,
                        "could not remove the socket file after shutdown"
                    );
                }
            }
        }
        if let Err(error) = result {
            // axum's serve loop only reports an `io::Error` for a fatal listener
            // failure; the socket is gone either way, so this is a real error.
            return Err(ServeError::Accept {
                reason: error.to_string(),
            });
        }
        let exit = if self.drain.is_draining() {
            ServeExit::Drained
        } else {
            ServeExit::Shutdown
        };
        info!(
            module = %self.manifest.id,
            generation = self.context.generation,
            exit = exit.as_str(),
            "stopped"
        );
        Ok(exit)
    }
}

/// Prepares and binds the UDS socket.
async fn bind_socket(options: &ServeOptions) -> Result<UnixListener, ServeError> {
    if let Some(parent) = options.socket.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|error| ServeError::Socket {
                path: parent.display().to_string(),
                reason: error.to_string(),
            })?;
        }
    }
    if options.remove_stale {
        remove_if_present(&options.socket)?;
    }
    let listener = UnixListener::bind(&options.socket).map_err(|error| ServeError::Socket {
        path: options.socket.display().to_string(),
        reason: error.to_string(),
    })?;
    if options.restrict_permissions {
        restrict_socket(options.socket.as_path())?;
    }
    Ok(listener)
}

fn remove_if_present(path: &Path) -> Result<(), ServeError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ServeError::Socket {
            path: path.display().to_string(),
            reason: format!("cannot remove the stale socket: {error}"),
        }),
    }
}

/// `chmod 0600` on the socket.
///
/// `std::fs::set_permissions` is the portable spelling; on Unix it maps to
/// `chmod(2)`. The `/run/mediatree` directory is already `0700` (03 §3.1), so this
/// is defence in depth against an operator loosening the directory.
#[cfg(unix)]
fn restrict_socket(path: &Path) -> Result<(), ServeError> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|error| {
        ServeError::Socket {
            path: path.display().to_string(),
            reason: format!("cannot restrict the socket to 0600: {error}"),
        }
    })
}

#[cfg(not(unix))]
fn restrict_socket(_path: &Path) -> Result<(), ServeError> {
    // The UDS runner is Unix-only in practice; the rest of the crate (the
    // in-process mount, the token, the route table) compiles everywhere so unit
    // tests can run on any developer machine.
    Ok(())
}
