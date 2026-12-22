use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// 上限可以随时修改的并发闸门。改了之后，已经放行的不受影响。
#[derive(Debug, Default)]
pub struct Gate(Mutex<Option<(usize, Arc<Semaphore>)>>);

impl Gate {
    /// 等一个名额，丢弃返回值时归还。
    pub async fn enter(&self, limit: usize) -> Option<OwnedSemaphorePermit> {
        let semaphore = {
            let mut current = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            match &*current {
                Some((old, semaphore)) if *old == limit => Arc::clone(semaphore),
                _ => {
                    let semaphore = Arc::new(Semaphore::new(limit));
                    *current = Some((limit, Arc::clone(&semaphore)));
                    semaphore
                }
            }
        };
        // 信号量从不关闭。
        semaphore.acquire_owned().await.ok()
    }
}

/// `_bounded_int`：不是整数时用默认值，小于 1 时取 1。
#[must_use]
pub fn bounded(value: Option<&Value>, default: usize) -> usize {
    let number = match value {
        Some(Value::Number(number)) => number.as_i64().or(number.as_f64().map(|n| n as i64)),
        Some(Value::String(text)) => mt_naming::py::parse_int(text),
        Some(Value::Bool(flag)) => Some(i64::from(*flag)),
        _ => None,
    };
    number.map_or(default, |number| {
        usize::try_from(number).unwrap_or(1).clamp(1, 1024)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn limits_follow_python() {
        let golden = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../fixtures/golden/metadata_orchestration/concurrency.json"
        ));
        let golden: Value = serde_json::from_str(golden).unwrap();
        for row in golden["rows"].as_array().unwrap() {
            let library = bounded(row.get("per_library_setting"), 4);
            let global = bounded(row.get("global_setting"), 8);
            assert_eq!(json!(library), row["effective_per_library"], "{row}");
            assert_eq!(json!(global), row["effective_global"], "{row}");
        }
        assert_eq!(bounded(Some(&json!("x")), 4), 4);
    }

    #[tokio::test]
    async fn a_new_limit_applies_at_once() {
        let gate = Gate::default();
        let _held = gate.enter(1).await;
        let _second = gate.enter(2).await.unwrap();
        let _third = gate.enter(2).await.unwrap();
    }
}
