//! The state one gateway process owns: swappable snapshots of routes and credentials,
//! download links, login throttling, and the frontend files.
//!
//! A request loads each snapshot once, so a password change or a module swap never makes
//! two halves of one request disagree.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};

use arc_swap::ArcSwap;
use tokio::sync::{watch, Mutex, OwnedSemaphorePermit, Semaphore};

use crate::auth::AuthState;
use crate::client::TrustedProxies;
use crate::download::{DownloadSigner, DownloadStore};
use crate::platform::HostClient;
use crate::routing::{ModuleEndpoint, ModuleState, RoutingTable, SharedRoutes};
use crate::static_files::StaticFiles;
use crate::throttle::{Policy, Throttle};

/// What the host said about the administrator account (`auth_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPhase {
    /// The host has not answered yet.
    Unknown,
    /// A new instance: the first administrator may be created.
    Setup,
    /// There is an administrator, stored or preconfigured through the environment.
    Configured,
    /// There was an administrator but the credentials are gone.
    Lost,
    /// `config.json` exists and cannot be read.
    Locked,
}

/// The credentials with the token signers derived from them.
#[derive(Debug)]
pub struct AuthSnapshot {
    /// Which auth operations make sense.
    pub phase: AuthPhase,
    /// The host's configuration revision this was read from.
    pub revision: u64,
    /// Credentials, session and media tokens.
    pub state: AuthState,
    /// Download tokens, signed with the same secret.
    pub downloads: DownloadSigner,
}

impl AuthSnapshot {
    /// An administrator with these credentials, or a new instance when they are empty.
    #[must_use]
    pub fn new(config: &AuthConfig, revision: u64) -> Self {
        let state = AuthState::new(
            config.user.clone(),
            config.password_hash.clone(),
            config.password.clone(),
        );
        let phase = if state.configured() {
            AuthPhase::Configured
        } else {
            AuthPhase::Setup
        };
        Self {
            phase,
            revision,
            downloads: DownloadSigner::new(state.secret(), state.configured()),
            state,
        }
    }

    /// No usable administrator, for the reason `phase` gives.
    #[must_use]
    pub fn without_administrator(phase: AuthPhase, revision: u64) -> Self {
        Self {
            phase,
            ..Self::new(&AuthConfig::uninitialized(), revision)
        }
    }

    /// Would the same login succeed under both?
    pub(crate) fn same_account(&self, other: &Self) -> bool {
        self.phase == other.phase && self.state.same_as(&other.state)
    }
}

/// The administrator's credentials.
#[derive(Clone, Default)]
pub struct AuthConfig {
    /// `auth_user`.
    pub user: String,
    /// `auth_password_hash`.
    pub password_hash: String,
    /// `AUTH_PASS`, used only without a hash.
    pub password: String,
}

impl AuthConfig {
    /// An install with no administrator.
    #[must_use]
    pub fn uninitialized() -> Self {
        Self::default()
    }

    /// A stored administrator.
    #[must_use]
    pub fn with_hash(user: impl Into<String>, password_hash: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            password_hash: password_hash.into(),
            ..Self::default()
        }
    }
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AuthConfig(<redacted>)")
    }
}

/// Everything fixed at startup.
#[derive(Clone)]
pub struct GatewayConfig {
    /// `frontend/dist`. `None` disables the pages and serves only the API.
    pub dist_dir: Option<PathBuf>,
    /// The directory `/api/health` probes for writability.
    pub data_dir: PathBuf,
    /// This process as `P@g`, sent as `X-MT-Module` to the host and storaged.
    pub process: String,
    /// This process's own token.
    pub internal_token: String,
    /// The externally visible scheme without a trusted proxy.
    pub scheme: String,
    /// The listener's port, used when `Host` carries none.
    pub default_port: String,
    /// The host's socket. Without it accounts cannot be created or changed.
    pub host_socket: Option<String>,
    /// The storage service's socket, for `/api/health`.
    pub storaged_socket: Option<String>,
    /// Proxies whose `X-Forwarded-*` headers are believed.
    pub trusted_proxies: TrustedProxies,
    /// `AUTH_USER` and `AUTH_PASS`, used when the host reports `auth_state: env`.
    pub environment_admin: AuthConfig,
    /// Login throttling.
    pub throttle: Policy,
}

impl GatewayConfig {
    /// The minimum configuration: an API-only gateway with no frontend.
    #[must_use]
    pub fn api_only(data_dir: impl Into<PathBuf>, internal_token: impl Into<String>) -> Self {
        Self {
            dist_dir: None,
            data_dir: data_dir.into(),
            process: "gateway@1".to_owned(),
            internal_token: internal_token.into(),
            scheme: "http".to_owned(),
            default_port: "80".to_owned(),
            host_socket: None,
            storaged_socket: None,
            trusted_proxies: TrustedProxies::default(),
            environment_admin: AuthConfig::default(),
            throttle: Policy::default(),
        }
    }
}

