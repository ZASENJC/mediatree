//! The assembled world: real components, real processes, real sockets.
//!
//! # What is real here
//!
//! | piece | how it runs | real because |
//! |---|---|---|
//! | `host::Supervisor` | this process | it is the shipped supervisor: `declare`, `start`, `record_exit`, `take_process`, `shutdown` |
//! | `services/gateway` | this process, `axum::serve` on TCP | the router is `gateway::build_router`, the auth is `gateway::AuthState`, the 503 is `gateway::local::module_unavailable` |
//! | `modules/catalog` | a **separate process** per generation | it is `catalog::CatalogModule` behind `sdk::Sdk::serve_uds`, listening on `03 §3.1`'s socket path |
//! | `services/storaged` | this process, `storaged::http::serve_uds` | the service, writer, leases and HTTP layer are D3's |
//! | `host::hotswap::Engine` | this process | steps 2–7 are C8's own code, including the Ed25519/JCS step and the drain |
//! | `plugin-runner` + `plugin-bangumi` | a **separate process** running the shipped binary | the Wasm component is E8's, hosted by E6's runner |
//!
//! # What is *not*, and is therefore reported as a P1 gap
//!
//! 1. **The product host does not assemble any of this.** `mt-host` binds its socket
//!    and waits; `Supervisor::declare` has no production caller
//!    (`lanes/C/C4.md` §10.4) and neither `record_ready_probe` nor `record_exit` is
//!    driven by a real probe loop. Scenario 1 runs the product binary separately and
//!    asserts what it actually does.
//! 2. **`gateway`/`storaged`/`catalog` ship no `[[bin]]`.** They are libraries; a
//!    supervisor can only start an executable. The demo therefore runs the gateway
//!    and storaged in-process (their `build_router`/`serve_uds` entry points) and
//!    starts catalog through `hotswap::ProcessLauncher`, which *is* the production
//!    launcher. `rust/tools/demo-p1/src/children.rs` carries the shells.
//! 3. **Nothing pushes module state into the gateway's route table.** `lanes/C/C5.md`
//!    §8 says "模块就绪状态通过 `Gateway::set_routes` 推送" and no card implements the
//!    push. [`World::publish_catalog`] / [`World::set_module_unavailable`] are that
//!    push, written in the demo so the 503 assertion is measurable; it is reported as
//!    a C4/C5 integration gap. Note what the *product* gateway binary does do: it
//!    registers the **host** endpoint at generation 1 (`services/gateway/src/main.rs`
//!    lines 120-126), because the host is `restart-only` and never swaps. [`World`]
//!    now performs the same registration, so a 503 for `/api/version` would be a real
//!    defect rather than an artefact of an empty route table.
//! 4. **`Supervisor::take_process` returns `ModuleProcess`, which does not implement
//!    `hotswap::process::ChildProcess`.** The handoff C8 asked for therefore cannot
//!    be consumed by C8's engine without a bridge. [`PidChild`] is that bridge
//!    (pid-based `try_exit`, delegate `terminate`), and the missing `impl` is
//!    reported.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use host::hotswap::process::{ChildProcess, TerminateFuture, WaitFuture};
use host::hotswap::CurrentGeneration;
use host::lifecycle::Policy as SupervisorPolicy;
use host::supervisor::{HostPaths, ModuleSpec, Recorder, Supervisor};

use crate::fixtures::{self, Dirs, ReleaseKey};
use crate::httpc::{self, Request, Response, Target};
use crate::util;

/// The administrator the demo configures.
pub const ADMIN_USER: &str = "demo";
/// The administrator's password. A fixture under `/tmp`, not a secret.
pub const ADMIN_PASSWORD: &str = "demo-p1-password";

