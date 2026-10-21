//! The host's HTTP surface: three public routes and the `/internal/*` API
//! (`02-architecture.md` §2.1, `03-contracts.md` §3.4 and §7, task cards C4b / C4c / C4d).
//!
//! # The routes
//!
//! | route | auth | source |
//! |---|---|---|
//! | `GET /api/config` | app | `main.py:356-367` |
//! | `POST /api/config` | app | `main.py:371-388` |
//! | `GET /api/version` | **public** | DIFF-015, `updater.py:244-260` |
//! | `GET /api/modules` | app | `03 §7`, new |
//! | `POST /api/modules/{id}/enable` / `disable` / `restart` | app | `03 §7`, new |
//! | `GET /api/capabilities` | app | `03 §7`, new |
//! | `GET /internal/config` | internal token | `03 §3.4` |
//! | `POST /internal/events/publish` | internal token | `03 §3.4` |
//! | `GET /internal/events/subscribe` | internal token | `03 §3.4`, NDJSON |
//! | `GET /internal/capabilities/resolve` | internal token | `03 §3.4` |
//! | `GET /internal/modules` | internal token | the gateway's route table source (C5) |
//!
//! # Why `GET /api/version` may be public and nothing else here is
//!
//! `contracts/routes.yaml` marks exactly one of these rows `auth: public`, and the
//! frozen allowlist lives in the gateway (ADR-007). The host re-checks the level from
//! `X-MT-Auth` for every non-public route anyway (`03 §3.2`'s "双重保险"): the
//! gateway sets that header, and a request that bypasses the gateway would carry no
//! header at all, which fails closed here.
//!
//! # Error envelope
//!
//! `03 §1.1`: a business error is `{"detail": "<text>"}` with the original status.
//! The 400s this module raises keep the Chinese text of `main.py`'s messages where
//! Python had one, and use English identifiers for field names (06 §3 red line 9).

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use contracts::routes::Auth;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::capabilities::{Registry, Resolution};
use crate::config::{apply_config_patch, ConfigFile};
use crate::lifecycle::ModuleState;
use crate::runtime_db::RuntimeDb;
use crate::supervisor::{Command, Supervisor};
use crate::version::VersionState;

/// The internal token header (`03 §3.2`).
pub const INTERNAL_TOKEN_HEADER: &str = "x-mt-internal-token";
/// The gateway's auth assertion (`03 §3.2`).
pub const AUTH_HEADER: &str = "x-mt-auth";

/// The state every handler reads.
///
/// One `Arc<AppState>` rather than several `Extension`s: the host's pieces are
/// interdependent (a config change publishes an event; a module transition updates
/// the registry), and threading four clones through every handler would hide that.
#[derive(Debug)]
pub struct AppState {
    /// The config service.
    pub config: std::sync::Mutex<ConfigFile>,
    /// The version state, resolved at start-up so `/api/version` is pure.
    pub version: VersionState,
    /// The capability registry.
    ///
    /// An `Arc<Mutex<…>>` rather than a plain field because the supervisor's
    /// [`crate::supervisor::Recorder`] needs the same registry: a state transition must
    /// flip capability resolution immediately (`02 §4`: a degraded module stops
    /// serving), and two copies would disagree the moment one of them moved.
    pub capabilities: Arc<std::sync::Mutex<Registry>>,
    /// `runtime.db`.
    pub runtime: Arc<std::sync::Mutex<RuntimeDb>>,
    /// The supervisor's handle.
    pub supervisor: Supervisor,
    /// `MT_MEDIA_ROOT`, so `GET /api/config` can report it (`main.py:363`).
    pub media_root: String,
    /// The internal token every `/internal/*` call must present.
    pub internal_token: Arc<str>,
    /// The config version counter, bumped on every successful write so a module can
    /// tell two snapshots apart (`Sdk`'s `ConfigSnapshot::version`).
    pub config_version: std::sync::atomic::AtomicU64,
    /// Where host listens for modules and for the gateway (`03 §3.1`).
    pub host_socket: std::path::PathBuf,
}

