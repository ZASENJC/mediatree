//! `/internal/*`: configuration, capabilities and the module list.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{lock, ApiError, AppState, Caller};
use crate::supervisor::ModuleStatus;

pub(super) async fn health() -> Json<Value> {
    Json(json!({ "ok": true }))
}

/// Ends everything and lets the launcher choose the version to start. Asking again while
/// that goes on changes nothing.
pub(super) async fn restart(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    // Read because leaving it unread would reset the connection before the answer arrives.
    _body: axum::body::Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    caller.only(&["updater"])?;
    state.restart.notify_one();
    Ok((StatusCode::ACCEPTED, Json(json!({ "ok": true }))))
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
        "socket": state.supervisor.paths().socket_of(&status.id, status.generation),
    })
}

/// The longest a routes request may be held open.
const MAX_WAIT_MS: u64 = 25_000;

#[derive(Debug, Deserialize)]
pub(super) struct RoutesQuery {
    #[serde(default)]
    after: u64,
    #[serde(default)]
    wait_ms: u64,
}

/// The gateway's routing table, held back until it differs from revision `after`.
pub(super) async fn routes(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Query(query): Query<RoutesQuery>,
) -> Result<Json<Value>, ApiError> {
    caller.only(&["gateway"])?;
    let mut revisions = state.supervisor.watch_revision();
    let wait = Duration::from_millis(query.wait_ms.min(MAX_WAIT_MS));
    let _ = tokio::time::timeout(wait, revisions.wait_for(|now| *now != query.after)).await;
    // Read before the content: a change in between is then reported again, not missed.
    let revision = *revisions.borrow();
    let modules: Vec<Value> = state
        .supervisor
        .statuses()
        .await
        .iter()
        .map(|status| {
            let mut module = describe(&state, status);
            module["routes"] = json!(status.routes);
            module
        })
        .collect();
    Ok(Json(json!({ "revision": revision, "modules": modules })))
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
    let provider = registry.resolve(&query.capability);
    let provider = provider.as_ref();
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