impl std::fmt::Debug for GatewayConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GatewayConfig")
            .field("dist_dir", &self.dist_dir)
            .field("data_dir", &self.data_dir)
            .field("process", &self.process)
            .finish_non_exhaustive()
    }
}

/// Each busy encoder can have at most one response waiting to use its class.
#[derive(Debug)]
pub(crate) struct GzipPool {
    encoders: Arc<Semaphore>,
    waiters: Semaphore,
}

impl GzipPool {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            encoders: Arc::new(Semaphore::new(capacity)),
            waiters: Semaphore::new(capacity),
        }
    }

    pub(crate) fn try_acquire(&self) -> Option<OwnedSemaphorePermit> {
        self.encoders.clone().try_acquire_owned().ok()
    }

    pub(crate) async fn acquire(&self) -> Option<OwnedSemaphorePermit> {
        if let Some(encoder) = self.try_acquire() {
            return Some(encoder);
        }
        let _waiter = self.waiters.try_acquire().ok()?;
        // A waiter retains its source body. Give local admission the same 10 s budget as
        // other gateway-local work, even for a route with no upstream transfer deadline.
        let wait = std::time::Duration::from_millis(crate::timeouts::LOCAL_MS);
        tokio::select! {
            biased;
            () = tokio::time::sleep(wait) => None,
            encoder = self.encoders.clone().acquire_owned() => encoder.ok(),
        }
    }

    #[cfg(test)]
    pub(crate) fn available_permits(&self) -> usize {
        self.encoders.available_permits()
    }
}

/// Encoder budgets are disjoint so a paused static transfer leaves the API its own codecs.
#[derive(Debug)]
pub(crate) struct GzipSlots {
    api: GzipPool,
    assets: GzipPool,
}

impl GzipSlots {
    /// Split the CPU budget, reserving at least one slot per class even on one CPU.
    pub(crate) fn new(parallelism: usize) -> Self {
        let budget = parallelism.max(2);
        let assets = budget / 2;
        Self {
            api: GzipPool::new(budget - assets),
            assets: GzipPool::new(assets),
        }
    }

    /// Call with the same normalized path used for dispatch.
    pub(crate) fn for_path(&self, path: &str) -> &GzipPool {
        if path == "/api" || path.starts_with("/api/") {
            &self.api
        } else {
            &self.assets
        }
    }
}

/// The state one gateway process owns.
#[derive(Debug)]
pub struct Gateway {
    /// Which generation of which module is running.
    pub routes: SharedRoutes,
    routes_known: AtomicBool,
    /// The credentials in force.
    pub auth: Arc<ArcSwap<AuthSnapshot>>,
    /// Held while the stored credentials are read or written, so an older answer from the
    /// host can never replace a newer one.
    pub(crate) auth_turn: Mutex<()>,
    pub(crate) throttle: Arc<Throttle>,
    /// Whether the missing `TRUSTED_PROXIES` was reported.
    pub(crate) proxy_notice: Once,
    /// PBKDF2 is deliberately slow; this keeps guesses from occupying every core.
    pub(crate) password_checks: Arc<Semaphore>,
    pub(crate) downloads: Mutex<DownloadStore>,
    /// Admissions include codecs awaiting blocking-pool cleanup.
    pub(crate) gzip_slots: GzipSlots,
    pub(crate) files: StaticFiles,
    index_html: Option<String>,
    pub(crate) host: Option<HostClient>,
    stopping: watch::Sender<bool>,
    /// The account state or the routes changed.
    updated: watch::Sender<()>,
    open: AtomicBool,
    /// Configuration fixed at startup.
    pub config: GatewayConfig,
}

impl Gateway {
    /// Build a gateway that knows its credentials and modules already.
    #[must_use]
    pub fn new(config: GatewayConfig, auth: AuthConfig, routes: RoutingTable) -> Self {
        let gateway = Self::starting(config);
        gateway.set_auth(&auth);
        gateway.set_routes(routes);
        gateway
    }