/// Self-contained world for one scenario. Every scenario builds its own, so a
/// scenario can never inherit another's eaten breaker budget or stale generation.
pub struct World {
    /// Where everything lives.
    pub dirs: Dirs,
    /// The real supervisor (owns catalog's processes).
    pub supervisor: Supervisor,
    /// `runtime.db`, shared with the supervisor's recorder.
    pub runtime: Arc<std::sync::Mutex<host::runtime_db::RuntimeDb>>,
    /// The capability registry, shared with the supervisor's recorder.
    ///
    /// Read by [`World::capabilities_json`]: `03 §2`'s `provides`/`requires` graph is
    /// what decides whether a dependency swap needs two coordinated swaps, so a run that
    /// never looked at it would not be reporting on the same platform the spec describes.
    pub registry: Arc<std::sync::Mutex<host::capabilities::Registry>>,
    /// The hot-swap engine over the same run root, modules root and data dir.
    pub engine: Arc<host::hotswap::Engine>,
    /// The signing key this run's packages use.
    pub key: ReleaseKey,
    /// `MT_INTERNAL_TOKEN`.
    pub internal_token: String,
    /// The gateway, held so the demo can perform C8's step 5 (`swap_module`).
    pub gateway: Arc<gateway::Gateway>,
    /// A session token minted once through `POST /api/auth/login`.
    ///
    /// **Bearer, not Basic, and that is a measurement decision.** `mt_auth`'s Basic
    /// check runs `PBKDF2-HMAC-SHA256` with 100 000 iterations on **every** request
    /// (`crates/mt-auth/src/password.rs:38,188`), which measures at 1.23 s per request
    /// on this machine — so a Basic-authenticated load test measures the KDF, not the
    /// module. A real browser gets a session token at login and sends `Bearer`
    /// thereafter (`frontend/sdk/api/session.ts`), which verifies an HMAC in 0.8 ms on
    /// the same box. The measured difference is recorded in the P1 report as an
    /// observation about `mt-auth`.
    pub session_token: Option<String>,
    /// `MT_RUN_ROOT/host/internal.sock` — where the **real** `host::http` router is
    /// served, so `/api/version` and `/api/config` answer through the gateway.
    ///
    /// `02 §1` gives the host three rows (`GET/POST /api/config`, `GET /api/version`)
    /// and `03 §3.2` says the gateway forwards them to this socket. The orchestrator
    /// used to leave the endpoint unregistered (`RoutingTable::empty()`), which made
    /// `/api/version` answer 503 `module:"host"` — an artefact of the demo, reported by
    /// P1 v1 as a product defect. See [`World::start_host`].
    pub host_socket: PathBuf,
    /// The host router's state, kept alive for the run so its `Arc`s are not dropped
    /// while the listener still serves.
    pub host_state: Option<Arc<host::http::AppState>>,
    /// The gateway's TCP port (`0` means "the kernel picked one", resolved on start).
    pub gateway_port: u16,
    /// The catalog generation currently published to the gateway.
    pub catalog_generation: u64,
    /// The live catalog generation, once it has been handed to the hot-swap engine.
    ///
    /// `Supervisor::take_process` transfers ownership out of the slot, and
    /// `ModuleProcess`'s `Drop` **kills the process group**. A demo that stored the
    /// handle in a local would therefore kill the very generation whose continuity it
    /// is asserting — so the handle lives here, which is exactly where a product host
    /// would keep it between swaps.
    pub live_catalog: Option<CurrentGeneration>,
    /// stdout/stderr of the gateway task, for the report.
    pub transcript: Vec<(String, String)>,
}

/// Why the world could not be assembled.
#[derive(Debug)]
pub struct WorldError(pub String);

impl std::fmt::Display for WorldError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl std::error::Error for WorldError {}

impl World {
    /// Prepares the data directory and starts storaged + the gateway.
    ///
    /// The catalog is started by [`World::start_catalog`] so a scenario can choose
    /// whether it wants one at all.
    ///
    /// # Errors
    ///
    /// [`WorldError`] when a component cannot be prepared.
    pub async fn start(dirs: Dirs, gateway_port: u16) -> Result<Self, WorldError> {
        let password_hash = mt_auth::hash_password(ADMIN_PASSWORD);
        fixtures::write_config(&dirs.data, ADMIN_USER, &password_hash).map_err(WorldError)?;
        fixtures::copy_fixture_db(&dirs.repo, &dirs.db_path()).map_err(WorldError)?;
        fixtures::prepare_media(&dirs).map_err(WorldError)?;

        let internal_token = host::generate_internal_token()
            .map_err(|error| WorldError(format!("cannot generate MT_INTERNAL_TOKEN: {error}")))?;

        let mut paths = HostPaths::for_data_dir(&dirs.data);
        paths.run_root = dirs.run.clone();
        paths.host_socket = dirs.run.join("host/internal.sock");
        paths.storaged_socket = dirs.run.join("storaged/1.sock");
        paths.db_path = dirs.db_path();
        paths.media_root = dirs.media.clone();

        let runtime = Arc::new(std::sync::Mutex::new(
            host::runtime_db::RuntimeDb::open(&dirs.data)
                .map_err(|error| WorldError(format!("cannot open runtime.db: {error}")))?,
        ));
        let registry = Arc::new(std::sync::Mutex::new(host::capabilities::Registry::new(
            dirs.run.clone(),
        )));
        let log = Arc::new(std::sync::Mutex::new(
            host::logs::LogFile::open(&dirs.data)
                .map_err(|error| WorldError(format!("cannot open the log: {error}")))?,
        ));
        let supervisor = Supervisor::new(paths.clone(), internal_token.clone());
        supervisor
            .install_recorder(Recorder {
                runtime: Some(Arc::clone(&runtime)),
                log: Some(Arc::clone(&log)),
                registry: Some(Arc::clone(&registry)),
            })
            .await;

        let engine = Arc::new(
            host::hotswap::Engine::new(
                Arc::new(host::hotswap::ProcessLauncher),
                internal_token.clone(),
                dirs.run.clone(),
                dirs.modules_root(),
                dirs.data.clone(),
            )
            .with_envs([
                (
                    "MT_MEDIA_ROOT".to_string(),
                    dirs.media.display().to_string(),
                ),
                (
                    "MT_HOST_SOCKET".to_string(),
                    paths.host_socket.display().to_string(),
                ),
                (
                    "MT_STORAGED_SOCKET".to_string(),
                    paths.storaged_socket.display().to_string(),
                ),
                (
                    "MT_DB_PATH".to_string(),
                    dirs.db_path().display().to_string(),
                ),
                (
                    "MT_RUNTIME_DB_PATH".to_string(),
                    dirs.data.join("runtime.db").display().to_string(),
                ),
            ]),
        );

        let key = ReleaseKey::from_seed([0x11; 32]).map_err(WorldError)?;

        let mut world = Self {
            engine,
            key,
            dirs,
            supervisor,
            runtime,
            registry,
            internal_token,
            gateway: Arc::new(gateway::Gateway::new(
                gateway::GatewayConfig::api_only("/tmp/placeholder", "placeholder"),
                gateway::AuthConfig::uninitialized(),
                gateway::routing::RoutingTable::empty(),
            )),
            host_socket: PathBuf::from(&paths.host_socket),
            host_state: None,
            gateway_port: 0,
            session_token: None,
            catalog_generation: 0,
            live_catalog: None,
            transcript: Vec::new(),
        };
        world.start_storaged().await?;
        world.start_host().await?;
        world.start_gateway(gateway_port, password_hash).await?;
        Ok(world)
    }

