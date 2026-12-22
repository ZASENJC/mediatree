//! 挂载与监听：[`Sdk::mount`] 在进程内调用，[`Sdk::serve_uds`] 监听 Unix socket。

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::middleware::from_fn_with_state;
use axum::routing::MethodRouter;
use axum::Router;
use tokio::net::UnixListener;
use tracing::{info, warn};

use crate::config::{ConfigFilter, ConfigWatch};
use crate::context::ModuleContext;
use crate::drain::DrainRegistry;
use crate::error::{MountError, ServeError};
use crate::internal::{self, ProbeFor};
use crate::metrics::Metrics;
use crate::middleware::{self, GuardState};
use crate::module::{Module, ModuleHandle};
use crate::platform::Platform;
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

/// 监听参数。
#[derive(Debug, Clone)]
pub struct ServeOptions {
    /// Unix socket 的绝对路径，通常是 `$MT_SOCKET`。
    pub socket: PathBuf,
    /// 停止接收后，最多等在途请求多久。
    pub grace: Duration,
}

impl ServeOptions {
    /// `grace` 为 1.2 秒：host 在 SIGTERM 两秒后发 SIGKILL，还要留时间写任务状态。
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            grace: Duration::from_millis(1200),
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
    /// trips `clippy::double_must_use` on newer toolchains (1.99 and later).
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

/// 已通过路由核对、可以运行的模块。
pub struct Sdk<M: Module> {
    module: Arc<M>,
    platform: Platform,
    manifest: Arc<ModuleManifest>,
    routes: Vec<(String, DeclaredRoute, MethodRouter)>,
    internal_routes: Vec<(String, MethodRouter)>,
    drain: DrainRegistry,
    metrics: Metrics,
    probe: Arc<ProbeFor<M>>,
}

impl<M: Module> std::fmt::Debug for Sdk<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Sdk")
            .field("module", &self.platform.context().identity())
            .field("phase", &self.handle().phase())
            .finish()
    }
}

impl<M: Module> Sdk<M> {
    /// 同 [`Sdk::with_platform`]，用于不需要平台客户端的模块。
    pub fn new(module: Arc<M>, context: ModuleContext) -> Result<Self, MountError> {
        Self::with_platform(module, Platform::new(context))
    }

    /// 核对清单与路由。`platform` 必须是构造 `module` 时用的那一个，两者共享生命周期。
    pub fn with_platform(module: Arc<M>, platform: Platform) -> Result<Self, MountError> {
        let manifest = module.manifest().clone();
        manifest
            .validate()
            .map_err(|error| MountError::InvalidManifest {
                module: manifest.id.clone(),
                reason: error.to_string(),
            })?;
        let registered = module.clone().routes();
        let routes = verify_routes(&manifest.id, &manifest, &registered)?;
        let internal_routes = registered.internal_routes().to_vec();
        let business = manifest.routes.iter().map(|route| &route.path);
        let reserved = business.filter(|path| internal::is_reserved(path));
        let taken = internal_routes
            .iter()
            .map(|(path, _)| path)
            .filter(|path| !internal::is_module_internal(path));
        if let Some(path) = reserved.chain(taken).next() {
            return Err(MountError::ReservedPath { path: path.clone() });
        }

        let metrics = Metrics::new();
        metrics.set_generation(platform.context().generation);
        Ok(Self {
            probe: Arc::new(ProbeFor::new(Arc::clone(&module), platform.tasks().clone())),
            module,
            platform,
            manifest: Arc::new(manifest),
            routes,
            internal_routes,
            drain: DrainRegistry::new(),
            metrics,
        })
    }

    /// The module being served.
    #[must_use]
    pub fn module(&self) -> &Arc<M> {
        &self.module
    }

    /// 平台客户端。
    #[must_use]
    pub fn platform(&self) -> &Platform {
        &self.platform
    }

    /// The manifest the routes were verified against.
    #[must_use]
    pub fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    /// The lifecycle handle shared with the module.
    #[must_use]
    pub fn handle(&self) -> &ModuleHandle {
        self.platform.handle()
    }

    /// The in-flight bookkeeping behind `POST /internal/drain`.
    #[must_use]
    pub fn drain_registry(&self) -> &DrainRegistry {
        &self.drain
    }

    /// The metrics rendered on `/internal/metrics`.
    #[must_use]
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// The process context.
    #[must_use]
    pub fn context(&self) -> &ModuleContext {
        self.platform.context()
    }