    /// Build a gateway that has yet to hear from the host. Pages load, the API answers 503.
    #[must_use]
    pub fn starting(config: GatewayConfig) -> Self {
        let files = config
            .dist_dir
            .as_deref()
            .map_or_else(StaticFiles::none, StaticFiles::from_dist);
        let mut throttle = config.throttle;
        if !config.trusted_proxies.is_empty() {
            // A private address is then one client, not a proxy.
            throttle.private_max_delay = throttle.max_delay;
        }
        let parallelism = std::thread::available_parallelism().map_or(1, usize::from);
        let gateway = Self {
            routes: Arc::default(),
            routes_known: AtomicBool::new(false),
            auth: Arc::new(ArcSwap::from_pointee(AuthSnapshot::without_administrator(
                AuthPhase::Unknown,
                0,
            ))),
            auth_turn: Mutex::default(),
            throttle: Arc::new(Throttle::new(throttle)),
            proxy_notice: Once::new(),
            password_checks: Arc::new(Semaphore::new((parallelism / 2).clamp(1, 4))),
            downloads: Mutex::default(),
            gzip_slots: GzipSlots::new(parallelism),
            index_html: files.index(),
            files,
            host: HostClient::new(&config),
            stopping: watch::Sender::new(false),
            updated: watch::Sender::new(()),
            open: AtomicBool::new(false),
            config,
        };
        gateway.publish(RoutingTable::empty());
        gateway
    }

    /// Replace the whole routing table. Requests already forwarded keep the old one.
    pub fn set_routes(&self, table: RoutingTable) {
        self.publish(table);
        self.routes_known.store(true, Ordering::Release);
        self.updated.send_replace(());
    }

    /// The host is not hot-swapped, so its endpoint is fixed for the gateway's lifetime.
    fn publish(&self, mut table: RoutingTable) {
        if let Some(socket) = &self.config.host_socket {
            table.set(ModuleEndpoint::new("host", 1, socket));
        }
        self.routes.store(Arc::new(table));
    }

    /// Publish one module's new generation and leave the others as they are.
    pub fn swap_module(&self, endpoint: ModuleEndpoint) {
        self.routes.rcu(|current| {
            let mut next = RoutingTable::clone(current);
            next.set(endpoint.clone());
            next
        });
    }

    /// Change one known module's state without changing its generation.
    pub fn set_module_state(&self, module: &str, state: ModuleState) {
        self.routes.rcu(|current| {
            let mut next = RoutingTable::clone(current);
            if let Some(endpoint) = current.module(module) {
                next.set(ModuleEndpoint {
                    state,
                    ..endpoint.clone()
                });
            }
            next
        });
    }

    /// Replace the credentials. Tokens signed with the old ones stop working.
    pub fn set_auth(&self, config: &AuthConfig) {
        self.put_in_force(Arc::new(AuthSnapshot::new(config, 0)));
    }

    pub(crate) fn put_in_force(&self, auth: Arc<AuthSnapshot>) {
        self.auth.store(auth);
        self.updated.send_replace(());
    }

    /// Resolves once sessions of `auth` are no longer accepted.
    pub(crate) fn signed_out(
        &self,
        auth: Arc<AuthSnapshot>,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut changed = self.updated.subscribe();
        let current = Arc::clone(&self.auth);
        async move { while current.load().same_account(&auth) && changed.changed().await.is_ok() {} }
    }

    /// The current auth snapshot.
    #[must_use]
    pub fn auth(&self) -> arc_swap::Guard<Arc<AuthSnapshot>> {
        self.auth.load()
    }

    /// The current routing snapshot.
    #[must_use]
    pub fn routes(&self) -> arc_swap::Guard<Arc<RoutingTable>> {
        self.routes.load()
    }

    /// The `index.html` text, if a frontend is loaded.
    #[must_use]
    pub fn index(&self) -> Option<&str> {
        self.index_html.as_deref()
    }

    /// Has the host reported both the account state and the modules?
    #[must_use]
    pub fn informed(&self) -> bool {
        self.auth().phase != AuthPhase::Unknown && self.routes_known.load(Ordering::Acquire)
    }

    /// Resolves once [`Gateway::informed`] is true.
    pub async fn wait_for_host(&self) {
        let mut updated = self.updated.subscribe();
        while !self.informed() && updated.changed().await.is_ok() {}
    }

    /// Does the gateway take requests? This is what it tells the host.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    /// The public port is open.
    pub fn set_ready(&self) {
        self.open.store(true, Ordering::Release);
    }

    /// End the streams that would otherwise never finish.
    pub fn begin_shutdown(&self) {
        self.stopping.send_replace(true);
    }