    /// Starts `storaged` and waits for `/internal/ready`.
    async fn start_storaged(&mut self) -> Result<(), WorldError> {
        let socket = self.dirs.run.join("storaged/1.sock");
        let writer = storaged::Writer::open(
            self.dirs.data.join(storaged::DATABASE_FILE),
            &self.dirs.data,
        )
        .map_err(|error| WorldError(format!("storaged cannot open the writer: {error}")))?;
        let service = Arc::new(storaged::Service::new(
            writer,
            storaged::service::ServiceConfig::default(),
        ));
        let state = storaged::http::AppState::new(
            service,
            storaged::http::HttpConfig::production(self.internal_token.clone()),
        );
        let socket_for_task = socket.clone();
        tokio::spawn(async move {
            let result =
                storaged::http::serve_uds(&socket_for_task, state, std::future::pending::<()>())
                    .await;
            eprintln!("demo-p1: storaged exited: {result:?}");
        });
        let up = util::wait_for(Duration::from_secs(20), || socket.exists()).await;
        if !up {
            return Err(WorldError(format!(
                "storaged did not bind {} within 20 s",
                socket.display()
            )));
        }
        self.transcript.push((
            "storaged —— storaged::http::serve_uds".to_string(),
            format!(
                "Writer::open({}) → Service::new → serve_uds({})",
                self.dirs.data.join(storaged::DATABASE_FILE).display(),
                socket.display()
            ),
        ));
        Ok(())
    }

