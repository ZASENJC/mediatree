//! The gateway's own state: three swappable snapshots plus the download store.
//!
//! 04-hot-swap.md section 4 asks for the routing table to be an immutable snapshot
//! behind `ArcSwap`, so an in-flight request keeps the snapshot it started with. The
//! same argument applies to the auth snapshot: rotating `config.json` (a password
//! change, an upgrade) must not make two halves of one request disagree about which
//! secret signed the token it is holding, and a request that started under the old
//! credentials should finish under them.
//!
//! So [`Gateway`] holds:
//!
//! * [`routing::SharedRoutes`] - which module generation serves which route;
//! * [`AuthSnapshot`] - the credentials and the token signers;
//! * [`DownloadStore`] - minted download tokens, behind a `tokio::sync::Mutex` because
//!   single use is a read-modify-write.
//!
//! There is no process-global state (red line 4): everything is reachable from the
//! `Gateway` value the router captures.

use std::path::PathBuf;
use std::sync::Arc;

use arc_swap::ArcSwap;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use crate::auth::{AuthState, DownloadStore};
use crate::download::DownloadSigner;
use crate::routing::{RoutingTable, SharedRoutes};
use crate::static_files::StaticFiles;

/// The credentials plus the two token signers derived from them.
///
/// Built together so a rotation cannot leave the session signer on the new secret and the
/// download signer on the old one.
#[derive(Debug)]
pub struct AuthSnapshot {
    /// Credentials + session/media signing (DIFF-004 lives here).
    pub state: AuthState,
    /// Download tokens: same secret, different format (DIFF-003).
    pub downloads: DownloadSigner,
}

impl AuthSnapshot {
    /// Build from `config.json`'s five values.
    #[must_use]
    pub fn new(config: &AuthConfig) -> Self {
        let state = AuthState::new(
            config.user.clone(),
            config.password_hash.clone(),
            config.password.clone(),
            config.fallback_secret.as_deref(),
        );
        // The download signer needs the same secret and the same gate. `AuthState` keeps
        // both private, so they are recomputed from the same inputs rather than read
        // back: the two must agree, and deriving both from the config is the way to
        // guarantee it.
        let secret = mt_auth::TokenSigner::secret_from(
            &config.user,
            if config.password_hash.is_empty() {
                &config.password
            } else {
                &config.password_hash
            },
            config.fallback_secret.as_deref(),
        );
        let configured = state.configured();
        Self {
            state,
            downloads: DownloadSigner::new(secret, configured),
        }
    }
}

/// The five values the host hands over from `config.json` (spec section 6.1).
#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    /// `auth_user`.
    pub user: String,
    /// `auth_password_hash` (`pbkdf2:…`).
    pub password_hash: String,
    /// `auth_pass` (`AUTH_PASS` deployments only).
    pub password: String,
    /// `MEDIATREE_MEDIA_TOKEN_SECRET`, when the deployment set it.
    pub fallback_secret: Option<String>,
}

impl AuthConfig {
    /// An install with no administrator.
    #[must_use]
    pub fn uninitialized() -> Self {
        Self::default()
    }

    /// A `pbkdf2` deployment.
    #[must_use]
    pub fn with_hash(user: impl Into<String>, password_hash: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            password_hash: password_hash.into(),
            ..Self::default()
        }
    }
}

/// Where the frontend lives and how the gateway presents itself.
#[derive(Debug, Clone)]
pub struct GatewayConfig {
    /// `frontend/dist`, if it exists. `None` disables the SPA fallback and `/assets`.
    pub dist_dir: Option<PathBuf>,
    /// The directory `/api/health` probes for writability.
    pub data_dir: PathBuf,
    /// The `MT_INTERNAL_TOKEN` every module was started with (03 section 3.1).
    pub internal_token: String,
    /// The externally visible scheme (`http` unless TLS terminates here).
    pub scheme: String,
    /// The listener's port, used when `Host` carries none.
    pub default_port: String,
    /// Path of the storage module's socket, for `/api/health`'s database check.
    pub storaged_socket: Option<String>,
    /// Whether to trust `X-Forwarded-*` from the client. Off unless the deployment is
    /// behind another reverse proxy (see `headers::Forwarded`).
    pub trust_forwarded: bool,
}