    /// Resolves once [`Gateway::begin_shutdown`] was called.
    pub fn stopping(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut stopping = self.stopping.subscribe();
        async move {
            let _ = stopping.wait_for(|stopping| *stopping).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gateway(auth: AuthConfig) -> Gateway {
        Gateway::new(
            GatewayConfig::api_only("/tmp/mt-gateway-test", "token"),
            auth,
            RoutingTable::empty(),
        )
    }

    #[test]
    fn with_known_proxies_a_private_address_waits_as_long_as_any_other() {
        let mut config = GatewayConfig::api_only("/tmp/mt-gateway-test", "token");
        let client = "192.168.1.5".parse().ok();
        for (proxies, longest) in [("", 60), ("172.18.0.0/16", 900)] {
            config.trusted_proxies = TrustedProxies::parse(proxies).0;
            let gateway = Gateway::starting(config.clone());
            for _ in 0..40 {
                gateway.throttle.failed(client, None);
            }
            let wait = gateway.throttle.blocked(client).unwrap();
            assert_eq!(wait.as_secs_f64().ceil() as u64, longest, "{proxies}");
        }
    }

    #[test]
    fn a_gateway_is_ready_once_it_knows_the_account_and_the_modules() {
        let gateway = Gateway::starting(GatewayConfig::api_only("/tmp/mt-gateway-test", "token"));
        assert!(!gateway.informed());
        gateway.set_routes(RoutingTable::empty());
        assert!(!gateway.informed());
        gateway.set_auth(&AuthConfig::uninitialized());
        assert!(gateway.informed());
    }

    #[test]
    fn every_token_family_follows_a_credential_change() {
        let gateway = gateway(AuthConfig::uninitialized());
        assert_eq!(gateway.auth().phase, AuthPhase::Setup);
        assert_eq!(gateway.auth().downloads.mint("GET", "/a", 100, "n"), None);
        gateway.set_auth(&AuthConfig::with_hash("admin", "pbkdf2:aa:bb"));
        let first = gateway.auth.load_full();
        let session = first.state.sign_session(100, "n").unwrap();
        let download = first.downloads.mint("GET", "/a", 100, "n").unwrap();
        assert!(first.downloads.verify(&download, "GET", "/a", 50).is_ok());
        gateway.set_auth(&AuthConfig::with_hash("admin", "pbkdf2:cc:dd"));
        assert!(!gateway.auth().state.verify_session(&session, 50));
        assert!(!gateway
            .auth()
            .downloads
            .verify(&download, "GET", "/a", 50)
            .is_ok());
    }

    #[test]
    fn swapping_one_module_leaves_the_others_and_running_requests_alone() {
        let gateway = gateway(AuthConfig::uninitialized());
        gateway.set_routes(RoutingTable::with_modules([
            ModuleEndpoint::new("catalog", 1, "/run/catalog/1.sock"),
            ModuleEndpoint::new("scan", 4, "/run/scan/4.sock"),
        ]));
        let held = gateway.routes();
        gateway.swap_module(ModuleEndpoint::new("catalog", 2, "/run/catalog/2.sock"));
        assert_eq!(held.module("catalog").unwrap().gen, 1);
        assert_eq!(gateway.routes().module("catalog").unwrap().gen, 2);
        assert_eq!(gateway.routes().module("scan").unwrap().gen, 4);
    }

    #[test]
    fn a_state_change_keeps_the_generation_and_never_invents_a_module() {
        let gateway = gateway(AuthConfig::uninitialized());
        gateway.set_routes(RoutingTable::with_modules([ModuleEndpoint::new(
            "catalog",
            3,
            "/run/catalog/3.sock",
        )]));
        gateway.set_module_state("catalog", ModuleState::Unavailable);
        gateway.set_module_state("ghost", ModuleState::Ready);
        let routes = gateway.routes();
        let catalog = routes.module("catalog").unwrap();
        assert_eq!((catalog.gen, catalog.state), (3, ModuleState::Unavailable));
        assert!(routes.module("ghost").is_none());
    }

    #[test]
    fn the_host_endpoint_survives_every_table_replacement() {
        let mut config = GatewayConfig::api_only("/tmp/mt-gateway-test", "token");
        config.host_socket = Some("/run/host.sock".to_owned());
        let gateway = Gateway::starting(config);
        assert!(gateway.routes().module("host").is_some());
        gateway.set_routes(RoutingTable::empty());
        assert!(gateway.routes().module("host").is_some());
    }

    #[test]
    fn debug_output_names_no_credential() {
        let mut config = GatewayConfig::api_only("/tmp/mt-gateway-test", "own-token");
        config.environment_admin.password = "plaintext".to_owned();
        let gateway = Gateway::new(
            config,
            AuthConfig::with_hash("admin", "stored-hash"),
            RoutingTable::empty(),
        );
        let shown = format!("{gateway:?} {:?}", gateway.config.environment_admin);
        for secret in ["own-token", "plaintext", "stored-hash"] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
}
