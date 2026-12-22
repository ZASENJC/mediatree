//! The host's public routes, reached through the gateway.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use contracts::routes::Auth;
use serde_json::{json, Value};

use super::{lock, ApiError, AppState, Forwarded};
use crate::lifecycle::ModuleState;
use crate::supervisor::{Command, SupervisorError};

type Answer = Result<Response, ApiError>;

pub(super) async fn get_version(State(state): State<Arc<AppState>>, _from: Forwarded) -> Response {
    Json(Value::Object(state.version.response())).into_response()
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

impl From<SupervisorError> for ApiError {
    fn from(error: SupervisorError) -> Self {
        let (status, code) = match &error {
            SupervisorError::Unknown(_) => (StatusCode::NOT_FOUND, "module_not_found"),
            SupervisorError::Disabled(_) => (StatusCode::CONFLICT, "module_disabled"),
            SupervisorError::Core(_) => (StatusCode::CONFLICT, "core_service"),
            SupervisorError::Start { .. } => {
                (StatusCode::INTERNAL_SERVER_ERROR, "module_start_failed")
            }
            SupervisorError::Stopping => (StatusCode::SERVICE_UNAVAILABLE, "stopping"),
        };
        Self::new(status, code, error.to_string())
    }
}

async fn module_command(state: &AppState, from: Forwarded, id: &str, command: Command) -> Answer {
    from.require(Auth::App)?;
    let supervisor = state.supervisor.clone();
    let generation = match (&command, supervisor.generation_of(id).await) {
        // The answer travels through the very process that is about to stop.
        (Command::Restart { .. }, Some(generation)) if id == "gateway" => {
            tokio::spawn(async move { supervisor.apply_command(command).await });
            generation + 1
        }
        _ => supervisor.apply_command(command).await?,
    };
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
