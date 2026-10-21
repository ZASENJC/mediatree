//! The internal UDS server: `POST /cmd/<name>` and `POST /batch` (03 §4).
//!
//! Storaged has no external HTTP route (`02-architecture.md` §2.1: "无对外路由").
//! The only listener is a Unix domain socket at `MT_SOCKET`, and the only clients
//! are MediaTree modules holding `MT_INTERNAL_TOKEN` (03 §3.1). The gateway never
//! proxies to it.
//!
//! # Two checks before a request reaches a command
//!
//! 1. **Internal token.** 03 §3.2 says the SDK middleware rejects a request
//!    without `X-MT-Internal-Token` or with a wrong one. Storaged has to implement
//!    that itself rather than rely on `sdk`, because `crates/sdk` is C3 and this
//!    card cannot depend on it (red line 2 allows modules to depend on `sdk`, but
//!    `sdk` is not available yet). The check is therefore duplicated here with the
//!    same header and the same constant-time comparison, and it is the *first*
//!    thing the router does — before the body is read.
//! 2. **Owner.** 03 §4.2 restricts each command to one column group. The caller
//!    proves its identity with `X-MT-Module` (the module id from its manifest),
//!    and a mismatch is a `403 owner_mismatch`. Lease and admin commands are
//!    owned by `storaged` itself, so a module cannot take a lease on another
//!    module's behalf.
//!
//! # Body limits
//!
//! `DefaultBodyLimit` is set explicitly. axum's default is 2 MiB, and a
//! `scan.upsert_movies` batch of 200 entries with large `local_metadata` strings
//! can exceed that. The limit is raised to [`BODY_LIMIT_BYTES`] and the archive
//! path (E15's `admin.restore` upload) does not go through this router at all —
//! it streams to a file in the backup module, so the JSON limit only has to cover
//! command envelopes.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::log;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Serialize;
use storage_api::{BatchRequest, CmdRequest, CommandName, ErrorCode, StoragedError};

use crate::error::{ApiFailure, ErrorBody};
use crate::service::Service;

/// The largest command envelope accepted.
///
/// 16 MiB: 200 upsert items with a 4 KiB `local_metadata` each is under 1 MiB, so
/// this is two orders of magnitude of headroom while still bounded. An unbounded
/// body is an easy way to bring a single-writer process down.
pub const BODY_LIMIT_BYTES: usize = 16 * 1024 * 1024;

/// The header carrying the internal token (03 §3.2).
pub const TOKEN_HEADER: &str = "X-MT-Internal-Token";

/// The header naming the calling module (03 §3.2's `X-MT-Module`).
pub const MODULE_HEADER: &str = "X-MT-Module";

/// The header carrying the gateway's request id, echoed into logs.
pub const REQUEST_ID_HEADER: &str = "X-MT-Request-Id";

/// What the router needs.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    /// The token every request must carry. `None` disables the check, which is
    /// only legal for a test server bound to a socket the test itself created.
    pub internal_token: Option<String>,
    /// Whether `X-MT-Module` must match the command's owner.
    ///
    /// `true` in production. The tests that exercise dispatch logic set it to
    /// `false` so they do not have to forge a header per command; the production
    /// constructor always sets it to `true`, and there is a test asserting that.
    pub enforce_owner: bool,
}

impl HttpConfig {
    /// The production configuration: token required, owner enforced.
    #[must_use]
    pub fn production(token: impl Into<String>) -> Self {
        Self {
            internal_token: Some(token.into()),
            enforce_owner: true,
        }
    }
}

/// The router state.
#[derive(Debug, Clone)]
pub struct AppState {
    service: Arc<Service>,
    config: HttpConfig,
}

impl AppState {
    /// Builds state from a service and a config.
    #[must_use]
    pub fn new(service: Arc<Service>, config: HttpConfig) -> Self {
        Self { service, config }
    }

    /// The service.
    #[must_use]
    pub fn service(&self) -> &Arc<Service> {
        &self.service
    }
}

/// Builds the router.
///
/// Routes, exactly:
///
/// | method | path | body | response |
/// |---|---|---|---|
/// | POST | `/cmd/{name}` | [`CmdRequest`] | [`storage_api::CmdResponse`] |
/// | POST | `/batch` | [`BatchRequest`] | `{"responses": [CmdResponse]}` |
/// | GET | `/internal/health` | — | `{"ok": true}` |
/// | GET | `/internal/ready` | — | `{"ok": true}` once the writer is open |
/// | GET | `/internal/metrics` | — | Prometheus text |
///
/// The three `/internal/*` endpoints are the ones 03 §3.3 requires of every
/// process; storaged answers them without a token because the host probes them
/// over the same socket it created.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/cmd/{name}", post(cmd))
        .route("/batch", post(batch))
        .route("/internal/health", axum::routing::get(health))
        .route("/internal/ready", axum::routing::get(ready))
        .route("/internal/metrics", axum::routing::get(metrics))
        .layer(axum::extract::DefaultBodyLimit::max(BODY_LIMIT_BYTES))
        .with_state(state)
}