    /// Serves **`host::http::router`** on `/run/mediatree/host/internal.sock`.
    ///
    /// # Why the demo has to run the host's HTTP surface at all
    ///
    /// `02 §2.1` gives `mt-host` three public rows — `GET /api/config`,
    /// `POST /api/config`, `GET /api/version` — and `contracts/routes.yaml` marks them
    /// `owner: host`. `03 §3.2` says the gateway proxies those rows to the host's own
    /// socket. In production the process serving that socket is `mt-host`
    /// (`services/host/src/main.rs`: `router(state)` + `axum::serve`).
    ///
    /// `P1` v1's scenario 3 asserted `/api/version` = 200 through the gateway but
    /// built the gateway with `RoutingTable::empty()` and never served this socket, so
    /// the assertion measured a demo omission. Both halves are now what the product
    /// does:
    ///
    /// * this function serves the shipped router (`host::http::router`, same state
    ///   type, same `AppState::new`), and
    /// * [`World::start_gateway`] registers the `host` endpoint at generation 1, which
    ///   is `services/gateway/src/main.rs:120-126`.
    ///
    /// The state is built with the **same supervisor** the rest of the world uses, so
    /// `/api/modules` through the gateway and `Supervisor::statuses()` cannot disagree.
    ///
    /// # Errors
    ///
    /// When `runtime.db` cannot be opened or the socket cannot be bound.
    async fn start_host(&mut self) -> Result<(), WorldError> {
        let config_file = host::config::ConfigFile::load(self.dirs.data.join("config.json"))
            .map_err(|error| {
                WorldError(format!("cannot load config.json for the host: {error}"))
            })?;
        let version = host::version::VersionState::new(
            // `VERSION` is the repository's own file (ADR-009: modules carry the
            // app-package version). Reading it keeps `/api/version` non-empty instead
            // of the literal `unknown` a fabricated state would produce.
            std::fs::read_to_string(self.dirs.repo.join("VERSION"))
                .map(|text| text.trim().to_string())
                .unwrap_or_else(|_| "0.0.0".to_string()),
            std::fs::read_to_string(self.dirs.repo.join("VERSION"))
                .map(|text| text.trim().to_string())
                .unwrap_or_else(|_| "0.0.0".to_string()),
            host::CurrentSource::Base,
        );
        // The same registry the supervisor's recorder writes into: a clone shares
        // nothing, so `AppState` gets the `Arc` the recorder holds. That is what makes
        // `GET /api/capabilities` and `Supervisor::statuses()` agree.
        let registry = Arc::clone(&self.registry);
        let registry_state = registry
            .lock()
            .map_err(|error| WorldError(format!("capability registry lock: {error}")))?
            .clone();
        let runtime = host::runtime_db::RuntimeDb::open(&self.dirs.data)
            .map_err(|error| WorldError(format!("cannot open runtime.db for the host: {error}")))?;
        let state = Arc::new(host::http::AppState::new(
            config_file,
            version,
            registry_state,
            runtime,
            self.supervisor.clone(),
            self.dirs.media.display().to_string(),
            self.internal_token.clone(),
            self.host_socket.clone(),
        ));
        if let Some(parent) = self.host_socket.parent() {
            util::ensure_dir(parent).map_err(|error| {
                WorldError(format!("cannot create {}: {error}", parent.display()))
            })?;
        }
        let _ = std::fs::remove_file(&self.host_socket);
        let listener = tokio::net::UnixListener::bind(&self.host_socket).map_err(|error| {
            WorldError(format!(
                "cannot bind the host socket {}: {error}",
                self.host_socket.display()
            ))
        })?;
        let router = host::http::router(Arc::clone(&state));
        tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(std::future::pending::<()>())
                .await;
            eprintln!("demo-p1: host http exited: {served:?}");
        });
        self.host_state = Some(state);
        self.transcript.push((
            format!(
                "host —— host::http::router + axum::serve({})",
                self.host_socket.display()
            ),
            "AppState::new(config.json, VersionState, Registry, RuntimeDb, Supervisor, …)"
                .to_string(),
        ));
        Ok(())
    }

    /// Builds the gateway and serves it on a TCP port.
    ///
    /// A real TCP listener rather than `oneshot`, because every latency number in
    /// scenario 2 and every 503 deadline in scenario 3 has to include the connect and
    /// the proxy hop a browser would pay.
    async fn start_gateway(&mut self, port: u16, password_hash: String) -> Result<(), WorldError> {
        let mut config =
            gateway::GatewayConfig::api_only(&self.dirs.data, self.internal_token.clone());
        config.dist_dir = self.dirs.dist.clone();
        config.storaged_socket = Some(self.dirs.run.join("storaged/1.sock").display().to_string());
        let auth = gateway::AuthConfig::with_hash(ADMIN_USER, password_hash);
        let gateway = Arc::new(gateway::Gateway::new(
            config,
            auth,
            gateway::routing::RoutingTable::empty(),
        ));
        // **The product's own registration, reproduced.** `services/gateway/src/main.rs`
        // publishes `host` at generation 1 so `/api/version` and `/api/config` reach
        // `mt-host`'s socket instead of answering 503 `module:"host"`. An earlier
        // version of the demo built the gateway with `RoutingTable::empty()` and never
        // did this, so assertion 3.2b measured the demo's omission and reported it as
        // a product defect (P1 v1 §3 row 4). Doing it here makes 3.2b measure the
        // gateway's degradation behaviour, which is what `02 §4` is about.
        gateway.swap_module(gateway::routing::ModuleEndpoint::new(
            "host",
            1,
            self.host_socket.display().to_string(),
        ));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|error| WorldError(format!("cannot bind 127.0.0.1:{port}: {error}")))?;
        let bound = listener
            .local_addr()
            .map_err(|error| WorldError(format!("cannot read the gateway's local addr: {error}")))?
            .port();
        let router = gateway::build_router(Arc::clone(&gateway));
        tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(std::future::pending::<()>())
                .await;
            eprintln!("demo-p1: gateway exited: {served:?}");
        });
        self.gateway = gateway;
        self.gateway_port = bound;
        self.transcript.push((
            format!("gateway —— build_router + axum::serve(127.0.0.1:{bound})"),
            format!(
                "GatewayConfig::api_only({}) · dist_dir={:?} · storaged_socket={}",
                self.dirs.data.display(),
                self.dirs.dist,
                self.dirs.run.join("storaged/1.sock").display()
            ),
        ));
        Ok(())
    }

    /// Starts catalog generation 1 under the supervisor and publishes it.
    ///
    /// # Errors
    ///
    /// When the supervisor cannot start it or the module never becomes ready.
    pub async fn start_catalog(&mut self) -> Result<u64, WorldError> {
        let spec = catalog_spec(&self.dirs, &self.internal_token);
        self.supervisor.declare(spec).await;
        let generation = self
            .supervisor
            .start("catalog")
            .await
            .map_err(|error| WorldError(format!("cannot start catalog: {error}")))?;
        self.supervisor.record_ready_probe("catalog", true).await;
        if !self.wait_internal_ready("catalog", generation).await {
            return Err(WorldError(format!(
                "catalog generation {generation} never answered /internal/ready with 200"
            )));
        }
        self.publish_catalog(generation);
        Ok(generation)
    }

    /// Starts the playback prototype under the supervisor and publishes it.
    ///
    /// The prototype is the "playback 原型" `07-workstreams.md` §2 sanctions for P1;
    /// its manifest is generated from the contract's three `playback` rows so
    /// `sdk::verify_routes` still compares against `contracts/routes.yaml`.
    ///
    /// # Errors
    ///
    /// When the supervisor cannot start it or it never becomes ready.
    pub async fn start_playback(&mut self) -> Result<u64, WorldError> {
        let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("demo-p1"));
        let spec = ModuleSpec::new(
            fixtures::playback_manifest("0.0.0"),
            program,
            SupervisorPolicy::Supervised,
        )
        .with_args([
            "--role".to_string(),
            "playback".to_string(),
            "--module-id".to_string(),
            "playback".to_string(),
            "--data-dir".to_string(),
            self.dirs.data.display().to_string(),
            "--db".to_string(),
            self.dirs.db_path().display().to_string(),
            "--media-root".to_string(),
            self.dirs.media.display().to_string(),
            "--token".to_string(),
            self.internal_token.clone(),
        ]);
        self.supervisor.declare(spec).await;
        let generation = self
            .supervisor
            .start("playback")
            .await
            .map_err(|error| WorldError(format!("cannot start playback: {error}")))?;
        self.supervisor.record_ready_probe("playback", true).await;
        if !self.wait_internal_ready("playback", generation).await {
            return Err(WorldError(format!(
                "playback generation {generation} never answered /internal/ready with 200"
            )));
        }
        self.gateway
            .swap_module(gateway::routing::ModuleEndpoint::new(
                "playback",
                generation,
                self.dirs
                    .socket("playback", generation)
                    .display()
                    .to_string(),
            ));
        Ok(generation)
    }

    /// C8's step 5 for catalog: one `ArcSwap` publication.
    pub fn publish_catalog(&mut self, generation: u64) {
        let socket = self.dirs.socket("catalog", generation);
        self.gateway
            .swap_module(gateway::routing::ModuleEndpoint::new(
                "catalog",
                generation,
                socket.display().to_string(),
            ));
        self.catalog_generation = generation;
    }

    /// Polls `GET /internal/ready` on a generation's socket.
    pub async fn wait_internal_ready(&self, module: &str, generation: u64) -> bool {
        let target = Target::unix(self.dirs.socket(module, generation));
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let request = Request::get("/internal/ready")
                .header("X-MT-Internal-Token", self.internal_token.clone())
                .timeout(Duration::from_secs(5));
            if let Ok(response) = httpc::send(&target, &request).await {
                if response.status == 200 {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The gateway target.
    #[must_use]
    pub fn gateway_target(&self) -> Target {
        Target::tcp(self.gateway_port)
    }

    /// `GET` through the gateway with the admin's session token (or Basic when the
    /// world has not logged in yet).
    ///
    /// # Errors
    ///
    /// When the connection fails.
    pub async fn gateway_get(&self, path: &str) -> Result<Response, httpc::HttpError> {
        let request = match &self.session_token {
            Some(token) => Request::get(path).bearer(token),
            None => Request::get(path).basic(ADMIN_USER, ADMIN_PASSWORD),
        };
        httpc::send(&self.gateway_target(), &request).await
    }

    /// Logs in through the gateway and keeps the session token.
    ///
    /// # Errors
    ///
    /// When the login request fails or the response has no token.
    pub async fn login(&mut self) -> Result<String, String> {
        let body = serde_json::json!({
            "username": ADMIN_USER,
            "password": ADMIN_PASSWORD,
        })
        .to_string();
        let response = httpc::send(
            &self.gateway_target(),
            &httpc::Request::post_json("/api/auth/login", body).timeout(Duration::from_secs(30)),
        )
        .await
        .map_err(|error| format!("login failed: {error}"))?;
        let token = response
            .json()
            .and_then(|value| {
                value
                    .get("token")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            })
            .ok_or_else(|| {
                format!(
                    "login returned HTTP {} without a token: {}",
                    response.status,
                    util::truncate(&response.text(), 200)
                )
            })?;
        self.session_token = Some(token.clone());
        Ok(token)
    }

    /// `GET` through the gateway with no credentials at all.
    ///
    /// # Errors
    ///
    /// When the connection fails.
    pub async fn gateway_get_anonymous(&self, path: &str) -> Result<Response, httpc::HttpError> {
        httpc::send(&self.gateway_target(), &Request::get(path)).await
    }

    /// `GET` straight to a module's UDS, with the internal headers the gateway sends.
    ///
    /// # Errors
    ///
    /// When the socket is unreachable.
    pub async fn module_get(
        &self,
        module: &str,
        generation: u64,
        path: &str,
    ) -> Result<Response, httpc::HttpError> {
        let request = Request::get(path)
            .header("X-MT-Internal-Token", self.internal_token.clone())
            .header("X-MT-Auth", "app");
        httpc::send(
            &Target::unix(self.dirs.socket(module, generation)),
            &request,
        )
        .await
    }

    /// The capabilities the running modules declared.
    ///
    /// # Errors
    ///
    /// When the registry mutex is poisoned.
    pub fn capabilities_json(&self) -> Result<String, String> {
        let guard = self
            .registry
            .lock()
            .map_err(|error| format!("capability registry lock: {error}"))?;
        let mut lines: Vec<String> = guard
            .provided_capabilities()
            .map(|(capability, module)| format!("{capability} <- {module}"))
            .collect();
        lines.sort();
        if lines.is_empty() {
            Ok("（没有模块声明能力：Supervisor::declare 不是生产路径，见 1.3）".to_string())
        } else {
            Ok(lines.join("\n"))
        }
    }

    /// The supervisor's view, rendered the way `GET /api/modules` renders it.
    ///
    /// # Errors
    ///
    /// Never in practice; the signature stays `Result` so a future lock failure is a
    /// scenario error rather than a panic.
    pub async fn modules_json(&self) -> Result<String, String> {
        let statuses = self.supervisor.statuses().await;
        let entries: Vec<serde_json::Value> = statuses
            .iter()
            .map(|status| {
                serde_json::json!({
                    "id": status.id,
                    "kind": status.kind,
                    "version": status.version,
                    "generation": status.generation,
                    "state": status.state.as_str(),
                    "healthy": status.state == host::ModuleState::Ready,
                    "needs_operator": status.needs_operator,
                    "last_error": status.last_error,
                })
            })
            .collect();
        serde_json::to_string_pretty(&serde_json::json!({ "modules": entries }))
            .map_err(|error| error.to_string())
    }

    /// The `generations` table for `module`.
    ///
    /// # Errors
    ///
    /// When `runtime.db` cannot be read.
    /// The highest generation the host has recorded for `module`.
    ///
    /// Used between perf rounds so the second swap goes from the generation the
    /// first one produced rather than retrying the original - swapping the same
    /// pair repeatedly would be rejected as "no change" after the first round.
    pub fn current_generation(&self, module: &str) -> Option<u64> {
        let guard = self.runtime.lock().ok()?;
        let rows = guard.generations(module).ok()?;
        rows.iter().map(|row| row.generation).max()
    }

    pub fn generations(&self, module: &str) -> Result<String, String> {
        let guard = self
            .runtime
            .lock()
            .map_err(|error| format!("runtime.db lock: {error}"))?;
        let rows = guard
            .generations(module)
            .map_err(|error| format!("runtime.db read failed: {error}"))?;
        let mut text = String::new();
        for row in rows {
            text.push_str(&format!(
                "gen {} state={} started_at={} stopped_at={} exit={}\n",
                row.generation,
                row.state,
                row.started_at,
                row.stopped_at.unwrap_or_else(|| "-".to_string()),
                row.exit_code
                    .map_or_else(|| "-".to_string(), |code| code.to_string())
            ));
        }
        Ok(text)
    }

    /// Writes one `hot_swaps` row.
    ///
    /// # Why the demo writes this row rather than the engine
    ///
    /// `hotswap::Outcome::record()` (`engine.rs:268-277`) exists to be turned into exactly
    /// this row, and `RuntimeDb::record_swap` (`runtime_db.rs:806`) exists to insert it —
    /// but **neither has a production caller**: `grep -rn '\.record_swap(' rust/services`
    /// finds only `runtime_db.rs`'s own tests, and `Outcome::record()` is called only by
    /// `services/host/tests/hot_swap.rs`. `Engine::swap` therefore returns an `Outcome`
    /// and nothing persists it, so `GET /api/modules`/the update status cannot show a swap
    /// history no matter what the engine did. That is a P1 gap against C4's host wiring,
    /// and this function is the missing call written out in the demo.
    ///
    /// # Errors
    ///
    /// When `runtime.db` cannot be written.
    // Eight arguments mirror the columns of `hot_swaps` one-for-one, which keeps
    // the call sites readable against the schema; a struct here would only move
    // the naming somewhere harder to check.
    #[allow(clippy::too_many_arguments)]
    pub fn record_swap(
        &self,
        module: &str,
        from_generation: Option<u64>,
        to_generation: u64,
        version: &str,
        package_sha256: &str,
        outcome: host::runtime_db::SwapOutcome,
        reason: Option<&str>,
    ) -> Result<i64, String> {
        let guard = self
            .runtime
            .lock()
            .map_err(|error| format!("runtime.db lock: {error}"))?;
        guard
            .record_swap(
                module,
                from_generation,
                to_generation,
                version,
                package_sha256,
                outcome,
                reason,
            )
            .map_err(|error| format!("runtime.db write failed: {error}"))
    }

    /// The `hot_swaps` table, C8's own record of every activation attempt.
    ///
    /// # Errors
    ///
    /// When `runtime.db` cannot be read.
    pub fn hot_swaps(&self) -> Result<String, String> {
        let guard = self
            .runtime
            .lock()
            .map_err(|error| format!("runtime.db lock: {error}"))?;
        let swaps = guard
            .swaps()
            .map_err(|error| format!("runtime.db read failed: {error}"))?;
        let mut text = String::new();
        for swap in swaps {
            text.push_str(&format!(
                "module={} {}→{} version={} sha={} outcome={} reason={}\n",
                swap.module,
                swap.from_generation
                    .map_or_else(|| "-".to_string(), |value| value.to_string()),
                swap.to_generation,
                swap.version,
                &swap.package_sha256[..12.min(swap.package_sha256.len())],
                swap.outcome.as_str(),
                swap.reason.unwrap_or_default()
            ));
        }
        Ok(text)
    }

    /// Takes catalog's live generation out of the supervisor and keeps it here.
    ///
    /// This is the sequence `11a5e62` was added for, with the one missing link
    /// ([`PidChild`]) supplied by the demo. Idempotent: the second call returns the
    /// handle already held, because the supervisor's slot no longer owns it.
    ///
    /// # Errors
    ///
    /// When there is neither a held generation nor a live process.
    pub async fn take_catalog(&mut self) -> Result<(), String> {
        if self.live_catalog.is_none() {
            let generation = self
                .supervisor
                .status("catalog")
                .await
                .map_or(0, |status| status.generation);
            let process = self
                .supervisor
                .take_process("catalog")
                .await
                .ok_or_else(|| "Supervisor::take_process(\"catalog\") returned None".to_string())?;
            let socket = self.dirs.socket("catalog", generation);
            self.live_catalog = Some(CurrentGeneration {
                child: Box::new(PidChild::new(process, "catalog")),
                generation,
                socket,
                manifest: fixtures::catalog_manifest(),
                stage: None,
            });
        }
        Ok(())
    }

    /// The held generation's pid, for the report.
    #[must_use]
    pub fn live_catalog_pid(&self) -> Option<u32> {
        self.live_catalog
            .as_ref()
            .and_then(|generation| generation.child.pid())
    }

    /// Shuts the supervisor down, then the handed-over generation, and reports the
    /// final state of every module.
    pub async fn shutdown(&mut self) -> String {
        self.supervisor.shutdown().await;
        if let Some(mut generation) = self.live_catalog.take() {
            generation.child.terminate().await;
        }
        let mut text = String::new();
        for status in self.supervisor.statuses().await {
            text.push_str(&format!(
                "{} gen {} => {}\n",
                status.id,
                status.generation,
                status.state.as_str()
            ));
        }
        text
    }
}

/// A [`ModuleSpec`] for catalog, with `03 §3.1`'s environment supplied by the
/// supervisor and the role supplied as an argument.
///
/// The `entry` a packaged module ships is `bin/mod-catalog`; the demo's own binary is
/// the payload (it *is* the shell for `catalog::CatalogModule`), and `--role catalog`
/// is the wrapper's argument. This is the same trick `children.rs` documents.
#[must_use]
pub fn catalog_spec(dirs: &Dirs, internal_token: &str) -> ModuleSpec {
    let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("demo-p1"));
    let spec = ModuleSpec::new(
        fixtures::catalog_manifest(),
        program,
        SupervisorPolicy::Supervised,
    );
    spec.with_args([
        "--role".to_string(),
        "catalog".to_string(),
        "--module-id".to_string(),
        "catalog".to_string(),
        "--data-dir".to_string(),
        dirs.data.display().to_string(),
        "--db".to_string(),
        dirs.db_path().display().to_string(),
        "--media-root".to_string(),
        dirs.media.display().to_string(),
        "--token".to_string(),
        internal_token.to_string(),
    ])
}

/// Bridges the supervisor's [`host::supervisor::ModuleProcess`] into C8's
/// [`ChildProcess`].
///
/// # Why this has to exist
///
/// `11a5e62` added `Supervisor::take_process` so a swap can keep the superseded
/// generation alive for `04 §2` row 3. C8's engine consumes
/// `Box<dyn ChildProcess>`, and `ModuleProcess` does not implement that trait — so
/// the two halves of the same feature do not fit together without this. Everything
/// here is measured on the real process:
///
/// * `try_exit` uses `kill -0` (through `/bin/kill`, so no `unsafe`), which is the
///   same question the supervisor asks with `try_wait`;
/// * `wait` polls that;
/// * `terminate` **delegates** to `ModuleProcess::terminate`, so the `SIGTERM` →
///   2 s → `SIGKILL` sequence and the process-group signalling are the supervisor's,
///   not a second implementation.
///
/// Holding the `ModuleProcess` inside also matters for a subtle reason: its `Drop`
/// sends `SIGKILL` to the group when the handle still owns one, so dropping it early
/// would kill the generation the swap is about to drain.
pub struct PidChild {
    process: Option<host::supervisor::ModuleProcess>,
    module: String,
}

impl std::fmt::Debug for PidChild {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PidChild")
            .field("module", &self.module)
            .field(
                "pid",
                &self.process.as_ref().and_then(|process| process.pid()),
            )
            .finish()
    }
}