impl AppState {
    /// Builds the state from its pieces.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: ConfigFile,
        version: VersionState,
        registry: Registry,
        runtime: RuntimeDb,
        supervisor: Supervisor,
        media_root: impl Into<String>,
        internal_token: impl Into<Arc<str>>,
        host_socket: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            config: std::sync::Mutex::new(config),
            version,
            capabilities: Arc::new(std::sync::Mutex::new(registry)),
            runtime: Arc::new(std::sync::Mutex::new(runtime)),
            supervisor,
            media_root: media_root.into(),
            internal_token: internal_token.into(),
            config_version: std::sync::atomic::AtomicU64::new(1),
            host_socket: host_socket.into(),
        }
    }

    /// The capability registry handle the supervisor's recorder must share.
    #[must_use]
    pub fn registry_handle(&self) -> Arc<std::sync::Mutex<Registry>> {
        Arc::clone(&self.capabilities)
    }

    /// The internal socket the gateway forwards to (`03 §3.1`).
    #[must_use]
    pub fn host_socket(&self) -> std::path::PathBuf {
        self.host_socket.clone()
    }

    /// The paths the host hands to children, from the supervisor's view.
    #[must_use]
    pub fn host_paths(&self) -> crate::supervisor::HostPaths {
        self.supervisor.paths().clone()
    }
}

/// The router.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/config", get(get_config).post(post_config))
        .route("/api/version", get(get_version))
        .route("/api/modules", get(list_modules))
        .route("/api/modules/{id}/enable", post(enable_module))
        .route("/api/modules/{id}/disable", post(disable_module))
        .route("/api/modules/{id}/restart", post(restart_module))
        .route("/api/capabilities", get(list_capabilities))
        .route("/internal/config", get(internal_config))
        .route("/internal/capabilities/resolve", get(internal_resolve))
        .route("/internal/modules", get(internal_modules))
        .route("/internal/events/publish", post(internal_publish))
        .route("/internal/events/subscribe", get(internal_subscribe))
        .with_state(state)
}

// --------------------------------------------------------------------------- //
// helpers
// --------------------------------------------------------------------------- //

