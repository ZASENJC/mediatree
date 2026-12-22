//! Children's output, line by line into the log file and the container's log.

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::net::unix::pipe;

use crate::logs::{write_child, ChildStream, LogFile, LogLevel};

pub(super) type SharedLog = Option<Arc<Mutex<LogFile>>>;

/// Longer lines are cut here, so that a child cannot make the host collect them.
const MAX_LINE: usize = 16 * 1024;

/// Reads `pipe` until it closes, whatever happens to the log: a full pipe would block the
/// child.
pub(super) fn forward(
    pipe: OwnedFd,
    source: &str,
    stream: ChildStream,
    log: SharedLog,
) -> std::io::Result<()> {
    let pipe = pipe::Receiver::from_owned_fd(pipe)?;
    let source = source.to_string();
    tokio::spawn(async move {
        lines(pipe, |line| {
            let (level, message) = read_line(line);
            write_child(log.as_deref(), &source, stream, level, &message);
        })
        .await;
    });
    Ok(())
}

async fn lines(pipe: impl AsyncRead + Unpin, mut found: impl FnMut(&str)) {
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    loop {
        let chunk = match reader.fill_buf().await {
            Ok(chunk) if !chunk.is_empty() => chunk,
            _ => break,
        };
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let part = &chunk[..end.unwrap_or(chunk.len())];
        let room = MAX_LINE - line.len();
        line.extend_from_slice(&part[..part.len().min(room)]);
        let used = part.len() + usize::from(end.is_some());
        reader.consume(used);
        if end.is_some() {
            found(String::from_utf8_lossy(&line).trim_end());
            line.clear();
        }
    }
    if !line.is_empty() {
        found(String::from_utf8_lossy(&line).trim_end());
    }
}

/// Splits a JSON log line into level and text; anything else is passed on as it is.
fn read_line(line: &str) -> (LogLevel, String) {
    let Ok(Value::Object(record)) = serde_json::from_str(line) else {
        return (LogLevel::Info, line.to_string());
    };
    let level = record.get("level").and_then(Value::as_str);
    let Some(level) = level.and_then(LogLevel::parse) else {
        return (LogLevel::Info, line.to_string());
    };
    // `tracing` nests the text and the other values below `fields`.
    let fields = match record.get("fields") {
        Some(Value::Object(fields)) => fields,
        _ => &record,
    };
    let text = |name| fields.get(name).and_then(Value::as_str);
    let mut message = text("message").or(text("msg")).unwrap_or("").to_string();
    for (name, value) in fields {
        if matches!(
            name.as_str(),
            "message" | "msg" | "level" | "timestamp" | "ts" | "target"
        ) {
            continue;
        }
        let value = match value {
            Value::String(value) => value.clone(),
            other => other.to_string(),
        };
        message.push_str(&format!(" {name}={value}"));
    }
    (level, message.trim_start().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn long_and_unfinished_lines_are_bounded_and_kept() {
        let long = "x".repeat(MAX_LINE * 3);
        let input = format!("one\n{long}\r\n\ntwo");
        let mut found = Vec::new();
        lines(input.as_bytes(), |line| found.push(line.to_string())).await;
        assert_eq!(found.len(), 4);
        assert_eq!((found[0].as_str(), found[3].as_str()), ("one", "two"));
        assert_eq!(found[1].len(), MAX_LINE);
    }

    #[test]
    fn json_lines_give_their_level_and_text() {
        let read = |line| read_line(line);
        assert_eq!(read("plain"), (LogLevel::Info, "plain".to_string()));
        let line = r#"{"level":"warn","message":"slow"}"#;
        assert_eq!(read(line), (LogLevel::Warning, "slow".to_string()));
        let line = r#"{"timestamp":"t","level":"ERROR","fields":{"message":"no","status":500},"target":"x"}"#;
        assert_eq!(read(line), (LogLevel::Error, "no status=500".to_string()));
        let line = r#"{"ok":true}"#;
        assert_eq!(read(line), (LogLevel::Info, line.to_string()));
    }
}