impl PidChild {
    /// Wraps a supervisor process handle.
    #[must_use]
    pub fn new(process: host::supervisor::ModuleProcess, module: &str) -> Self {
        Self {
            process: Some(process),
            module: module.to_string(),
        }
    }

    /// The pid, when the handle still knows it.
    ///
    /// Named `live_pid` rather than `pid` so the `ChildProcess::pid` impl below cannot
    /// accidentally resolve to itself.
    #[must_use]
    pub fn live_pid(&self) -> Option<u32> {
        self.process.as_ref().and_then(|process| process.pid())
    }
}

impl ChildProcess for PidChild {
    fn pid(&self) -> Option<u32> {
        self.live_pid()
    }

    fn try_exit(&mut self) -> Option<Option<i32>> {
        let pid = self.live_pid()?;
        if is_alive(pid) {
            None
        } else {
            // The supervisor owns the reaping, and it never reaped this process, so
            // the true exit status is not observable here. `None` is the honest
            // answer: "gone, status unknown (killed by a signal)".
            Some(None)
        }
    }

    fn wait(&mut self) -> WaitFuture<'_> {
        Box::pin(async move {
            let pid = self.live_pid()?;
            let deadline = Instant::now() + Duration::from_secs(60);
            while is_alive(pid) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            None
        })
    }

    fn terminate(&mut self) -> TerminateFuture<'_> {
        Box::pin(async move {
            if let Some(mut process) = self.process.take() {
                // The supervisor's own `SIGTERM` → 2 s → `SIGKILL` on the group.
                process.terminate().await;
            }
        })
    }
}

