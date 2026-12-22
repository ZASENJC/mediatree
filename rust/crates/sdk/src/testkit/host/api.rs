//! host 替身的 HTTP 接口。

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use contracts::events::EventEnvelope;
use serde_json::{json, Value};

use super::{token_for, HostState, Shared};
use crate::headers::{INTERNAL_TOKEN_HEADER, MODULE_HEADER};
use crate::platform::{Task, TaskState};

type Host = State<Arc<Shared>>;
type Params = Query<HashMap<String, String>>;

const HEARTBEAT: Duration = Duration::from_secs(15);

/// 通过了身份校验的调用方，`<模块>@<代次>`。
#[derive(Debug, Clone)]
struct Caller(String);

impl Caller {
    fn module(&self) -> &str {
        self.0.split('@').next().unwrap_or_default()
    }
}

pub(super) fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/internal/config", get(config))
        .route("/internal/config/tmdb-token", post(tmdb_token))
        .route("/internal/capabilities/resolve", get(resolve))
        .route("/internal/tasks", get(list_tasks).post(create_task))
        .route("/internal/tasks/{id}", get(get_task).patch(patch_task))
        .route("/internal/tasks/{id}/cancel", post(cancel_task))
        .route("/internal/events/publish", post(publish))
        .route("/internal/events/subscribe", get(subscribe))
        .route("/internal/events/commit", post(commit))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&shared),
            authenticate,
        ))
        .with_state(shared)
}

async fn authenticate(State(shared): Host, mut request: Request, next: Next) -> Response {
    match identify(&shared, request.headers()) {
        Ok(caller) => {
            request.extensions_mut().insert(caller);
            next.run(request).await
        }
        Err((status, code)) => refuse(status, code),
    }
}

fn identify(shared: &Shared, headers: &HeaderMap) -> Result<Caller, (u16, &'static str)> {
    let header = |name: &str| {
        let value = headers.get(name).and_then(|value| value.to_str().ok());
        value.unwrap_or("")
    };
    let identity = header(MODULE_HEADER);
    let (module, generation) = identity.split_once('@').ok_or((401, "unauthorized"))?;
    let generation = generation.parse().map_err(|_| (401, "unauthorized"))?;
    if !token_for(module, generation).matches(header(INTERNAL_TOKEN_HEADER)) {
        return Err((401, "unauthorized"));
    }
    let state = crate::lock(&shared.state);
    if state.down {
        return Err((503, "host_unavailable"));
    }
    if state
        .current_generation
        .is_some_and(|current| current != generation)
    {
        return Err((403, "stale_generation"));
    }
    Ok(Caller(identity.to_owned()))
}

fn refuse(status: u16, code: &str) -> Response {
    let status = StatusCode::from_u16(status).expect("a valid status code");
    (status, Json(json!({ "detail": code, "code": code }))).into_response()
}

async fn config(State(shared): Host) -> Json<Value> {
    let state = crate::lock(&shared.state);
    Json(json!({
        "version": state.revision,
        "config": state.config,
        "revision": state.revision,
        "auth_state": { "configured": true },
    }))
}

async fn tmdb_token(State(shared): Host, Json(body): Json<Value>) -> Response {
    let Some(token) = body["tmdb_access_token"].as_str() else {
        return refuse(400, "invalid_request");
    };
    let mut state = crate::lock(&shared.state);
    state.tmdb_tokens.push(token.to_owned());
    state
        .config
        .insert("tmdb_access_token".to_owned(), json!(token));
    state.revision += 1;
    Json(json!({ "revision": state.revision })).into_response()
}

