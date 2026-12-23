//! `/internal/tasks` and `/api/tasks`.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use contracts::routes::Auth;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{blocking, parse, ApiError, AppState, Caller, Forwarded};
use crate::tasks::{NewTask, Task, TaskError, TaskFilter, TaskState, MAX_LIMIT};

type Answer = Result<Json<Value>, ApiError>;

/// Names longer than this are a caller's mistake, not a path.
const MAX_NAME_BYTES: usize = 4096;

impl From<TaskError> for ApiError {
    fn from(error: TaskError) -> Self {
        let (status, code, detail) = match error {
            TaskError::NotFound => (
                StatusCode::NOT_FOUND,
                "task_not_found",
                "任务不存在".to_string(),
            ),
            TaskError::NotOwner => (
                StatusCode::FORBIDDEN,
                "not_owner",
                "只有创建任务的模块能更新它".to_string(),
            ),
            TaskError::Finished => (
                StatusCode::CONFLICT,
                "task_finished",
                "任务已经结束".to_string(),
            ),
            TaskError::BadTransition(from, to) => (
                StatusCode::CONFLICT,
                "invalid_transition",
                format!("任务不能从 {} 变为 {}", from.as_str(), to.as_str()),
            ),
            TaskError::Store(error) => return ApiError::internal(error),
        };
        ApiError::new(status, code, detail)
    }
}

pub(super) async fn create(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    body: Bytes,
) -> Result<Response, ApiError> {
    let new: NewTask = parse(&body)?;
    let usable = |name: &str| !name.is_empty() && name.len() <= MAX_NAME_BYTES;
    if !usable(&new.kind) || !usable(&new.scope) || !usable(&new.trigger) {
        return Err(ApiError::bad_request("kind、scope、trigger 不能为空"));
    }
    let (task, created) = blocking(&state, move |state| {
        Ok(state.tasks.create(&caller.module, caller.generation, new)?)
    })
    .await?;
    let mut answer = json!(task);
    answer["created"] = json!(created);
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(answer)).into_response())
}

pub(super) async fn patch(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Answer {
    let patch = parse(&body)?;
    let task = blocking(&state, move |state| {
        let Caller { module, generation } = caller;
        Ok(state.tasks.patch(&module, generation, &id, patch)?)
    })
    .await?;
    Ok(Json(json!(task)))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ListQuery {
    kind: Option<String>,
    scope: Option<String>,
    owner: Option<String>,
    state: Option<String>,
    active: Option<String>,
    limit: Option<u32>,
}

impl ListQuery {
    fn filter(self) -> Result<TaskFilter, ApiError> {
        let state = match self.state.as_deref() {
            None => None,
            Some(name) => Some(
                TaskState::parse(name)
                    .ok_or_else(|| ApiError::bad_request(format!("未知的任务状态 {name}")))?,
            ),
        };
        Ok(TaskFilter {
            kind: self.kind,
            scope: self.scope,
            owner: self.owner,
            state,
            active: matches!(self.active.as_deref(), Some("1" | "true")),
            limit: self.limit.unwrap_or(100).min(MAX_LIMIT),
        })
    }
}

pub(super) async fn list(
    State(state): State<Arc<AppState>>,
    _caller: Caller,
    Query(query): Query<ListQuery>,
) -> Answer {
    listing(&state, query.filter()?, |task| json!(task)).await
}

pub(super) async fn list_public(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
    Query(query): Query<ListQuery>,
) -> Answer {
    from.require(Auth::App)?;
    let query = ListQuery {
        active: query.active,
        limit: query.limit,
        ..ListQuery::default()
    };
    listing(&state, query.filter()?, Task::public).await
}

async fn listing(state: &Arc<AppState>, filter: TaskFilter, show: fn(&Task) -> Value) -> Answer {
    let tasks = blocking(state, move |state| Ok(state.tasks.list(&filter)?)).await?;
    let tasks: Vec<Value> = tasks.iter().map(show).collect();
    Ok(Json(json!({ "tasks": tasks })))
}

pub(super) async fn get(
    State(state): State<Arc<AppState>>,
    _caller: Caller,
    Path(id): Path<String>,
) -> Answer {
    Ok(Json(json!(state.tasks.get(&id)?)))
}

pub(super) async fn get_public(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
    Path(id): Path<String>,
) -> Answer {
    from.require(Auth::App)?;
    Ok(Json(state.tasks.get(&id)?.public()))
}

pub(super) async fn cancel(
    State(state): State<Arc<AppState>>,
    _caller: Caller,
    Path(id): Path<String>,
) -> Answer {
    let task = blocking(&state, move |state| Ok(state.tasks.cancel(&id)?)).await?;
    Ok(Json(json!(task)))
}

pub(super) async fn cancel_public(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
    Path(id): Path<String>,
) -> Answer {
    from.require(Auth::App)?;
    let task = blocking(&state, move |state| Ok(state.tasks.cancel(&id)?)).await?;
    Ok(Json(task.public()))
}