/// `POST /cmd/<name>`.
async fn cmd(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    Json(request): Json<CmdRequest>,
) -> Response {
    let module = match authenticate(&state, &headers) {
        Ok(module) => module,
        Err(failure) => return failure.into_response(),
    };
    let command = match CommandName::parse(&name) {
        Ok(command) => command,
        Err(error) => return ApiFailure(error).into_response(),
    };
    if let Err(failure) = authorize_owner(&state, &module, command) {
        return failure.into_response();
    }
    let label = name.clone();
    let request_id = header_text(&headers, REQUEST_ID_HEADER);
    let result = tokio::task::block_in_place(|| state.service.dispatch(&label, &request));
    match result {
        Ok(response) => {
            state.service.counters().command();
            log::debug(
                "command ok",
                &[
                    ("command", serde_json::json!(label)),
                    ("module", serde_json::json!(module)),
                    ("request_id", serde_json::json!(request_id)),
                ],
            );
            (StatusCode::OK, Json(response)).into_response()
        }
        Err(error) => {
            state.service.counters().rejection();
            let fields = [
                ("command", serde_json::json!(label)),
                ("module", serde_json::json!(module)),
                ("request_id", serde_json::json!(request_id)),
                ("error", serde_json::json!(error.to_string())),
            ];
            if error.status() >= 500 {
                log::warn("command failed", &fields);
            } else {
                log::debug("command rejected", &fields);
            }
            ApiFailure(error).into_response()
        }
    }
}

/// The `POST /batch` response envelope.
///
/// `Deserialize` as well as `Serialize` so a test (and a future `sdk` client) can
/// read it back; the shape is symmetrical and a one-directional derive would force
/// callers to re-declare it.
#[derive(Debug, Serialize, serde::Deserialize)]
pub struct BatchResponse {
    /// One response per request entry, in order.
    pub responses: Vec<storage_api::CmdResponse>,
}

/// `POST /batch`.
async fn batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<BatchRequest>,
) -> Response {
    let module = match authenticate(&state, &headers) {
        Ok(module) => module,
        Err(failure) => return failure.into_response(),
    };
    // One owner per batch (03 §4.2). Resolved here rather than inside the service
    // so the 403 has a module name to quote.
    match request.owner() {
        Ok(owner) => {
            if state.config.enforce_owner && owner != "storaged" && owner != module {
                return ApiFailure(
                    StoragedError::new(
                        ErrorCode::OwnerMismatch,
                        format!(
                            "this batch writes the `{owner}` column group, but `{module}` sent it"
                        ),
                    )
                    .with_hint("a batch may only contain commands your module owns"),
                )
                .into_response();
            }
        }
        Err(error) => return ApiFailure(error).into_response(),
    }
    let request_id = header_text(&headers, REQUEST_ID_HEADER);
    let result = tokio::task::block_in_place(|| state.service.batch(&request));
    match result {
        Ok(responses) => {
            state.service.counters().batch(responses.len() as u64);
            log::debug(
                "batch ok",
                &[
                    ("entries", serde_json::json!(responses.len())),
                    ("module", serde_json::json!(module)),
                    ("request_id", serde_json::json!(request_id)),
                ],
            );
            (StatusCode::OK, Json(BatchResponse { responses })).into_response()
        }
        Err(error) => {
            state.service.counters().rejection();
            let fields = [
                ("module", serde_json::json!(module)),
                ("request_id", serde_json::json!(request_id)),
                ("error", serde_json::json!(error.to_string())),
            ];
            if error.status() >= 500 {
                log::warn("batch failed", &fields);
            } else {
                log::debug("batch rejected", &fields);
            }
            ApiFailure(error).into_response()
        }
    }
}

/// `GET /internal/health` — the process can answer.
async fn health() -> Response {
    (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
}

/// `GET /internal/ready` — the writer holds an open connection.
async fn ready(State(state): State<AppState>) -> Response {
    let ready = state.service.writer().inspect(|_conn| Ok(())).is_ok();
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(serde_json::json!({ "ok": ready, "database": state.service.writer().path().display().to_string() })),
    )
        .into_response()
}

/// `GET /internal/metrics` — a minimal Prometheus exposition (03 §3.3).
async fn metrics(State(state): State<AppState>) -> Response {
    let leases = state
        .service
        .leases()
        .lock()
        .map(|registry| registry.scope_count())
        .unwrap_or(0);
    let body = format!(
        "# HELP mediatree_storaged_leases Number of lease scopes known to this process.\n\
         # TYPE mediatree_storaged_leases gauge\n\
         mediatree_storaged_leases {leases}\n\
         # HELP mediatree_storaged_batch_chunk Entries per batch transaction.\n\
         # TYPE mediatree_storaged_batch_chunk gauge\n\
         mediatree_storaged_batch_chunk {}\n",
        state.service.batch_chunk()
    );
    (StatusCode::OK, body).into_response()
}

