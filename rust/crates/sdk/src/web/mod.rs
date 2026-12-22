//! 与 FastAPI 兼容的请求解析、响应和错误体。

mod body;
mod failure;
mod file;
mod json;
mod params;
mod range;
mod scalar;

pub use body::{is_truthy, JsonObject};
pub use failure::Failure;
pub use file::{guess_type, OpenFile};
pub use json::{
    json, json_string, status_json, stream, to_json, value, value_string, JSON_CONTENT_TYPE,
};
pub use params::{path_int, percent_encode, Params};
pub use range::ByteRange;
pub use scalar::{bool_error, int_error, parse_bool, parse_int, Integer};

/// 在阻塞线程池里执行同步工作（数据库查询、文件遍历），不占用处理请求的线程。
///
/// `work` 的 panic 会原样传给调用者，请求因此得到 500。
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) => match error.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // 只在运行时关闭时发生，这个 future 马上会被丢弃。
            Err(_) => std::future::pending().await,
        },
    }
}