/// Kills a process with `SIGKILL`, the way `04 §7`'s kill test does.
///
/// Through `/bin/kill`, so an operator can replay the same command and because this
/// crate forbids `unsafe`.
///
/// # Errors
///
/// When `kill` reports a failure, including "no such process" — the caller must not
/// claim a kill that did not happen.
pub fn kill9(pid: u32) -> Result<(), String> {
    let status = std::process::Command::new("/bin/kill")
        .args(["-9", &pid.to_string()])
        .status()
        .map_err(|error| format!("cannot run /bin/kill: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("/bin/kill -9 {pid} exited with {status}"))
    }
}

/// Whether `pid` is alive (`kill -0`), which is what a `SIGKILL` leaves behind as
/// `false` after the kernel reaps it.
#[must_use]
pub fn is_alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Reads `movies.path` for `movie_id` from a **read-only** connection.
///
/// Used by the playback prototype (`children.rs`) to prove its `/api/stream/{id}`
/// route resolves a real row instead of echoing a path from the URL. Six lines of SQL
/// here rather than a call into `mt-store`'s typed queries, because a module may only
/// hold the typed surface and `movies::get_movies` filters and decorates 50 columns to
/// answer a question this one needs one column for.
///
/// # Errors
///
/// When the database cannot be opened or the row cannot be read.
pub fn resolve_movie_path(
    db_path: &std::path::Path,
    movie_id: i64,
) -> Result<Option<String>, String> {
    let grant = mt_store::readonly::ReadGrant::all_tables(["movies"]);
    let store = mt_store::readonly::open_readonly(db_path, grant)
        .map_err(|error| format!("cannot open {}: {error}", db_path.display()))?;
    let mut statement = store
        .connection()
        .prepare("SELECT path FROM movies WHERE id=?1")
        .map_err(|error| format!("movies prepare failed: {error}"))?;
    let mut rows = statement
        .query([movie_id])
        .map_err(|error| format!("movies query failed: {error}"))?;
    match rows
        .next()
        .map_err(|error| format!("movies row failed: {error}"))?
    {
        Some(row) => {
            let path: String = row
                .get(0)
                .map_err(|error| format!("path column: {error}"))?;
            Ok(Some(path))
        }
        None => Ok(None),
    }
}

/// The `MEDIA_ROOT`-relative path a `/api/media/{*file_path}` request names.
///
/// `_resolve_media_path` (`backend/app/main.py:894`) strips null bytes and normalises
/// separators before joining under `media_root`; the prototype mirrors that so a
/// traversal attempt is a 404 through the same route, not through a demo special case.
#[must_use]
pub fn media_relative(file_path: &str) -> PathBuf {
    let cleaned = file_path.replace('\0', "").replace('\\', "/");
    PathBuf::from(cleaned.trim_start_matches('/'))
}
