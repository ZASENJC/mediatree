//! `/internal/*`: configuration, capabilities and the module list.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{lock, ApiError, AppState, Caller};
use crate::supervisor::ModuleStatus;

pub(super) async fn health() -> Json<Value> {
    Json(json!({ "ok": true }))
}

pub(super) async fn config(
    State(state): State<Arc<AppState>>,
    caller: Caller,
) -> Result<Response, ApiError> {
    let Some(manifest) = state.supervisor.manifest(&caller.module).await else {
        return Err(ApiError::unauthorized());
    };
    let version = state
        .config_version
        .load(std::sync::atomic::Ordering::SeqCst);
    let mut settings = lock(&state.config).config().to_json();
    settings.retain(|key, _| manifest.may_read_config(key));
    Ok(Json(json!({ "version": version, "config": settings })).into_response())
}

pub(super) async fn modules(State(state): State<Arc<AppState>>, _caller: Caller) -> Json<Value> {
    let modules: Vec<Value> = state
        .supervisor
        .statuses()
        .await
        .iter()
        .map(|status| describe(&state, status))
        .collect();
    Json(json!({ "modules": modules }))
}

fn describe(state: &AppState, status: &ModuleStatus) -> Value {
    json!({
        "id": status.id,
        "kind": status.kind,
        "state": status.state.as_str(),
        "generation": status.generation,
        "socket": state.supervisor.socket_of(&status.id, status.generation),
    })
}

#[derive(Debug, Deserialize)]
pub(super) struct ResolveQuery {
    capability: String,
}

/// Answers where a capability lives, and with which token to call it.
///
/// Core services verify the caller's own identity instead, so they get no token here.
pub(super) async fn resolve(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Query(query): Query<ResolveQuery>,
) -> Result<Json<Value>, ApiError> {
    let registry = lock(&state.capabilities);
    if !registry.declares(&caller.module, &query.capability) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "capability_not_declared",
            format!(
                "模块 {} 的清单没有声明依赖 {}",
                caller.module, query.capability
            ),
        ));
    }
    let resolution = registry.resolve(&query.capability, true);
    let provider = resolution.provider();
    let token = provider
        .filter(|provider| !matches!(provider.module.as_str(), "host" | "storaged"))
        .map(|provider| {
            state
                .supervisor
                .root_key()
                .token(&provider.module, provider.generation)
        });
    Ok(Json(json!({
        "capability": query.capability,
        "available": provider.is_some(),
        "module": provider.map(|provider| &provider.module),
        "generation": provider.map(|provider| provider.generation),
        "socket": provider.map(|provider| &provider.socket),
        "token": token,
    })))
}