    /// 读到配置、启动模块的后台工作，然后报告就绪。
    ///
    /// 有 host 时会一直等到读到配置：带着空配置运行会丢掉用户的设置，不如让 host 判定
    /// 启动超时。返回值要一直持有，丢弃后不再接收配置变化。
    pub async fn activate(&self) -> Option<ConfigWatch> {
        let config = self.platform.config();
        let filter = ConfigFilter::from_manifest(&self.manifest);
        let probe = Arc::clone(&self.probe) as Arc<dyn internal::ModuleProbe>;
        let watch = config.watch(filter, probe).await;
        if watch.is_some() {
            config.handle().loaded().await;
        }
        Arc::clone(&self.module).start();
        self.handle().mark_ready();
        info!(module = %self.context().identity(), "ready");
        watch
    }

    /// 带全部中间件的路由器，进程内调用和 socket 监听共用。
    pub fn router(&self) -> Router {
        let state = GuardState::new(
            &self.manifest,
            self.context().internal_token.clone(),
            self.handle().clone(),
            self.drain.clone(),
            self.metrics.clone(),
            self.context().generation,
            Arc::clone(&self.probe) as Arc<dyn internal::ModuleProbe>,
        );
        let mut business = Router::new();
        for (_, declared, handler) in &self.routes {
            business = business.route(&declared.path, handler.clone());
        }
        // 路由级鉴权只针对网关转发的路由；模块间接口只认内部令牌。
        let mut module = business.layer(from_fn_with_state(state.clone(), middleware::route_auth));
        for (path, handler) in &self.internal_routes {
            module = module.route(path, handler.clone());
        }
        // 从里到外：停止后拒绝新请求、校验内部令牌、计数、记日志。
        let module = module
            .layer(from_fn_with_state(state.clone(), middleware::drain))
            .layer(from_fn_with_state(
                state.clone(),
                middleware::internal_token,
            ))
            .layer(from_fn_with_state(state.clone(), middleware::observe))
            .layer(from_fn_with_state(state.clone(), middleware::trace_request));
        module.merge(internal::router(state))
    }

    /// 进程内调用的服务，不经过 socket。
    #[must_use]
    pub fn mount(&self) -> Mounted {
        Mounted {
            router: self.router(),
            manifest: Arc::clone(&self.manifest),
            handle: self.handle().clone(),
            drain: self.drain.clone(),
            metrics: self.metrics.clone(),
            token: self.context().internal_token.clone(),
            generation: self.context().generation,
        }
    }

    /// 在 Unix socket 上提供服务，直到 [`ModuleHandle::request_shutdown`]。
    ///
    /// 排空完成后不会自己退出：host 切换网关之后还要继续查询，由它决定何时停止进程。
    pub async fn serve_uds(&self, options: ServeOptions) -> Result<ServeExit, ServeError> {
        let (listener, socket) = BoundSocket::bind(&options.socket)?;
        info!(module = %self.context().identity(), socket = %options.socket.display(), "listening");

        let mut stop = self.handle().shutdown_signal();
        let mut cut_off = stop.clone();
        let serve = axum::serve(listener, self.router()).with_graceful_shutdown(async move {
            let _ = stop.wait_for(|stop| *stop).await;
        });
        let result = tokio::select! {
            result = async { serve.await } => result,
            () = async {
                let _ = cut_off.wait_for(|stop| *stop).await;
                tokio::time::sleep(options.grace).await;
            } => {
                warn!(inflight = self.drain.inflight(), "cutting off unfinished requests");
                Ok(())
            }
        };
        drop(socket);
        result.map_err(|error| ServeError::Accept {
            reason: error.to_string(),
        })?;
        let exit = if self.drain.is_draining() {
            ServeExit::Drained
        } else {
            ServeExit::Shutdown
        };
        info!(module = %self.context().identity(), exit = exit.as_str(), "stopped");
        Ok(exit)
    }
}

/// 自己绑定的 socket 文件，退出时删除。
struct BoundSocket {
    path: PathBuf,
    identity: Option<(u64, u64)>,
}

impl BoundSocket {
    fn bind(path: &Path) -> Result<(UnixListener, Self), ServeError> {
        let failed = |reason: String| ServeError::Socket {
            path: path.display().to_string(),
            reason,
        };
        let endpoint = mt_ipc::Endpoint::new(path).map_err(|error| failed(error.to_string()))?;
        let listener = mt_ipc::bind(&endpoint, true).map_err(|error| failed(error.to_string()))?;
        listener
            .set_nonblocking(true)
            .and_then(|()| UnixListener::from_std(listener))
            .map(|listener| {
                let socket = Self {
                    path: path.to_path_buf(),
                    identity: socket_identity(path),
                };
                (listener, socket)
            })
            .map_err(|error| failed(error.to_string()))
    }
}

impl Drop for BoundSocket {
    fn drop(&mut self) {
        // 同一路径可能已被重启后的进程重新绑定，那是它的文件。
        if self.identity.is_some() && socket_identity(&self.path) == self.identity {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn socket_identity(path: &Path) -> Option<(u64, u64)> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}