async fn resolve(
    State(shared): Host,
    axum::Extension(caller): axum::Extension<Caller>,
    Query(query): Params,
) -> Response {
    let capability = query.get("capability").cloned().unwrap_or_default();
    let state = crate::lock(&shared.state);
    // 刮削插件在运行时安装，清单里写不全，host 对 metadata 放行。
    let exempt = caller.module() == "metadata" && capability.starts_with("scraper.");
    let declared = state.declared.as_ref();
    if !exempt && declared.is_some_and(|declared| !declared.contains(&capability)) {
        return refuse(403, "capability_not_declared");
    }
    let provider = state.providers.get(&capability);
    Json(json!({
        "capability": capability,
        "available": provider.is_some(),
        "module": provider.map(|provider| &provider.module),
        "generation": provider.map(|provider| provider.generation),
        "socket": provider.map(|provider| &provider.socket),
        "token": provider
            .map(|provider| token_for(&provider.module, provider.generation).expose().to_owned()),
        "optional": false,
    }))
    .into_response()
}

fn is_finished(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Cancelled | TaskState::Done | TaskState::Failed
    )
}

async fn create_task(
    State(shared): Host,
    axum::Extension(caller): axum::Extension<Caller>,
    Json(body): Json<Value>,
) -> Response {
    let mut fields = body;
    let mut state = crate::lock(&shared.state);
    let existing = state.tasks.iter().find(|task| {
        !is_finished(task.state) && fields["kind"] == task.kind && fields["scope"] == task.scope
    });
    if let Some(task) = existing {
        let mut answer = json!(task);
        answer["created"] = json!(false);
        return Json(answer).into_response();
    }
    fields["id"] = json!(crate::ids::ulid());
    fields["owner"] = json!(caller.module());
    fields["state"] = json!(TaskState::Queued);
    fields["created_at"] = json!(crate::ids::timestamp());
    let task: Task = match serde_json::from_value(fields) {
        Ok(task) => task,
        Err(_) => return refuse(400, "invalid_request"),
    };
    state.tasks.push(task.clone());
    (StatusCode::CREATED, Json(task)).into_response()
}

async fn list_tasks(State(shared): Host, Query(query): Params) -> Json<Value> {
    let state = crate::lock(&shared.state);
    let wanted = |name: &str, value: &str| query.get(name).is_none_or(|want| want == value);
    let limit = query.get("limit").and_then(|limit| limit.parse().ok());
    let tasks: Vec<&Task> = state
        .tasks
        .iter()
        .rev()
        .filter(|task| {
            wanted("kind", &task.kind)
                && wanted("scope", &task.scope)
                && wanted("owner", &task.owner)
                && wanted("state", task.state.as_str())
                && (!query.contains_key("active") || !is_finished(task.state))
        })
        .take(limit.unwrap_or(usize::MAX))
        .collect();
    Json(json!({ "tasks": tasks }))
}

async fn get_task(State(shared): Host, Path(id): Path<String>) -> Response {
    let state = crate::lock(&shared.state);
    match state.tasks.iter().find(|task| task.id == id) {
        Some(task) => Json(task).into_response(),
        None => refuse(404, "task_not_found"),
    }
}

async fn patch_task(
    State(shared): Host,
    axum::Extension(caller): axum::Extension<Caller>,
    Path(id): Path<String>,
    Json(patch): Json<Value>,
) -> Response {
    let mut state = crate::lock(&shared.state);
    let HostState {
        tasks,
        task_updates,
        ..
    } = &mut *state;
    let Some(task) = tasks.iter_mut().find(|task| task.id == id) else {
        return refuse(404, "task_not_found");
    };
    if task.owner != caller.module() {
        return refuse(403, "not_owner");
    }
    if is_finished(task.state) {
        return refuse(409, "task_finished");
    }
    let mut merged = json!(task);
    for field in ["state", "progress", "checkpoint", "result", "error"] {
        if let Some(value) = patch.get(field) {
            merged[field] = value.clone();
        }
    }
    merged["updated_at"] = json!(crate::ids::timestamp());
    let Ok(updated) = serde_json::from_value(merged) else {
        return refuse(400, "invalid_request");
    };
    *task = updated;
    task_updates.push((id, patch));
    Json(&*task).into_response()
}

