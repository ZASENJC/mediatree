//! The internal server: `POST /cmd/<name>` and `POST /batch` on a Unix socket.

use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Extension, Path as UrlPath, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use storage_api::{BatchRequest, CmdRequest, CmdResponse, ErrorCode, StoragedError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::auth::{Caller, RootKey};
use crate::error::ApiFailure;
use crate::log;
use crate::service::Service;

/// Largest request body.
pub const BODY_LIMIT_BYTES: usize = 16 * 1024 * 1024;
/// Requests admitted at once. They run one after another anyway, so more would only hold
/// memory and threads.
pub const MAX_WAITING_REQUESTS: usize = 32;
/// The caller's token.
pub const TOKEN_HEADER: &str = "X-MT-Internal-Token";
/// The caller, as `module@generation`.
pub const MODULE_HEADER: &str = "X-MT-Module";
/// The request id to repeat in log lines.
pub const REQUEST_ID_HEADER: &str = "X-MT-Request-Id";

/// Shared handler state.
#[derive(Debug, Clone)]
pub struct AppState {
    service: Arc<Service>,
    root: Arc<RootKey>,
    admission: Arc<Semaphore>,
}

impl AppState {
    /// Builds the state; every command needs a token signed with `root`.
    #[must_use]
    pub fn new(service: Arc<Service>, root: RootKey) -> Self {
        Self {
            service,
            root: Arc::new(root),
            admission: Arc::new(Semaphore::new(MAX_WAITING_REQUESTS)),
        }
    }
}

/// `POST /batch` response body.
#[derive(Debug, Serialize, Deserialize)]
pub struct BatchResponse {
    /// One response per entry, in order.
    pub responses: Vec<CmdResponse>,
}

/// Builds the router.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/cmd/{name}", post(cmd))
        .route("/batch", post(batch))
        .layer(DefaultBodyLimit::max(BODY_LIMIT_BYTES))
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), admit))
        .route("/internal/health", get(health))
        .route("/internal/ready", get(ready))
        .route("/internal/metrics", get(metrics))
        .with_state(state)
}

/// A request that may run.
#[derive(Debug, Clone)]
struct Admitted {
    caller: Caller,
    /// Kept by the command itself, which goes on when the caller hangs up.
    place: Arc<OwnedSemaphorePermit>,
}

/// Checks identity and load before any of the body is read.
async fn admit(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let identity = header_text(request.headers(), MODULE_HEADER);
    let token = header_text(request.headers(), TOKEN_HEADER);
    let caller = match state.root.verify(identity, token) {
        Ok(caller) => caller,
        Err(error) => return refuse(&state, error),
    };
    let Ok(permit) = state.admission.clone().try_acquire_owned() else {
        let error = StoragedError::new(ErrorCode::Busy, "too many requests are waiting")
            .with_hint("retry shortly");
        return refuse(&state, error);
    };
    request.extensions_mut().insert(Admitted {
        caller,
        place: Arc::new(permit),
    });
    next.run(request).await
}

