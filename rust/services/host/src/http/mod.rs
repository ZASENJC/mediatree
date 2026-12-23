//! The host's HTTP surface on its Unix socket: the public routes the gateway forwards
//! and the `/internal/*` API of CCR-009.

use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use contracts::routes::Auth;
use serde_json::json;

use crate::capabilities::Registry;
use crate::config::ConfigFile;
use crate::events::EventLog;
use crate::identity::{parse_identity, HOST_GENERATION};
use crate::plugins::Plugins;
use crate::runtime_db::RuntimeDb;
use crate::supervisor::Supervisor;
use crate::tasks::Tasks;
use crate::trial;
use crate::version::VersionState;

mod events;
mod internal;
mod plugins;
mod public;
mod settings;
mod tasks;

/// The caller's token.
pub const INTERNAL_TOKEN_HEADER: &str = "x-mt-internal-token";
/// The caller's identity, `<module>@<generation>`.
pub const MODULE_HEADER: &str = "x-mt-module";
/// The authentication level the gateway established for a public request.
pub const AUTH_HEADER: &str = "x-mt-auth";

/// Everything the handlers share.
#[derive(Debug)]
pub struct AppState {
    /// `config.json` and the effective settings.
    pub config: std::sync::Mutex<ConfigFile>,
    /// The version fields, resolved once at start-up.
    pub version: VersionState,
    /// Which module provides what.
    pub capabilities: Arc<std::sync::Mutex<Registry>>,
    /// `runtime.db`. Never held across an `.await`.
    pub runtime: Arc<std::sync::Mutex<RuntimeDb>>,
    /// Long-running work.
    pub tasks: Tasks,
    /// The event log.
    pub events: EventLog,
    /// The running modules.
    pub supervisor: Supervisor,
    /// The scraper plugins.
    pub plugins: Plugins,
    /// Whether this installation had an administrator or a library when the host started.
    pub had_admin: bool,
    /// Notified when the updater wants the application started again.
    pub restart: tokio::sync::Notify,
}

/// Builds the router.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/api/config",
            get(settings::get_public).post(settings::post_public),
        )
        .route("/api/version", get(public::get_version))
        .route("/api/modules", get(public::list_modules))
        .route("/api/modules/{id}/enable", post(public::enable_module))
        .route("/api/modules/{id}/disable", post(public::disable_module))
        .route("/api/modules/{id}/restart", post(public::restart_module))
        .route("/api/capabilities", get(public::list_capabilities))
        .route("/api/tasks", get(tasks::list_public))
        .route("/api/tasks/{id}", get(tasks::get_public))
        .route("/api/tasks/{id}/cancel", post(tasks::cancel_public))
        .route("/internal/tasks", get(tasks::list).post(tasks::create))
        .route("/internal/tasks/{id}", get(tasks::get).patch(tasks::patch))
        .route("/internal/tasks/{id}/cancel", post(tasks::cancel))
        .route("/internal/health", get(internal::health))
        .route("/internal/config", get(settings::get_internal))
        .route(
            "/internal/config/credentials",
            post(settings::post_credentials),
        )
        .route(
            "/internal/config/tmdb-token",
            post(settings::post_tmdb_token),
        )
        .route("/internal/capabilities/resolve", get(internal::resolve))
        .route("/internal/restart", post(internal::restart))
        .route("/internal/modules", get(internal::modules))
        .route("/internal/routes", get(internal::routes))
        .route("/internal/plugins", get(plugins::list))
        .route("/internal/plugins/{name}/install", post(plugins::install))
        .route("/internal/plugins/{name}/enable", post(plugins::enable))
        .route("/internal/plugins/{name}/disable", post(plugins::disable))
        .route("/internal/plugins/{name}/refresh", post(plugins::refresh))
        .route("/internal/events/publish", post(events::publish))
        .route("/internal/events/subscribe", get(events::subscribe))
        .route("/internal/events/commit", post(events::commit))
        .route("/api/events", get(events::public))
        .with_state(state)
}

