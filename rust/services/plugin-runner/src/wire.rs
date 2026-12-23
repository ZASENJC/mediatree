//! The request and response objects both binaries speak; see the crate README.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::value::{to_raw_value, RawValue};
use serde_json::{json, Value};

use crate::{Operation, PluginError, PluginRunner, ScrapeContext};

const OPERATIONS: [&str; 5] = ["search", "detail", "resolve", "episodes", "extras"];

#[derive(Deserialize)]
struct Call {
    ctx: Option<ScrapeContext>,
    #[serde(flatten)]
    operation: Operation,
}

/// Performs one request.
///
/// # Errors
///
/// As [`PluginRunner::call_json`], and `invalid-input` for a request that cannot be understood.
pub async fn answer(runner: &PluginRunner, request: Value) -> Result<Arc<RawValue>, PluginError> {
    let op = request["op"].as_str().unwrap_or_default();
    if op == "describe" {
        return to_raw_value(&runner.describe())
            .map(Arc::from)
            .map_err(|error| invalid(error.to_string()));
    }
    if !OPERATIONS.contains(&op) {
        return Err(invalid(format!("未知 op `{op}`")));
    }
    let call: Call =
        serde_json::from_value(request).map_err(|error| invalid(format!("请求无效：{error}")))?;
    runner
        .call_json(&call.ctx.unwrap_or_default(), call.operation)
        .await
}

#[must_use]
pub fn invalid(message: String) -> PluginError {
    PluginError::Scrape {
        code: "invalid-input",
        message,
    }
}

/// Wraps a result as `{"ok": true, "value"}` or `{"ok": false, "code", "message"}`.
#[must_use]
pub fn envelope(result: Result<Arc<RawValue>, PluginError>) -> String {
    match result {
        Ok(value) => format!(r#"{{"ok":true,"value":{value}}}"#),
        Err(error) => json!({
            "ok": false,
            "code": error.code(),
            "message": error.message(),
        })
        .to_string(),
    }
}