fn refuse(state: &AppState, error: StoragedError) -> Response {
    state.service.counters().rejection();
    ApiFailure(error).into_response()
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

fn parse_body<T: DeserializeOwned>(
    body: Result<Bytes, BytesRejection>,
) -> Result<T, StoragedError> {
    let body = body.map_err(|rejection| {
        let code = match rejection.status() {
            StatusCode::PAYLOAD_TOO_LARGE => ErrorCode::PayloadTooLarge,
            _ => ErrorCode::InvalidArguments,
        };
        StoragedError::new(code, rejection.body_text())
    })?;
    serde_json::from_slice(&body).map_err(|error| {
        StoragedError::new(
            ErrorCode::InvalidArguments,
            format!("invalid request body: {error}"),
        )
    })
}

async fn cmd(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Extension(Admitted { caller, place }): Extension<Admitted>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let request: CmdRequest = match parse_body(body) {
        Ok(request) => request,
        Err(error) => return refuse(&state, error),
    };
    let label = name.clone();
    let from = caller.clone();
    let result = blocking(&state, place, move |service| {
        let response = service.dispatch_as(Some(&caller), &name, &request)?;
        service.counters().command();
        Ok(response)
    })
    .await;
    finish(&state, &headers, &from, &label, result)
}

async fn batch(
    State(state): State<AppState>,
    Extension(Admitted { caller, place }): Extension<Admitted>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let request: BatchRequest = match parse_body(body) {
        Ok(request) => request,
        Err(error) => return refuse(&state, error),
    };
    let from = caller.clone();
    let result = blocking(&state, place, move |service| {
        let responses = service.batch_as(Some(&caller), &request)?;
        service.counters().batch(responses.len() as u64);
        Ok(BatchResponse { responses })
    })
    .await;
    finish(&state, &headers, &from, "batch", result)
}

/// Runs a command off the async threads. It finishes even when the client disconnects,
/// so a transaction is never abandoned halfway.
async fn blocking<T: Send + 'static>(
    state: &AppState,
    place: Arc<OwnedSemaphorePermit>,
    body: impl FnOnce(&Service) -> Result<T, StoragedError> + Send + 'static,
) -> Result<T, StoragedError> {
    let service = state.service.clone();
    tokio::task::spawn_blocking(move || {
        let _place = place;
        body(&service)
    })
    .await
    .unwrap_or_else(|_| {
        Err(StoragedError::io(
            "the command stopped unexpectedly and was rolled back",
        ))
    })
}

fn finish<T: Serialize>(
    state: &AppState,
    headers: &HeaderMap,
    caller: &Caller,
    command: &str,
    result: Result<T, StoragedError>,
) -> Response {
    let mut fields = vec![
        ("command", json!(command)),
        ("caller", json!(caller.to_string())),
        ("request_id", json!(header_text(headers, REQUEST_ID_HEADER))),
    ];
    match result {
        Ok(value) => {
            log::debug("command ok", &fields);
            Json(value).into_response()
        }
        Err(error) => {
            fields.push(("code", json!(error.code)));
            fields.push(("error", json!(error.message)));
            if error.status() >= 500 {
                log::warn("command failed", &fields);
            } else {
                log::debug("command rejected", &fields);
            }
            refuse(state, error)
        }
    }
}

async fn health() -> Response {
    Json(json!({ "ok": true })).into_response()
}

async fn ready(State(state): State<AppState>) -> Response {
    // A damaged database still counts as ready: the restore that replaces it runs here.
    let writer = state.service.writer();
    let ready = !writer.needs_restart();
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let body = json!({ "ok": ready, "damaged": writer.is_damaged() });
    (status, Json(body)).into_response()
}

async fn metrics(State(state): State<AppState>) -> Response {
    let (commands, rejections, batches, entries) = state.service.counters().snapshot();
    let mut body = String::new();
    for (name, kind, value) in [
        ("commands_total", "counter", commands),
        ("rejections_total", "counter", rejections),
        ("batches_total", "counter", batches),
        ("batch_entries_total", "counter", entries),
    ] {
        body.push_str(&format!(
            "# TYPE mediatree_storaged_{name} {kind}\nmediatree_storaged_{name} {value}\n"
        ));
    }
    body.into_response()
}

/// Serves on `socket` until `shutdown` resolves and the running requests are answered.
///
/// # Errors
///
/// [`std::io::ErrorKind::AddrInUse`] when another process answers on `socket`, or any
/// failure to bind.
pub async fn serve_uds(
    socket: &Path,
    state: AppState,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent)?;
    }
    remove_abandoned_socket(socket)?;
    let listener = tokio::net::UnixListener::bind(socket)?;
    log::info("storaged is listening", &[("socket", json!(socket))]);
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown)
        .await
}

/// Only a socket nobody listens on may be replaced.
fn remove_abandoned_socket(socket: &Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    use std::os::unix::fs::FileTypeExt;
    let kind = match std::fs::symlink_metadata(socket) {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !kind.is_socket() {
        return Err(Error::new(
            ErrorKind::AlreadyExists,
            format!("{} exists and is not a socket", socket.display()),
        ));
    }
    match std::os::unix::net::UnixStream::connect(socket) {
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => std::fs::remove_file(socket),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(Error::new(
            ErrorKind::AddrInUse,
            format!("another process is serving {}", socket.display()),
        )),
    }
}