/// `{"detail": "…"}` with `status` (`03 §1.1`).
fn detail(status: StatusCode, text: impl Into<String>) -> Response {
    let mut body = Map::new();
    body.insert("detail".to_string(), Value::String(text.into()));
    (status, Json(Value::Object(body))).into_response()
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Checks `X-MT-Auth` the way the SDK's `route_auth` middleware does (`03 §3.2`).
///
/// A `public` route needs nothing. Everything else needs a level that satisfies the
/// declared one; an absent header fails closed rather than defaulting to `public`.
fn authorized(headers: &HeaderMap, required: Auth) -> bool {
    if required == Auth::Public {
        return true;
    }
    let Some(asserted) = headers
        .get(AUTH_HEADER)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    Auth::parse(asserted).is_some_and(|level| level.satisfies(required))
}

/// Checks the internal token in constant time (`03 §3.2`, `mt-ipc`'s rule).
fn internal_authorized(headers: &HeaderMap, expected: &str) -> bool {
    let Some(presented) = headers
        .get(INTERNAL_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    if expected.is_empty() || presented.len() != expected.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in presented.bytes().zip(expected.bytes()) {
        difference |= left ^ right;
    }
    difference == 0
}

/// Answers `401 {"detail": "Unauthorized"}` (`03 §1.1`).
fn unauthorized() -> Response {
    detail(StatusCode::UNAUTHORIZED, "Unauthorized")
}

// --------------------------------------------------------------------------- //
// public routes
// --------------------------------------------------------------------------- //

/// `GET /api/config` — `main.py:356-367`, keys in Python's order.
async fn get_config(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !authorized(&headers, Auth::App) {
        return unauthorized();
    }
    let config = lock(&state.config);
    let body = crate::config::get_config_response(config.config(), &state.media_root);
    Json(Value::Object(body)).into_response()
}

/// `GET /api/version` — DIFF-015, the eight keys of B9 Q5, **public**.
async fn get_version(State(state): State<Arc<AppState>>) -> Response {
    Json(Value::Object(state.version.response())).into_response()
}

/// `POST /api/config` — `main.py:371-388`.
async fn post_config(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !authorized(&headers, Auth::App) {
        return unauthorized();
    }
    let patch = {
        let mut config = lock(&state.config);
        let patch = match apply_config_patch(config.config_mut(), &body) {
            Ok(patch) => patch,
            // `main.py` raised `ValueError` → 500 for a bad number. A 400 with a
            // Chinese `detail` is the DIFF-052 reading of the same client mistake,
            // applied here so the frontend shows a real message.
            Err(error) => return detail(StatusCode::BAD_REQUEST, error.to_string()),
        };
        // Python calls `save_config()` unconditionally, and so does this: the write is
        // atomic (DIFF-006), so an unchanged POST costs one rename and nothing else.
        if let Err(error) = config.save() {
            return detail(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
        patch
    };
    // Only a real change is worth an event: `config.changed` makes every module
    // re-read, and re-reading on a no-op POST would be pure overhead.
    if !patch.is_empty() {
        let version = state
            .config_version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        publish_config_changed(&state, version);
    }
    let mut ok = Map::new();
    ok.insert("ok".to_string(), Value::Bool(true));
    Json(Value::Object(ok)).into_response()
}

/// Publishes `config.changed` (`02 §3.2`: host → 所有模块).
fn publish_config_changed(state: &AppState, version: u64) {
    let mut data = Map::new();
    data.insert("version".to_string(), Value::from(version));
    let event = contracts::events::EventEnvelope::new(
        ulid(),
        contracts::events::EventType::ConfigChanged,
        "host@1",
        iso8601_now(),
        String::new(),
        data,
    );
    let runtime = lock(&state.runtime);
    let _ = runtime.publish_event(&event);
}

/// `GET /api/modules` — `03 §7`: id, kind, version, gen, state, health, 最近错误.
async fn list_modules(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !authorized(&headers, Auth::App) {
        return unauthorized();
    }
    let statuses = state.supervisor.statuses().await;
    let modules: Vec<Value> = statuses
        .iter()
        .map(|status| {
            let mut entry = Map::new();
            entry.insert("id".to_string(), Value::String(status.id.clone()));
            entry.insert("kind".to_string(), Value::String(status.kind.clone()));
            entry.insert("version".to_string(), Value::String(status.version.clone()));
            entry.insert("generation".to_string(), Value::from(status.generation));
            // The seven spellings of 03 §7, and nothing else.
            entry.insert(
                "state".to_string(),
                Value::String(status.state.as_str().to_string()),
            );
            // `health` is what the last probe said. `ready`/`degraded` already encode
            // it, so this is the coarse boolean a UI badge can read without parsing
            // the state machine.
            entry.insert(
                "healthy".to_string(),
                Value::Bool(status.state == ModuleState::Ready),
            );
            entry.insert(
                "needs_operator".to_string(),
                Value::Bool(status.needs_operator),
            );
            match &status.last_error {
                Some(error) => {
                    entry.insert("last_error".to_string(), Value::String(error.clone()));
                }
                None => {
                    entry.insert("last_error".to_string(), Value::Null);
                }
            }
            Value::Object(entry)
        })
        .collect();
    let mut body = Map::new();
    body.insert("modules".to_string(), Value::Array(modules));
    Json(Value::Object(body)).into_response()
}

/// `POST /api/modules/{id}/enable` (`03 §7`).
async fn enable_module(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    module_command(
        &state,
        &headers,
        &id,
        Command::Enable { module: id.clone() },
    )
    .await
}

/// `POST /api/modules/{id}/disable` (`03 §7`).
///
/// `03 §7`: "内置核心服务不允许停用". Refusing here (400, not 403) matches the
/// "client asked for something invalid" reading and keeps the frontend's error
/// handling on the `detail` field.
async fn disable_module(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !authorized(&headers, Auth::App) {
        return unauthorized();
    }
    if let Some(status) = state.supervisor.status(&id).await {
        if status.kind == "core-service" {
            return detail(
                StatusCode::BAD_REQUEST,
                format!("`{id}` 是内置核心服务，不允许停用"),
            );
        }
    } else {
        return detail(StatusCode::NOT_FOUND, format!("unknown module `{id}`"));
    }
    module_command(
        &state,
        &headers,
        &id,
        Command::Disable { module: id.clone() },
    )
    .await
}

/// `POST /api/modules/{id}/restart` (`03 §7`).
async fn restart_module(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    module_command(
        &state,
        &headers,
        &id,
        Command::Restart { module: id.clone() },
    )
    .await
}

async fn module_command(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
    command: Command,
) -> Response {
    if !authorized(headers, Auth::App) {
        return unauthorized();
    }
    if state.supervisor.status(id).await.is_none() {
        return detail(StatusCode::NOT_FOUND, format!("unknown module `{id}`"));
    }
    match state.supervisor.apply_command(command).await {
        Ok(generation) => {
            let mut body = Map::new();
            body.insert("ok".to_string(), Value::Bool(true));
            body.insert("id".to_string(), Value::String(id.to_string()));
            body.insert("generation".to_string(), Value::from(generation));
            Json(Value::Object(body)).into_response()
        }
        Err(error) => detail(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

/// `GET /api/capabilities` — `03 §7`: 各能力当前由哪个模块提供，是否可用.
async fn list_capabilities(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !authorized(&headers, Auth::App) {
        return unauthorized();
    }
    let registry = lock(&state.capabilities);
    // A cycle is a packaging error the operator has to see: it is reported as its own
    // field rather than folded into `available`, because a cycle does not make a
    // capability unavailable - it makes the whole start-up order unbuildable
    // (02 §3.1 "发现循环就拒绝启动相关模块").
    let cycles: Vec<Value> = registry
        .detect_cycles()
        .into_iter()
        .map(|cycle| {
            let mut entry = Map::new();
            entry.insert(
                "modules".to_string(),
                Value::Array(
                    cycle
                        .modules
                        .iter()
                        .map(|module| Value::String(module.clone()))
                        .collect(),
                ),
            );
            entry.insert(
                "capabilities".to_string(),
                Value::Array(
                    cycle
                        .capabilities
                        .iter()
                        .map(|capability| Value::String(capability.clone()))
                        .collect(),
                ),
            );
            entry.insert("path".to_string(), Value::String(cycle.to_string()));
            Value::Object(entry)
        })
        .collect();
    let capabilities: Vec<Value> = registry
        .provided_capabilities()
        .map(|(capability, module)| {
            let resolution = registry.resolve(capability, false);
            let mut entry = Map::new();
            entry.insert(
                "capability".to_string(),
                Value::String(capability.to_string()),
            );
            entry.insert("module".to_string(), Value::String(module.to_string()));
            entry.insert(
                "available".to_string(),
                Value::Bool(resolution.is_satisfied()),
            );
            match resolution.provider() {
                Some(provider) => {
                    entry.insert("generation".to_string(), Value::from(provider.generation));
                }
                None => {
                    entry.insert("generation".to_string(), Value::Null);
                }
            }
            Value::Object(entry)
        })
        .collect();
    let mut body = Map::new();
    body.insert("capabilities".to_string(), Value::Array(capabilities));
    body.insert("cycles".to_string(), Value::Array(cycles));
    Json(Value::Object(body)).into_response()
}

// --------------------------------------------------------------------------- //
// /internal/*
// --------------------------------------------------------------------------- //

/// `GET /internal/config` (`03 §3.4`, the shape `sdk::config::ConfigDocument` reads).
///
/// `{"version": n, "config": {...}}` — the wrapped form C3 supports and pins in
/// `docs/rust-refactor/lanes/C/C3.md` §3.13. The ten persisted keys are sent; a
/// module filters further by its own `config_keys` (`ConfigFilter`).
async fn internal_config(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !internal_authorized(&headers, &state.internal_token) {
        return unauthorized();
    }
    let version = state
        .config_version
        .load(std::sync::atomic::Ordering::SeqCst);
    let config = lock(&state.config);
    let mut body = Map::new();
    body.insert("version".to_string(), Value::from(version));
    body.insert(
        "config".to_string(),
        Value::Object(config.config().to_json()),
    );
    Json(Value::Object(body)).into_response()
}

/// `GET /internal/modules` — the current generation and state of every module.
///
/// Not in `03 §3.4`'s list, which only names the endpoints a *module* calls. The
/// gateway (C5) needs exactly this to build its route table, and `mt-ipc`'s
/// hand-off note says the host owns the event loop that answers it. It is internal
/// (token-gated, never proxied) so adding it does not touch the public contract.
async fn internal_modules(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !internal_authorized(&headers, &state.internal_token) {
        return unauthorized();
    }
    let statuses = state.supervisor.statuses().await;
    let modules: Vec<Value> = statuses
        .iter()
        .map(|status| {
            let mut entry = Map::new();
            entry.insert("id".to_string(), Value::String(status.id.clone()));
            entry.insert("kind".to_string(), Value::String(status.kind.clone()));
            entry.insert(
                "state".to_string(),
                Value::String(status.state.as_str().to_string()),
            );
            entry.insert("generation".to_string(), Value::from(status.generation));
            entry.insert(
                "socket".to_string(),
                Value::String(
                    crate::capabilities::socket_path(
                        state.supervisor.paths().run_root.as_path(),
                        &status.id,
                        status.generation,
                    )
                    .display()
                    .to_string(),
                ),
            );
            Value::Object(entry)
        })
        .collect();
    let mut body = Map::new();
    body.insert("modules".to_string(), Value::Array(modules));
    Json(Value::Object(body)).into_response()
}

/// The `?capability=…` query of `/internal/capabilities/resolve`.
#[derive(Debug, Deserialize)]
struct ResolveQuery {
    capability: String,
    #[serde(default)]
    optional: bool,
}

/// `GET /internal/capabilities/resolve` (`03 §3.4`).
///
/// Answers with the provider's module, generation and socket, so a caller can dial
/// without a second round trip (`02 §3` rule 1).
async fn internal_resolve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ResolveQuery>,
) -> Response {
    if !internal_authorized(&headers, &state.internal_token) {
        return unauthorized();
    }
    let registry = lock(&state.capabilities);
    let resolution = registry.resolve(&query.capability, query.optional);
    let mut body = Map::new();
    body.insert(
        "capability".to_string(),
        Value::String(query.capability.clone()),
    );
    body.insert(
        "available".to_string(),
        Value::Bool(resolution.is_satisfied()),
    );
    match &resolution {
        Resolution::Provided(provider) => {
            body.insert("module".to_string(), Value::String(provider.module.clone()));
            body.insert("generation".to_string(), Value::from(provider.generation));
            body.insert(
                "socket".to_string(),
                Value::String(provider.socket.display().to_string()),
            );
        }
        Resolution::MissingOptional { .. } | Resolution::MissingRequired { .. } => {
            body.insert("module".to_string(), Value::Null);
            body.insert("generation".to_string(), Value::Null);
            body.insert("socket".to_string(), Value::Null);
            body.insert(
                "optional".to_string(),
                Value::Bool(matches!(resolution, Resolution::MissingOptional { .. })),
            );
        }
    }
    Json(Value::Object(body)).into_response()
}

/// `POST /internal/events/publish` (`03 §3.4`, `03 §5`).
///
/// The body is an [`contracts::events::EventEnvelope`]; the host validates it
/// against §5 before storing it, so a publisher cannot write a malformed envelope
/// that every consumer would then have to defend against.
async fn internal_publish(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    // The token is checked **before** the body is read, the way `mt_ipc::Server`
    // does it (`03 §3.2`: the token check is the first thing the router does). Taking
    // `Json<_>` here would let axum answer `422` to an unauthenticated caller, which
    // both leaks that the route exists and inverts the order the contract fixes.
    if !internal_authorized(&headers, &state.internal_token) {
        return unauthorized();
    }
    let envelope: contracts::events::EventEnvelope = match serde_json::from_slice(&body) {
        Ok(envelope) => envelope,
        Err(error) => {
            return detail(
                StatusCode::BAD_REQUEST,
                format!("event envelope is not valid JSON: {error}"),
            )
        }
    };
    if let Err(error) = envelope.validate() {
        return detail(StatusCode::BAD_REQUEST, error.to_string());
    }
    let runtime = lock(&state.runtime);
    match runtime.publish_event(&envelope) {
        Ok(seq) => {
            let mut body = Map::new();
            body.insert("ok".to_string(), Value::Bool(true));
            body.insert("seq".to_string(), Value::from(seq));
            Json(Value::Object(body)).into_response()
        }
        Err(error) => detail(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

/// The `?types=config.changed` / `?after=<seq>` query of the subscription.
#[derive(Debug, Deserialize)]
struct SubscribeQuery {
    /// Comma-separated event types (the `sdk::ConfigWatcher` form).
    #[serde(default)]
    types: String,
    /// Resume after this `seq`; defaults to "from now" so a fresh subscriber is not
    /// replayed the whole backlog.
    #[serde(default)]
    after: Option<i64>,
    /// A consumer id, so the host can record its offset (`03 §5`).
    #[serde(default)]
    consumer: Option<String>,
}

/// `GET /internal/events/subscribe` — the NDJSON long connection of `03 §3.4`.
///
/// Two behaviours C3's `ConfigWatcher` depends on (recorded in
/// `docs/rust-refactor/lanes/C/C3.md` §7):
///
/// * `?types=a,b` filters, and a `types` value that names no known type is a `400`
///   rather than a silently empty stream, because an empty stream is
///   indistinguishable from "nothing happened yet";
/// * the connection does not time out on its own, and every event is one JSON object
///   followed by `\n`.
///
/// # Why it polls `runtime.db` rather than a broadcast channel
///
/// `03 §5` makes the durable log the source of truth ("至少投递一次", "消费者按
/// `(consumer, type)` 记录自己的偏移量"). A broadcast channel would lose events for a
/// consumer that was reconnecting, which is the one case at-least-once exists to
/// cover. Polling also means `?after=` is a genuine resume: a module that restarts
/// re-reads exactly what it missed.
async fn internal_subscribe(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<SubscribeQuery>,
) -> Response {
    if !internal_authorized(&headers, &state.internal_token) {
        return unauthorized();
    }
    let types = match parse_types(&query.types) {
        Ok(types) => types,
        Err(message) => return detail(StatusCode::BAD_REQUEST, message),
    };
    let start_after = match query.after {
        Some(seq) => seq,
        // "From now": one past the head, so a fresh subscriber is not replayed the
        // whole backlog. `?after=0` is the explicit "replay everything" spelling.
        None => {
            let runtime = lock(&state.runtime);
            runtime.latest_seq().unwrap_or(0)
        }
    };
    let consumer = query.consumer.clone();
    let state = Arc::clone(&state);
    let stream = futures_util::stream::unfold(
        (start_after, state, types, consumer, false),
        |(after, state, types, consumer, idle)| async move {
            let _ = idle;
            loop {
                let batch = {
                    let runtime = lock(&state.runtime);
                    runtime.events_since(after, &types, 128).ok()
                };
                let Some(batch) = batch else {
                    // The database went away: end the stream rather than spin.
                    return None;
                };
                if batch.is_empty() {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    continue;
                }
                let mut chunk = String::new();
                let mut next_after = after;
                for stored in batch {
                    let Ok(text) = serde_json::to_string(&stored.envelope) else {
                        continue;
                    };
                    chunk.push_str(&text);
                    chunk.push('\n');
                    next_after = stored.seq;
                    if let Some(consumer) = consumer.as_deref() {
                        let runtime = lock(&state.runtime);
                        let _ = runtime.ack_event(consumer, stored.envelope.kind, stored.seq);
                    }
                }
                // `axum::body::Bytes` is axum's re-export, so no direct `bytes`
                // dependency is needed for one conversion.
                let bytes = axum::body::Bytes::from(chunk);
                return Some((
                    Ok::<_, std::io::Error>(bytes),
                    (next_after, state, types, consumer, false),
                ));
            }
        },
    );
    (
        StatusCode::OK,
        [
            ("content-type", "application/x-ndjson"),
            ("cache-control", "no-store"),
        ],
        axum::body::Body::from_stream(stream),
    )
        .into_response()
}

/// Parses `?types=a,b`; empty means "every type".
fn parse_types(raw: &str) -> Result<Vec<contracts::events::EventType>, String> {
    let mut types = Vec::new();
    for name in raw
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        match contracts::events::EventType::parse(name) {
            Some(kind) => types.push(kind),
            None => return Err(format!("未知的事件类型 `{name}`")),
        }
    }
    Ok(types)
}

/// A ULID-shaped id: 26 Crockford base32 characters, first one `0`-`7`.
///
/// Built from the clock plus a counter rather than a random 80-bit suffix, so two
/// events in the same millisecond still sort correctly — which is what
/// `contracts::events::is_ulid` and the "monotonic within a publisher" comment on
/// `EventEnvelope::id` both assume.
fn ulid() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed) & 0xFFF;
    let mut text = String::with_capacity(26);
    // 48 bits of time + 12 bits of counter, encoded in 10 + 3 characters, plus 13
    // characters of counter-derived uniqueness to fill the 128-bit field.
    for index in (0..10).rev() {
        text.push(ALPHABET[((millis >> (index * 5)) & 0x1f) as usize] as char);
    }
    for index in (0..3).rev() {
        text.push(ALPHABET[((counter >> (index * 5)) & 0x1f) as usize] as char);
    }
    let mut extra = millis ^ (counter << 20);
    for _ in 0..13 {
        text.push(ALPHABET[(extra & 0x1f) as usize] as char);
        extra = extra.rotate_right(5) ^ 0x9e37_79b9_7f4a_7c15;
    }
    text
}

/// `2026-10-21T08:00:00Z` — `03 §5`'s timestamp format, to whole seconds.
fn iso8601_now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    let asctime = crate::logs::format_asctime(seconds, 0);
    // `2026-10-21 08:00:00,000` → `2026-10-21T08:00:00Z`
    let (date, rest) = asctime.split_once(' ').unwrap_or((asctime.as_str(), ""));
    let clock = rest.split(',').next().unwrap_or("");
    format!("{date}T{clock}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_header_levels_follow_the_contract() {
        let mut headers = HeaderMap::new();
        // A public route needs nothing.
        assert!(authorized(&headers, Auth::Public));
        // Everything else fails closed without the header.
        assert!(!authorized(&headers, Auth::App));

        headers.insert(AUTH_HEADER, "app".parse().expect("valid header"));
        assert!(authorized(&headers, Auth::App));
        assert!(authorized(&headers, Auth::Media));

        headers.insert(AUTH_HEADER, "media".parse().expect("valid header"));
        assert!(
            !authorized(&headers, Auth::App),
            "media does not satisfy app"
        );
        assert!(authorized(&headers, Auth::Media));

        headers.insert(AUTH_HEADER, "public".parse().expect("valid header"));
        assert!(!authorized(&headers, Auth::App));

        headers.insert(AUTH_HEADER, "nonsense".parse().expect("valid header"));
        assert!(
            !authorized(&headers, Auth::App),
            "an unknown level is no level"
        );
    }

    #[test]
    fn the_internal_token_is_compared_exactly() {
        let mut headers = HeaderMap::new();
        assert!(!internal_authorized(&headers, "abc"));
        headers.insert(INTERNAL_TOKEN_HEADER, "abd".parse().expect("valid"));
        assert!(!internal_authorized(&headers, "abc"));
        headers.insert(INTERNAL_TOKEN_HEADER, "abc".parse().expect("valid"));
        assert!(internal_authorized(&headers, "abc"));
        // An empty expected token refuses everything, exactly like `mt-ipc`'s rule.
        assert!(!internal_authorized(&headers, ""));
    }

    #[test]
    fn the_event_type_filter_rejects_unknown_names() {
        assert!(parse_types("").expect("empty").is_empty());
        assert_eq!(
            parse_types("config.changed,module.state_changed")
                .expect("two types")
                .len(),
            2
        );
        assert!(parse_types("config.changed,not.a.type").is_err());
    }

    #[test]
    fn ulids_are_well_formed_and_monotone() {
        let first = ulid();
        let second = ulid();
        assert_eq!(first.len(), 26);
        assert!(contracts::events::is_ulid(&first), "{first}");
        assert!(contracts::events::is_ulid(&second), "{second}");
        assert_ne!(first, second);
        // The timestamp prefix means later ids sort later at millisecond granularity.
        assert!(first <= second);
    }

    #[test]
    fn the_timestamp_is_iso8601_zulu() {
        let stamp = iso8601_now();
        assert_eq!(stamp.len(), 20, "{stamp}");
        assert!(stamp.ends_with('Z'));
        assert!(contracts::events::is_iso8601_zulu(&stamp), "{stamp}");
    }
}
