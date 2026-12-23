//! `/internal/plugins`: the metadata module's control over scraper plugins.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{parse, ApiError, AppState, Caller};
use crate::plugins::{PluginError, PluginStatus};

/// The optional body of a command.
#[derive(Debug, Default, Deserialize)]
struct Request {
    version: Option<String>,
}

impl Request {
    fn read(body: &Bytes) -> Result<Self, ApiError> {
        if body.is_empty() {
            Ok(Self::default())
        } else {
            parse(body)
        }
    }
}

impl From<PluginError> for ApiError {
    fn from(error: PluginError) -> Self {
        let (status, code) = match &error {
            PluginError::NotFound(_) => (StatusCode::NOT_FOUND, "plugin_not_found"),
            PluginError::Invalid(_) => (StatusCode::UNPROCESSABLE_ENTITY, "plugin_invalid"),
            PluginError::Failed(_) => (StatusCode::INTERNAL_SERVER_ERROR, "plugin_failed"),
        };
        Self::new(status, code, error.text())
    }
}

pub(super) async fn list(
    State(state): State<Arc<AppState>>,
    caller: Caller,
) -> Result<Json<Value>, ApiError> {
    caller.only(&["metadata"])?;
    Ok(Json(json!({ "plugins": state.plugins.list().await })))
}

pub(super) async fn enable(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    caller: Caller,
    body: Bytes,
) -> Result<Json<PluginStatus>, ApiError> {
    caller.only(&["metadata"])?;
    let version = Request::read(&body)?.version;
    Ok(Json(state.plugins.enable(&name, version.as_deref()).await?))
}

pub(super) async fn disable(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    caller: Caller,
) -> Result<Json<PluginStatus>, ApiError> {
    caller.only(&["metadata"])?;
    Ok(Json(state.plugins.disable(&name).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    staged: String,
}

pub(super) async fn install(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    caller: Caller,
    body: Bytes,
) -> Result<Json<PluginStatus>, ApiError> {
    caller.only(&["metadata"])?;
    let Upload { staged } = parse(&body)?;
    // To the end, even if the caller hangs up in between.
    let installation = tokio::spawn(async move { state.plugins.install(&name, &staged).await });
    Ok(Json(installation.await.map_err(ApiError::internal)??))
}

/// `null` when the plugin is no longer installed.
pub(super) async fn refresh(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    caller: Caller,
    body: Bytes,
) -> Result<Json<Option<PluginStatus>>, ApiError> {
    caller.only(&["metadata"])?;
    let version = Request::read(&body)?.version;
    let refreshed = state.plugins.refresh(&name, version.as_deref()).await?;
    Ok(Json(refreshed))
}
