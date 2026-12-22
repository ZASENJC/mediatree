//! `/internal/events/*` between modules, and `/api/events` for browsers.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use contracts::events::{EventEnvelope, EventType};
use contracts::routes::Auth;
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::broadcast::Receiver;

use super::{blocking, parse, ApiError, AppState, Caller, Forwarded};
use crate::events::Start;

/// An idle stream sends an empty line this often, so that both ends notice a dead peer.
const HEARTBEAT: Duration = Duration::from_secs(15);

pub(super) async fn publish(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let envelope: EventEnvelope = serde_json::from_slice(&body)
        .map_err(|error| ApiError::bad_request(format!("事件不是有效的 JSON：{error}")))?;
    envelope
        .validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    if envelope.source != caller.source() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "source_mismatch",
            format!("事件来源必须是 {}", caller.source()),
        ));
    }
    let restored = envelope.kind == EventType::DatabaseRestored;
    if restored {
        caller.only(&["backup"])?;
    }
    let seq = blocking(&state, move |state| {
        // First, so that nobody who hears of it can take up an old task.
        if restored {
            state.tasks.library_replaced()?;
        }
        state.events.publish(&envelope).map_err(ApiError::internal)
    })
    .await?;
    Ok(Json(json!({ "ok": true, "seq": seq })))
}

#[derive(Debug, Deserialize)]
pub(super) struct SubscribeQuery {
    #[serde(default)]
    types: String,
    after: Option<i64>,
    consumer: Option<String>,
}

pub(super) async fn subscribe(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Query(query): Query<SubscribeQuery>,
) -> Result<Response, ApiError> {
    let names = query.types.split(',').filter(|name| !name.is_empty());
    let mut types = parse_types(names)?;
    if types.is_empty() {
        types = EventType::ALL.to_vec();
    }
    if let Some(consumer) = &query.consumer {
        own_consumer(&caller, consumer)?;
    }
    let start = match (query.after, query.consumer) {
        (Some(seq), _) => Start::After(seq),
        (None, Some(consumer)) => Start::Committed(consumer),
        (None, None) => Start::Now,
    };
    let subscription = blocking(&state, move |state| {
        let subscription = state.events.subscribe(&start, &types);
        subscription.map_err(ApiError::internal)
    })
    .await?;
    let lines = futures_util::stream::unfold(subscription, |mut subscription| async {
        let lines = match tokio::time::timeout(HEARTBEAT, subscription.next()).await {
            Err(_) => "\n".to_string(),
            Ok(batch) => {
                let mut lines = String::new();
                for event in batch? {
                    let mut line = json!(event.envelope);
                    line["seq"] = json!(event.seq);
                    push_line(&mut lines, &line);
                }
                lines
            }
        };
        Some((lines, subscription))
    });
    Ok(ndjson(lines))
}

#[derive(Debug, Deserialize)]
struct CommitBody {
    consumer: String,
    types: Vec<String>,
    seq: i64,
}

pub(super) async fn commit(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body: CommitBody = parse(&body)?;
    own_consumer(&caller, &body.consumer)?;
    let types = parse_types(body.types.iter().map(String::as_str))?;
    blocking(&state, move |state| {
        let committed = state.events.commit(&body.consumer, &types, body.seq);
        committed.map_err(ApiError::internal)
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

/// What browsers get to see: public task objects and a few event types, from now on.
pub(super) async fn public(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
) -> Result<Response, ApiError> {
    from.require(Auth::App)?;
    let types: Vec<EventType> = EventType::ALL.into_iter().filter(is_ui_event).collect();
    let tasks = state.tasks.subscribe();
    let subscription = state.events.subscribe(&Start::Now, &types);
    let subscription = subscription.map_err(ApiError::internal)?;
    let lines = futures_util::stream::unfold((subscription, tasks), |mut sources| async {
        let (subscription, tasks) = &mut sources;
        let lines = tokio::select! {
            batch = subscription.next() => {
                let mut lines = String::new();
                for event in batch? {
                    let event = event.envelope;
                    let line = json!({ "type": event.kind, "ts": event.ts, "data": event.data });
                    push_line(&mut lines, &line);
                }
                lines
            }
            line = next_task(tasks) => line?,
            () = tokio::time::sleep(HEARTBEAT) => "\n".to_string(),
        };
        Some((lines, sources))
    });
    Ok(ndjson(lines))
}

async fn next_task(tasks: &mut Receiver<Value>) -> Option<String> {
    loop {
        match tasks.recv().await {
            Ok(task) => {
                let mut line = String::new();
                let ts = &task["updated_at"];
                push_line(
                    &mut line,
                    &json!({ "type": "task.updated", "ts": ts, "data": task }),
                );
                return Some(line);
            }
            // Only the newest state matters to a page that fell behind.
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return None,
        }
    }
}

/// What the contract sends to the interface, and what tells it that a list has changed.
fn is_ui_event(kind: &EventType) -> bool {
    kind.is_ui_facing()
        || matches!(
            kind,
            EventType::ScanCompleted
                | EventType::MetadataApplied
                | EventType::LibraryRegistered
                | EventType::LibrarySettingsChanged
        )
}

/// Offsets belong to a module, not to one of its generations.
fn own_consumer(caller: &Caller, consumer: &str) -> Result<(), ApiError> {
    if consumer == caller.module {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        "consumer_mismatch",
        format!("consumer 必须是 {}", caller.module),
    ))
}

fn parse_types<'a>(names: impl Iterator<Item = &'a str>) -> Result<Vec<EventType>, ApiError> {
    names
        .map(|name| {
            EventType::parse(name.trim())
                .ok_or_else(|| ApiError::bad_request(format!("未知的事件类型 {name}")))
        })
        .collect()
}

fn push_line(lines: &mut String, line: &Value) {
    lines.push_str(&line.to_string());
    lines.push('\n');
}

fn ndjson(lines: impl Stream<Item = String> + Send + 'static) -> Response {
    use futures_util::StreamExt;
    let body = Body::from_stream(lines.map(Ok::<_, std::convert::Infallible>));
    let headers = [
        ("content-type", "application/x-ndjson"),
        ("cache-control", "no-store"),
    ];
    (headers, body).into_response()
}