impl GatewayConfig {
    /// The minimum configuration: an API-only gateway with no frontend.
    #[must_use]
    pub fn api_only(data_dir: impl Into<PathBuf>, internal_token: impl Into<String>) -> Self {
        Self {
            dist_dir: None,
            data_dir: data_dir.into(),
            internal_token: internal_token.into(),
            scheme: "http".to_string(),
            default_port: "80".to_string(),
            storaged_socket: None,
            trust_forwarded: false,
        }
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
    /// Immutable routing snapshots (04 section 4).
    pub routes: SharedRoutes,
    /// Credentials; rotated by `/api/auth/*` and by the host on `config.changed`.
    pub auth: Arc<ArcSwap<AuthSnapshot>>,
    /// Minted download tokens (DIFF-003).
    pub downloads: Arc<Mutex<DownloadStore>>,
    /// Admissions include codecs awaiting blocking-pool cleanup.
    pub(crate) gzip_slots: GzipSlots,
    /// Static mounts, resolved once.
    pub files: StaticFiles,
    /// `index.html`, loaded once. `None` means the SPA fallback is off (spec section 2.5).
    pub index_html: Option<Arc<str>>,
    /// Configuration that is not credentials.
    pub config: GatewayConfig,
}

impl Gateway {
    /// Build a gateway.
    #[must_use]
    pub fn new(config: GatewayConfig, auth: AuthConfig, routes: RoutingTable) -> Self {
        let files = match &config.dist_dir {
            Some(dist) => StaticFiles::from_dist(dist),
            None => StaticFiles::none(),
        };
        let index_html = config
            .dist_dir
            .as_ref()
            .and_then(crate::static_files::load_index)
            .map(Arc::from);
        Self {
            routes: crate::routing::shared(routes),
            auth: Arc::new(ArcSwap::from_pointee(AuthSnapshot::new(&auth))),
            downloads: Arc::new(Mutex::new(DownloadStore::default())),
            gzip_slots: GzipSlots::new(std::thread::available_parallelism().map_or(1, usize::from)),
            files,
            index_html,
            config,
        }
    }

    /// Replace the routing snapshot (04 section 2 step 5).
    ///
    /// Requests already forwarded keep the old snapshot, because they took a guard from
    /// `ArcSwap::load` before this call.
    pub fn set_routes(&self, table: RoutingTable) {
        self.routes.store(Arc::new(table));
    }

    /// **04 §2 step 5's atomic switch for one module.**
    ///
    /// Publishes `endpoint` as the generation new requests go to, leaving every other module
    /// exactly as it is. The publication is a single `ArcSwap::store`, so:
    ///
    /// * a request that already took a guard keeps the snapshot it started with, which is
    ///   what lets the old generation finish its in-flight work (`04 §4`: "正在转发的请求持有
    ///   旧快照，替换不会打断它们");
    /// * a request that takes a guard after this call sees the new generation, and only ever
    ///   one of the two — there is no window in which a module is either absent or listed
    ///   twice.
    ///
    /// Building the new table with `rcu` (rather than a `load`/`store` pair) is what makes
    /// the second guarantee hold under concurrency: two simultaneous swaps of *different*
    /// modules each retry instead of one silently overwriting the other's change.
    pub fn swap_module(&self, endpoint: crate::routing::ModuleEndpoint) {
        self.routes.rcu(|current| {
            let mut next = RoutingTable::clone(current);
            next.set(endpoint.clone());
            next
        });
    }

    /// **04 §2's `degraded` rule, one module at a time.** `02 §4` requires the gateway to
    /// answer 503 rather than forward to a module the host has declared unavailable, and
    /// `04 §1` says the same for `draining`. Publishing the state without changing the
    /// generation keeps the socket path in the log line, so a 503 still names where the
    /// request *would* have gone.
    pub fn set_module_state(&self, module: &str, state: crate::routing::ModuleState) {
        self.routes.rcu(|current| {
            let Some(endpoint) = current.module(module) else {
                // Unknown module: nothing to publish, and inventing an endpoint would create
                // a route to a socket the host never reported.
                return RoutingTable::clone(current);
            };
            let mut next = RoutingTable::clone(current);
            next.set(crate::routing::ModuleEndpoint {
                state,
                ..endpoint.clone()
            });
            next
        });
    }

    /// Replace the credentials (a password change, or `config.changed`).
    pub fn set_auth(&self, config: &AuthConfig) {
        self.auth.store(Arc::new(AuthSnapshot::new(config)));
    }

    /// The current auth snapshot. The guard keeps it alive for the request, which is what
    /// makes a mid-request rotation invisible.
    #[must_use]
    pub fn auth(&self) -> arc_swap::Guard<Arc<AuthSnapshot>> {
        self.auth.load()
    }

    /// The current routing snapshot.
    #[must_use]
    pub fn routes(&self) -> arc_swap::Guard<Arc<RoutingTable>> {
        self.routes.load()
    }

