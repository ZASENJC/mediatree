use std::fmt::Display;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use contracts::events::{EventEnvelope, EventType};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::Host;
use crate::client::{ClientError, LineReader};
use crate::module::ModuleHandle;

const PUBLISH_PATH: &str = "/internal/events/publish";
const SUBSCRIBE_PATH: &str = "/internal/events/subscribe";
const COMMIT_PATH: &str = "/internal/events/commit";
/// host 每 15 秒发一次心跳；三次没收到就当作断线。
const SILENCE_LIMIT: Duration = Duration::from_secs(45);
const RECONNECT_DELAY: Duration = Duration::from_millis(500);
const MAX_ATTEMPTS: u32 = 10;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(5);

/// 事件总线。
#[derive(Debug, Clone)]
pub struct Events {
    host: Host,
    source: Arc<str>,
    lifecycle: ModuleHandle,
    retry_delay: Duration,
}

impl Events {
    pub(crate) fn new(host: Host, source: String, lifecycle: ModuleHandle) -> Self {
        Self {
            host,
            source: source.into(),
            lifecycle,
            retry_delay: Duration::from_millis(200),
        }
    }

    /// 改处理失败后的首次重试间隔（默认 200 ms，之后翻倍，最长 5 秒）。
    #[must_use]
    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = delay;
        self
    }

    /// 发布事件，落盘后返回序号。
    ///
    /// `key` 的前缀由事件类型决定，例如 `library:<media_root>`；`data` 要序列化成 JSON 对象，
    /// 结构见 `contracts::events`。
    pub async fn publish(
        &self,
        kind: EventType,
        key: impl Into<String>,
        data: impl Serialize,
    ) -> Result<u64, ClientError> {
        #[derive(Deserialize)]
        struct Answer {
            seq: u64,
        }
        let invalid = |reason: String| ClientError::Decode {
            path: PUBLISH_PATH.to_owned(),
            reason,
        };
        let data = match serde_json::to_value(data) {
            Ok(Value::Object(data)) => data,
            Ok(Value::Null) => serde_json::Map::new(),
            Ok(_) => return Err(invalid("event data must be a JSON object".to_owned())),
            Err(error) => return Err(invalid(error.to_string())),
        };
        let event = EventEnvelope::new(
            crate::ids::ulid(),
            kind,
            &*self.source,
            crate::ids::timestamp(),
            key,
            data,
        );
        event
            .validate()
            .map_err(|error| invalid(error.to_string()))?;
        let answer: Answer = self
            .host
            .client()?
            .json(axum::http::Method::POST, PUBLISH_PATH, Some(&event))
            .await?;
        Ok(answer.seq)
    }

    /// 在后台按顺序处理事件，直到开始排空。
    ///
    /// - 从本模块上次提交的位置继续，断线自动重连；首次上线会补收积压。
    /// - `handler` 返回 `Ok` 后才提交，所以同一事件可能处理多次，处理必须幂等。
    /// - `handler` 出错时退避重试；同一事件连续失败 10 次后记错误日志并跳过。
    /// - 后面的事件要等 `handler` 返回，耗时工作应转成任务。
    /// - 提交位置按“模块 + 事件类型”记录，同一类型在一个模块里只能订阅一次。
    pub fn subscribe<F, Fut, E>(&self, types: &[EventType], handler: F)
    where
        F: Fn(EventEnvelope) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Display + Send + 'static,
    {
        let events = self.clone();
        let types: Vec<&'static str> = types.iter().map(|kind| kind.as_str()).collect();
        tokio::spawn(async move {
            loop {
                match events.consume(&types, &handler).await {
                    Ok(()) if events.lifecycle.is_stopping() => return,
                    Ok(()) => {}
                    Err(error) if error.is_stale_generation() => {
                        tracing::info!("this generation was replaced; the subscription ends");
                        return;
                    }
                    Err(error @ ClientError::NoHostSocket) => {
                        tracing::warn!(%error, "not subscribing to events");
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(?types, %error, "the event subscription broke; reconnecting");
                    }
                }
                tokio::select! {
                    () = events.lifecycle.stopping() => return,
                    () = tokio::time::sleep(RECONNECT_DELAY) => {}
                }
            }
        });
    }

    /// 处理一条连接上的事件。返回 `Ok` 表示对端正常结束，或本进程开始收尾。
    async fn consume<F, Fut, E>(
        &self,
        types: &[&'static str],
        handler: &F,
    ) -> Result<(), ClientError>
    where
        F: Fn(EventEnvelope) -> Fut,
        Fut: Future<Output = Result<(), E>>,
        E: Display,
    {
        let path = format!(
            "{SUBSCRIBE_PATH}?consumer={}&types={}",
            self.lifecycle.module_id(),
            types.join(",")
        );
        let mut stream = self.host.client()?.stream(&path).await?;
        let mut lines = LineReader::new();
        loop {
            let chunk = tokio::select! {
                () = self.lifecycle.stopping() => return Ok(()),
                chunk = tokio::time::timeout(SILENCE_LIMIT, stream.next_chunk()) => chunk,
            };
            let Ok(chunk) = chunk else {
                return Err(ClientError::Timeout { path });
            };
            let Some(chunk) = chunk? else {
                return Ok(());
            };
            for line in lines.push(&chunk) {
                let (seq, event) = match parse_line(&line) {
                    Ok(parsed) => parsed,
                    Err(reason) => {
                        return Err(ClientError::Decode { path, reason });
                    }
                };
                if !self.handle(seq, event, handler).await {
                    return Ok(());
                }
                self.commit(types, seq).await?;
            }
        }
    }

    /// 返回 `false` 表示开始收尾，这个事件留给下一代次。
    async fn handle<F, Fut, E>(&self, seq: u64, event: Option<EventEnvelope>, handler: &F) -> bool
    where
        F: Fn(EventEnvelope) -> Fut,
        Fut: Future<Output = Result<(), E>>,
        E: Display,
    {
        let Some(event) = event else {
            tracing::error!(seq, "skipping an event this version cannot parse");
            return true;
        };
        let mut delay = self.retry_delay;
        for attempt in 1..=MAX_ATTEMPTS {
            if self.lifecycle.is_stopping() {
                return false;
            }
            let Err(error) = handler(event.clone()).await else {
                return true;
            };
            if attempt == MAX_ATTEMPTS {
                tracing::error!(seq, kind = %event.kind, key = %event.key, %error,
                    "an event handler failed {MAX_ATTEMPTS} times; skipping the event");
                break;
            }
            tracing::warn!(seq, kind = %event.kind, attempt, %error, "an event handler failed");
            tokio::select! {
                () = self.lifecycle.stopping() => return false,
                () = tokio::time::sleep(delay) => {}
            }
            delay = (delay * 2).min(MAX_RETRY_DELAY);
        }
        true
    }

    async fn commit(&self, types: &[&'static str], seq: u64) -> Result<(), ClientError> {
        let body = json!({
            "consumer": self.lifecycle.module_id(),
            "types": types,
            "seq": seq,
        });
        self.host
            .client()?
            .post_json(COMMIT_PATH, Some(body))
            .await?;
        Ok(())
    }
}

/// 一行是 `{"seq": n, …信封字段}` 或 `{"seq": n, "event": {…}}`。
/// 信封无法识别时返回 `None`，由调用方跳过；没有 `seq` 就无法提交，算流损坏。
fn parse_line(line: &str) -> Result<(u64, Option<EventEnvelope>), String> {
    let mut value: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
    let seq = value
        .get("seq")
        .and_then(Value::as_u64)
        .ok_or("an event line carries no `seq`")?;
    let envelope = match value.get_mut("event") {
        Some(event) => event.take(),
        None => {
            if let Some(fields) = value.as_object_mut() {
                fields.shift_remove("seq");
            }
            value
        }
    };
    Ok((seq, serde_json::from_value(envelope).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_line_shapes_parse() {
        let envelope = json!({
            "id": crate::ids::ulid(), "type": "config.changed", "version": 1,
            "source": "host@1", "ts": crate::ids::timestamp(), "key": "", "data": {},
        });
        let mut flat = envelope.clone();
        flat["seq"] = json!(7);
        let (seq, event) = parse_line(&flat.to_string()).expect("flat");
        assert_eq!((seq, event.is_some()), (7, true));
        let nested = json!({ "seq": 8, "event": envelope });
        let (seq, event) = parse_line(&nested.to_string()).expect("nested");
        assert_eq!((seq, event.is_some()), (8, true));
        let (seq, event) = parse_line(r#"{"seq":9,"type":"from.the.future"}"#).expect("unknown");
        assert_eq!((seq, event.is_none()), (9, true));
        assert!(parse_line(r#"{"type":"config.changed"}"#).is_err());
    }
}
