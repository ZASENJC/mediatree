//! The host's public routes, reached through the gateway.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use contracts::events::{EventEnvelope, EventType};
use contracts::routes::Auth;
use serde_json::{json, Map, Value};

use super::{lock, ApiError, AppState, Forwarded};
use crate::config::apply_config_patch;
use crate::ids::{now_iso, ulid};
use crate::lifecycle::ModuleState;
use crate::supervisor::Command;

type Answer = Result<Response, ApiError>;

pub(super) async fn get_config(State(state): State<Arc<AppState>>, from: Forwarded) -> Answer {
    from.require(Auth::App)?;
    let config = lock(&state.config);
    let body = crate::config::get_config_response(config.config(), &state.media_root);
    Ok(Json(Value::Object(body)).into_response())
}

pub(super) async fn get_version(State(state): State<Arc<AppState>>, _from: Forwarded) -> Response {
    Json(Value::Object(state.version.response())).into_response()
}

pub(super) async fn post_config(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
    Json(body): Json<Value>,
) -> Answer {
    from.require(Auth::App)?;
    let patch = {
        let mut config = lock(&state.config);
        let patch = apply_config_patch(config.config_mut(), &body)
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        config.save().map_err(ApiError::internal)?;
        patch
    };
    if !patch.is_empty() {
        let version = state
            .config_version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        publish_config_changed(&state, version);
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

fn publish_config_changed(state: &AppState, version: u64) {
    let mut data = Map::new();
    data.insert("version".to_string(), Value::from(version));
    let event = EventEnvelope::new(
        ulid(),
        EventType::ConfigChanged,
        "host@1",
        now_iso(),
        String::new(),
        data,
    );
    let _ = lock(&state.runtime).publish_event(&event);
}

pub(super) async fn list_modules(State(state): State<Arc<AppState>>, from: Forwarded) -> Answer {
    from.require(Auth::App)?;
    let modules: Vec<Value> = state
        .supervisor
        .statuses()
        .await
        .iter()
        .map(|status| {
            json!({
                "id": status.id,
                "kind": status.kind,
                "version": status.version,
                "generation": status.generation,
                "state": status.state.as_str(),
                "healthy": status.state == ModuleState::Ready,
                "needs_operator": status.needs_operator,
                "last_error": status.last_error,
            })
        })
        .collect();
    Ok(Json(json!({ "modules": modules })).into_response())
}

pub(super) async fn enable_module(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
    Path(id): Path<String>,
) -> Answer {
    module_command(&state, from, &id, Command::Enable { module: id.clone() }).await
}

pub(super) async fn disable_module(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
    Path(id): Path<String>,
) -> Answer {
    module_command(&state, from, &id, Command::Disable { module: id.clone() }).await
}

pub(super) async fn restart_module(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
    Path(id): Path<String>,
) -> Answer {
    module_command(&state, from, &id, Command::Restart { module: id.clone() }).await
}

async fn module_command(state: &AppState, from: Forwarded, id: &str, command: Command) -> Answer {
    from.require(Auth::App)?;
    let Some(status) = state.supervisor.status(id).await else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "module_not_found",
            format!("没有名为 {id} 的模块"),
        ));
    };
    if matches!(command, Command::Disable { .. }) && status.kind == "core-service" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "core_service",
            format!("{id} 是内置核心服务，不能停用"),
        ));
    }
    let generation = state
        .supervisor
        .apply_command(command)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "ok": true, "id": id, "generation": generation })).into_response())
}

pub(super) async fn list_capabilities(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
) -> Answer {
    from.require(Auth::App)?;
    let registry = lock(&state.capabilities);
    let cycles: Vec<Value> = registry
        .detect_cycles()
        .iter()
        .map(|cycle| {
            json!({
                "modules": cycle.modules,
                "capabilities": cycle.capabilities,
                "path": cycle.to_string(),
            })
        })
        .collect();
    let capabilities: Vec<Value> = registry
        .provided_capabilities()
        .map(|(capability, module)| {
            let resolution = registry.resolve(capability, false);
            let provider = resolution.provider();
            json!({
                "capability": capability,
                "module": module,
                "available": provider.is_some(),
                "generation": provider.map(|provider| provider.generation),
            })
        })
        .collect();
    Ok(Json(json!({ "capabilities": capabilities, "cycles": cycles })).into_response())
}
