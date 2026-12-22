//! `/internal/events/*`.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use contracts::events::{EventEnvelope, EventType};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{lock, ApiError, AppState, Caller};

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
    let seq = lock(&state.runtime)
        .publish_event(&envelope)
        .map_err(ApiError::internal)?;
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
    _caller: Caller,
    Query(query): Query<SubscribeQuery>,
) -> Result<Response, ApiError> {
    let types = parse_types(&query.types).map_err(ApiError::bad_request)?;
    let start_after = match query.after {
        Some(seq) => seq,
        None => lock(&state.runtime).latest_seq().unwrap_or(0),
    };
    let consumer = query.consumer;
    let stream = futures_util::stream::unfold(
        (start_after, state, types, consumer),
        |(after, state, types, consumer)| async move {
            loop {
                let batch = lock(&state.runtime).events_since(after, &types, 128).ok()?;
                if batch.is_empty() {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    continue;
                }
                let mut chunk = String::new();
                let mut next = after;
                for stored in batch {
                    let Ok(text) = serde_json::to_string(&stored.envelope) else {
                        continue;
                    };
                    chunk.push_str(&text);
                    chunk.push('\n');
                    next = stored.seq;
                    if let Some(consumer) = consumer.as_deref() {
                        let _ = lock(&state.runtime).ack_event(
                            consumer,
                            stored.envelope.kind,
                            stored.seq,
                        );
                    }
                }
                let bytes = Bytes::from(chunk);
                return Some((
                    Ok::<_, std::convert::Infallible>(bytes),
                    (next, state, types, consumer),
                ));
            }
        },
    );
    Ok((
        [
            ("content-type", "application/x-ndjson"),
            ("cache-control", "no-store"),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

pub(super) fn parse_types(raw: &str) -> Result<Vec<EventType>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| EventType::parse(name).ok_or_else(|| format!("未知的事件类型 {name}")))
        .collect()
}