pub(super) fn request_cancel(task: &mut Task) {
    task.cancel_requested = true;
    if task.state == TaskState::Running {
        task.state = TaskState::Cancelling;
    }
}

async fn cancel_task(State(shared): Host, Path(id): Path<String>) -> Response {
    let mut state = crate::lock(&shared.state);
    let Some(task) = state.tasks.iter_mut().find(|task| task.id == id) else {
        return refuse(404, "task_not_found");
    };
    request_cancel(task);
    Json(&*task).into_response()
}

async fn publish(
    State(shared): Host,
    axum::Extension(caller): axum::Extension<Caller>,
    Json(event): Json<EventEnvelope>,
) -> Response {
    if event.validate().is_err() {
        return refuse(400, "invalid_event");
    }
    if event.source != caller.0 {
        return refuse(403, "source_mismatch");
    }
    let seq = shared.append(event);
    Json(json!({ "ok": true, "seq": seq })).into_response()
}

async fn commit(State(shared): Host, Json(body): Json<Value>) -> Response {
    let (Some(types), Some(seq)) = (body["types"].as_array(), body["seq"].as_u64()) else {
        return refuse(400, "invalid_request");
    };
    let mut state = crate::lock(&shared.state);
    for kind in types.iter().filter_map(Value::as_str) {
        let committed = state.committed.entry(kind.to_owned()).or_default();
        *committed = seq.max(*committed);
    }
    Json(json!({ "ok": true })).into_response()
}

struct Cursor {
    shared: Arc<Shared>,
    types: Vec<String>,
    /// 每种类型各自的位置：给了 `after` 时相同，否则取各自提交过的位置。
    after: Vec<u64>,
    epoch: u64,
}

impl Cursor {
    /// 新事件的 NDJSON 行；`None` 表示连接被切断。
    fn take(&mut self) -> Option<String> {
        let state = crate::lock(&self.shared.state);
        if state.connection_epoch != self.epoch {
            return None;
        }
        let mut lines = String::new();
        for (seq, event) in (1u64..).zip(&state.events) {
            let index = self
                .types
                .iter()
                .position(|kind| kind == event.kind.as_str());
            let Some(index) = index.filter(|index| seq > self.after[*index]) else {
                continue;
            };
            self.after[index] = seq;
            let mut line = json!(event);
            line["seq"] = json!(seq);
            lines.push_str(&line.to_string());
            lines.push('\n');
        }
        Some(lines)
    }
}

async fn subscribe(State(shared): Host, Query(query): Params) -> Response {
    let types: Vec<String> = query
        .get("types")
        .map(|types| types.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    let explicit = query.get("after").and_then(|after| after.parse().ok());
    let cursor = {
        let state = crate::lock(&shared.state);
        // 没有 consumer 时从当前位置开始，与 host 相同。
        let fallback = if query.contains_key("consumer") {
            0
        } else {
            state.events.len() as u64
        };
        let position = |kind: &String| {
            explicit.unwrap_or_else(|| state.committed.get(kind).copied().unwrap_or(fallback))
        };
        Cursor {
            after: types.iter().map(position).collect(),
            types,
            epoch: state.connection_epoch,
            shared: Arc::clone(&shared),
        }
    };
    let changed = shared.changed.subscribe();
    let body = futures_util::stream::unfold((cursor, changed), |(mut cursor, mut changed)| async {
        loop {
            changed.mark_unchanged();
            let lines = cursor.take()?;
            let lines = if lines.is_empty() {
                match tokio::time::timeout(HEARTBEAT, changed.changed()).await {
                    Ok(_) => continue,
                    Err(_) => "\n".to_owned(),
                }
            } else {
                lines
            };
            return Some((Ok::<_, Infallible>(Bytes::from(lines)), (cursor, changed)));
        }
    });
    crate::web::stream("application/x-ndjson", body)
}