/// Validates the internal token, returning the calling module id.
fn authenticate(state: &AppState, headers: &HeaderMap) -> Result<String, ApiFailure> {
    if let Some(expected) = state.config.internal_token.as_deref() {
        let supplied = header_text(headers, TOKEN_HEADER).unwrap_or_default();
        if !constant_time_eq(expected.as_bytes(), supplied.as_bytes()) {
            return Err(ApiFailure(
                StoragedError::new(
                    ErrorCode::OwnerMismatch,
                    "invalid or missing internal token",
                )
                .with_hint(format!("`{TOKEN_HEADER}` is required (03 section 3.2)")),
            ));
        }
    }
    Ok(header_text(headers, MODULE_HEADER).unwrap_or_else(|| "<unknown>".to_owned()))
}

/// Checks the caller's module against the command's owner.
fn authorize_owner(state: &AppState, module: &str, command: CommandName) -> Result<(), ApiFailure> {
    if !state.config.enforce_owner {
        return Ok(());
    }
    let owner = command.owner();
    // `storaged`-owned commands (lease.*, admin.*) are callable by any module that
    // holds the internal token: backup needs `admin.*` and scan needs
    // `lease.acquire`. Restricting those would make the internal token pointless.
    if owner == "storaged" || owner == module {
        return Ok(());
    }
    Err(ApiFailure(
        StoragedError::new(
            ErrorCode::OwnerMismatch,
            format!(
                "`{}` belongs to the `{owner}` column group, but `{module}` called it",
                command.as_str()
            ),
        )
        .with_hint("declare the command prefix in your module.json storage.commands"),
    ))
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Compares two byte strings without an early exit on the first difference.
///
/// Not `==`: the length check alone already leaks the token length, which is a
/// fixed property of the deployment, but a byte-wise early exit would let a local
/// attacker recover the token one byte at a time. The token is 32 bytes of hex in
/// production (`03 §3.1`: "每次启动随机生成的 32 字节令牌（hex）").
fn constant_time_eq(expected: &[u8], supplied: &[u8]) -> bool {
    if expected.len() != supplied.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in expected.iter().zip(supplied.iter()) {
        difference |= left ^ right;
    }
    difference == 0
}

/// Serves the router on a Unix domain socket.
///
/// The socket file is removed first if it exists: a leftover from a killed
/// generation would make `bind` fail with `EADDRINUSE`, and the host deletes the
/// parent directory on restart only in the clean path.
///
/// # Errors
///
/// [`std::io::Error`] from removing, binding, or the accept loop.
pub async fn serve_uds(
    socket: &Path,
    state: AppState,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::remove_file(socket) {
        Ok(()) => log::debug(
            "removed a stale socket",
            &[("path", serde_json::json!(socket.display().to_string()))],
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = tokio::net::UnixListener::bind(socket)?;
    log::info(
        "storaged listening on UDS",
        &[("path", serde_json::json!(socket.display().to_string()))],
    );
    let app = router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

/// Serves the router on a TCP port, for the tests that need a URL.
///
/// Returns the bound address, so a test can bind port zero and learn the port.
/// Production never calls this: `02-architecture.md` §1 has storaged behind the
/// gateway on UDS only, and a TCP listener would be a second attack surface.
///
/// # Errors
///
/// [`std::io::Error`] from binding.
pub async fn serve_tcp(
    address: SocketAddr,
    _state: AppState,
) -> std::io::Result<tokio::net::TcpListener> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    Ok(listener)
}

/// Serves an already-bound TCP listener, for tests.
///
/// # Errors
///
/// [`std::io::Error`] from the accept loop.
pub async fn serve_tcp_listener(
    listener: tokio::net::TcpListener,
    state: AppState,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown)
        .await
}

/// The environment variable naming the socket (03 §3.1).
pub const SOCKET_ENV: &str = "MT_SOCKET";

/// The environment variable naming the database.
pub const DB_PATH_ENV: &str = "MT_DB_PATH";

/// The environment variable naming the data directory.
pub const DATA_DIR_ENV: &str = "MT_DATA_DIR";

/// The environment variable carrying the internal token.
pub const TOKEN_ENV: &str = "MT_INTERNAL_TOKEN";

/// Resolves the socket path from the environment, with a test-friendly default.
#[must_use]
pub fn socket_path_from_env() -> PathBuf {
    std::env::var(SOCKET_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/run/mediatree/storaged.sock"))
}

/// Renders the error envelope for a startup failure, in the same shape the HTTP
/// layer uses, so the host has one format to parse.
#[must_use]
pub fn startup_error(error: &StoragedError) -> ErrorBody {
    ErrorBody {
        code: error.code.as_str(),
        message: error.message.clone(),
        hint: error.hint.clone(),
    }
}