/// `/internal/ready`, for `mt-host ready`, which has no identity: only this user can open
/// the socket.
pub(crate) fn ready(supervisor: Supervisor, parts: trial::Parts) -> Router {
    let answer = async move || {
        let readiness = trial::readiness(&supervisor, &parts).await;
        let status = if readiness.restoring || !readiness.missing.is_empty() {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::OK
        };
        (status, Json(readiness))
    };
    Router::new().route("/internal/ready", get(answer))
}

/// Runs work that waits for the disk without holding up the async threads.
async fn blocking<T, F>(state: &Arc<AppState>, work: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&AppState) -> Result<T, ApiError> + Send + 'static,
{
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || work(&state))
        .await
        .map_err(ApiError::internal)?
}

/// Parses a body that may hold a secret: the error never quotes it.
fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|_| ApiError::bad_request("请求体字段缺失或类型不对"))
}

/// An error answer: `{"detail": "...", "code": "..."}`.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    detail: String,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
        }
    }

    fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", "Unauthorized")
    }

    fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", detail)
    }

    fn internal(detail: impl std::fmt::Display) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            detail.to_string(),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = json!({ "detail": self.detail, "code": self.code });
        (self.status, Json(body)).into_response()
    }
}

/// A child process whose identity and generation were verified (CCR-009 §1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// Module id.
    pub module: String,
    /// Its current generation.
    pub generation: u64,
}

impl Caller {
    /// Refuses everyone except `allowed`.
    fn only(&self, allowed: &[&str]) -> Result<(), ApiError> {
        if allowed.contains(&self.module.as_str()) {
            return Ok(());
        }
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "caller_not_allowed",
            format!("模块 {} 无权调用这个接口", self.module),
        ))
    }

    /// The `source` this caller's events must carry.
    fn source(&self) -> String {
        format!("{}@{}", self.module, self.generation)
    }
}

impl FromRequestParts<Arc<AppState>> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let (module, generation) = header(&parts.headers, MODULE_HEADER)
            .and_then(parse_identity)
            .ok_or_else(ApiError::unauthorized)?;
        let token = header(&parts.headers, INTERNAL_TOKEN_HEADER).unwrap_or_default();
        if !state
            .supervisor
            .root_key()
            .verify(module, generation, token)
        {
            return Err(ApiError::unauthorized());
        }
        if state.supervisor.generation_of(module).await != Some(generation) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "stale_generation",
                format!("{module}@{generation} 已不是当前代次"),
            ));
        }
        Ok(Self {
            module: module.to_string(),
            generation,
        })
    }
}

/// A request forwarded by the gateway, with the level it authenticated.
///
/// The gateway may present its own identity, or a token it signed for the host the way
/// it does for every other module.
#[derive(Debug, Clone, Copy)]
pub struct Forwarded {
    level: Auth,
}

impl Forwarded {
    fn require(self, required: Auth) -> Result<(), ApiError> {
        if self.level.satisfies(required) {
            Ok(())
        } else {
            Err(ApiError::unauthorized())
        }
    }
}

impl FromRequestParts<Arc<AppState>> for Forwarded {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        if parts.headers.contains_key(MODULE_HEADER) {
            Caller::from_request_parts(parts, state)
                .await?
                .only(&["gateway"])?;
        } else {
            let token = header(&parts.headers, INTERNAL_TOKEN_HEADER).unwrap_or_default();
            if !state
                .supervisor
                .root_key()
                .verify("host", HOST_GENERATION, token)
            {
                return Err(ApiError::unauthorized());
            }
        }
        let level = header(&parts.headers, AUTH_HEADER)
            .and_then(Auth::parse)
            .unwrap_or(Auth::Public);
        Ok(Self { level })
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// Locks without panicking on poison: one crashed task must not take the host down.
pub(crate) fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