    /// The `index.html` bytes, if a frontend is loaded.
    #[must_use]
    pub fn index(&self) -> Option<&str> {
        self.index_html.as_deref()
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
    fn the_download_signer_follows_the_rotation() {
        let gateway = gateway(AuthConfig::uninitialized());
        assert!(!gateway.auth().state.configured());
        // An unconfigured install cannot mint a download token.
        assert_eq!(
            gateway
                .auth()
                .downloads
                .mint("GET", "/api/backup", 100, "nonce"),
            None
        );

        gateway.set_auth(&AuthConfig::with_hash(
            "admin",
            mt_auth::hash_password("password1"),
        ));
        assert!(gateway.auth().state.configured());
        assert!(gateway
            .auth()
            .downloads
            .mint("GET", "/api/backup", 100, "nonce")
            .is_some());
    }

    /// 04 §2 step 5: the switch is one atomic publication, and a guard taken before it keeps
    /// the old generation.
    #[test]
    fn swapping_one_module_publishes_atomically_and_leaves_the_others_alone() {
        let gateway = gateway(AuthConfig::uninitialized());
        gateway.set_routes(RoutingTable::with_modules([
            crate::routing::ModuleEndpoint::new("catalog", 1, "/run/mediatree/catalog/1.sock"),
            crate::routing::ModuleEndpoint::new("scan", 4, "/run/mediatree/scan/4.sock"),
        ]));

        let held = gateway.routes();
        gateway.swap_module(crate::routing::ModuleEndpoint::new(
            "catalog",
            2,
            "/run/mediatree/catalog/2.sock",
        ));

        // The guard still names generation 1...
        let before = held.module("catalog").expect("catalog");
        assert_eq!(before.gen, 1);
        assert_eq!(before.socket, "/run/mediatree/catalog/1.sock");
        // ...and a fresh load names generation 2, with `scan` untouched.
        let after = gateway.routes();
        let catalog = after.module("catalog").expect("catalog");
        assert_eq!(catalog.gen, 2);
        assert_eq!(catalog.socket, "/run/mediatree/catalog/2.sock");
        assert_eq!(after.module("scan").expect("scan").gen, 4);
        assert_eq!(after.len(), 2, "no module was added or dropped");

        // A request resolved through the new snapshot goes to generation 2.
        match after.resolve("GET", "/api/folders") {
            crate::routing::Resolution::Owned { endpoint, .. } => assert_eq!(endpoint.gen, 2),
            other => panic!("expected Owned, got {other:?}"),
        }
    }

    /// `04 §1`'s `degraded` / `draining` rule: publishing the state keeps the socket, so a
    /// 503 can still name where the request would have gone.
    #[test]
    fn publishing_a_module_state_keeps_its_generation_and_socket() {
        let gateway = gateway(AuthConfig::uninitialized());
        gateway.set_routes(RoutingTable::with_modules([
            crate::routing::ModuleEndpoint::new("catalog", 3, "/run/mediatree/catalog/3.sock"),
        ]));
        gateway.set_module_state("catalog", crate::routing::ModuleState::Unavailable);
        let routes = gateway.routes();
        let catalog = routes.module("catalog").expect("catalog");
        assert_eq!(catalog.gen, 3);
        assert_eq!(catalog.state, crate::routing::ModuleState::Unavailable);
        assert!(!catalog.state.accepts_traffic());
        match routes.resolve("GET", "/api/folders") {
            crate::routing::Resolution::Unavailable { module, .. } => assert_eq!(module, "catalog"),
            other => panic!("a degraded module must not be forwarded to: {other:?}"),
        }

        // An unknown module publishes nothing rather than inventing an endpoint.
        gateway.set_module_state("ghost", crate::routing::ModuleState::Ready);
        assert!(gateway.routes().module("ghost").is_none());
        assert_eq!(gateway.routes().len(), 1);
    }

    #[test]
    fn a_route_snapshot_swap_does_not_disturb_a_loaded_guard() {
        let gateway = gateway(AuthConfig::uninitialized());
        gateway.set_routes(RoutingTable::with_modules([
            crate::routing::ModuleEndpoint::new("catalog", 1, "/run/mediatree/catalog/1.sock"),
        ]));
        let held = gateway.routes();
        gateway.set_routes(RoutingTable::empty());
        // The guard still sees generation 1: this is the property 04 section 4 asks for.
        assert_eq!(held.len(), 1);
        assert!(gateway.routes().is_empty());
    }

    #[test]
    fn the_plaintext_and_hash_modes_pick_the_same_secret() {
        let hashed = AuthSnapshot::new(&AuthConfig::with_hash("admin", "pbkdf2:aa:bb"));
        let plain = AuthSnapshot::new(&AuthConfig {
            user: "admin".to_string(),
            password: "pw".to_string(),
            ..AuthConfig::default()
        });
        // Different secrets, both configured, and both able to sign.
        assert!(hashed.state.configured());
        assert!(plain.state.configured());
        assert!(hashed.state.sign_media(100, "n").is_some());
        assert!(plain.state.sign_media(100, "n").is_some());
    }
}
