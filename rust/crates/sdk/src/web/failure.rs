use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use contracts::error::{messages, ErrorEnvelope, ValidationError, DATABASE_DAMAGED_HEADER};
use serde_json::json;
use storage_api::ErrorCode;

use super::json::{json_string, JSON_CONTENT_TYPE};
use crate::client::ClientError;
use crate::platform::{CapabilityError, DatabaseError, StorageError};

/// 处理函数的失败结果，响应体与 FastAPI 一致（03 §1.1）。
///
/// 平台客户端的错误可以用 `?` 直接转换：对端不可用是 503，其余记日志后是 500。
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// 500 `{"detail": "Internal Server Error"}`，原因只进日志。
    Internal,
    /// 与 [`Failure::Internal`] 相同，另外告诉网关原因是数据库已损坏，由它给用户说明。
    DatabaseDamaged,
    /// 503，依赖的服务、模块或插件不可用。
    Unavailable(Box<ErrorEnvelope>),
    /// `{"detail": "<文字>"}`，对应 Python 的 `HTTPException`。
    Text {
        /// 状态码。
        status: StatusCode,
        /// 逐字保留 Python 原文。
        detail: String,
    },
    /// 422 参数校验失败。
    Validation(Vec<ValidationError>),
    /// 422 请求体不是 JSON。
    InvalidJson {
        /// 出错的字节偏移。
        position: usize,
        /// CPython 的错误文字。
        error: String,
    },
}

impl Failure {
    /// 未处理异常。调用前先记日志。
    #[must_use]
    pub fn internal() -> Self {
        Failure::Internal
    }

    /// storaged 不可用。
    #[must_use]
    pub fn storage_unavailable() -> Self {
        Failure::Unavailable(Box::new(ErrorEnvelope::storage_unavailable()))
    }

    /// 依赖的模块不可用。
    #[must_use]
    pub fn module_unavailable(module: &str) -> Self {
        Failure::Unavailable(Box::new(ErrorEnvelope::module_unavailable(module)))
    }

    /// 刮削插件不可用。
    #[must_use]
    pub fn plugin_unavailable(plugin: &str) -> Self {
        Failure::Unavailable(Box::new(ErrorEnvelope::plugin_unavailable(plugin)))
    }

    /// `HTTPException(status_code=status, detail=detail)`。
    #[must_use]
    pub fn text(status: u16, detail: impl Into<String>) -> Self {
        Failure::Text {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            detail: detail.into(),
        }
    }

    /// `HTTPException(status_code=400)`，没有 `detail`。
    #[must_use]
    pub fn bad_request() -> Self {
        Failure::text(400, messages::BAD_REQUEST)
    }

    /// 404 `Movie not found`，多个模块共用这句原文。
    #[must_use]
    pub fn movie_not_found() -> Self {
        Failure::text(404, "Movie not found")
    }

    /// 参数校验失败。
    #[must_use]
    pub fn validation(errors: Vec<ValidationError>) -> Self {
        Failure::Validation(errors)
    }

    /// 必需的请求体缺失。
    #[must_use]
    pub fn missing_body() -> Self {
        Failure::validation(vec![ValidationError {
            kind: "missing".to_owned(),
            loc: vec!["body".to_owned()],
            msg: "Field required".to_owned(),
            input: serde_json::Value::Null,
        }])
    }

    /// 请求体不是 JSON。
    #[must_use]
    pub fn invalid_json(position: usize, error: impl Into<String>) -> Self {
        Failure::InvalidJson {
            position,
            error: error.into(),
        }
    }

    /// 状态码。
    #[must_use]
    pub fn status(&self) -> StatusCode {
        match self {
            Failure::Internal | Failure::DatabaseDamaged => StatusCode::INTERNAL_SERVER_ERROR,
            Failure::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Failure::Text { status, .. } => *status,
            Failure::Validation(_) | Failure::InvalidJson { .. } => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
        }
    }

    /// 响应体文本。
    #[must_use]
    pub fn body(&self) -> String {
        match self {
            Failure::Internal | Failure::DatabaseDamaged => {
                json_string(&ErrorEnvelope::internal_server_error())
            }
            Failure::Unavailable(envelope) => json_string(envelope),
            Failure::Text { detail, .. } => json_string(&ErrorEnvelope::text(detail.as_str())),
            Failure::Validation(errors) => json_string(&json!({ "detail": errors })),
            Failure::InvalidJson { position, error } => json_string(&json!({ "detail": [{
                "type": "json_invalid",
                "loc": ["body", position],
                "msg": "JSON decode error",
                "input": {},
                "ctx": { "error": error },
            }]})),
        }
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let headers = [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)];
        let mut response = (self.status(), headers, self.body()).into_response();
        if self == Failure::DatabaseDamaged {
            let marked = HeaderValue::from_static("1");
            response
                .headers_mut()
                .insert(DATABASE_DAMAGED_HEADER, marked);
        }
        response
    }
}

impl From<StorageError> for Failure {
    fn from(error: StorageError) -> Self {
        let paused = error.is_transient();
        match error {
            StorageError::Rejected { .. } if !paused => {
                tracing::error!(%error, "storaged rejected a write");
                if error.code() == ErrorCode::DatabaseDamaged.as_str() {
                    return Failure::DatabaseDamaged;
                }
                Failure::Internal
            }
            StorageError::LeaseBusy { .. } => {
                Failure::text(409, "媒体库正在处理其他任务，请稍后再试")
            }
            error => {
                tracing::warn!(%error, "storage is unavailable");
                Failure::storage_unavailable()
            }
        }
    }
}

impl From<DatabaseError> for Failure {
    fn from(error: DatabaseError) -> Self {
        tracing::error!(%error, "a database read failed");
        if error.is_damaged() {
            return Failure::DatabaseDamaged;
        }
        Failure::Internal
    }
}

impl From<CapabilityError> for Failure {
    fn from(error: CapabilityError) -> Self {
        match error {
            CapabilityError::NotDeclared { .. } => {
                tracing::error!(%error, "module.json is missing a requirement");
                Failure::Internal
            }
            error => {
                tracing::warn!(%error, "a dependency is unavailable");
                Failure::Unavailable(Box::new(ErrorEnvelope {
                    module: None,
                    ..ErrorEnvelope::module_unavailable("")
                }))
            }
        }
    }
}

impl From<ClientError> for Failure {
    fn from(error: ClientError) -> Self {
        if matches!(
            error,
            ClientError::Status { .. } | ClientError::Decode { .. }
        ) {
            tracing::error!(%error, "the host refused a request");
            Failure::Internal
        } else {
            tracing::warn!(%error, "the host is unavailable");
            Failure::module_unavailable("host")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_match_the_contract() {
        assert_eq!(
            Failure::internal().status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(Failure::bad_request().status(), StatusCode::BAD_REQUEST);
        assert_eq!(Failure::movie_not_found().status(), StatusCode::NOT_FOUND);
        assert_eq!(
            Failure::validation(Vec::new()).status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            Failure::invalid_json(1, "Expecting value").status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[test]
    fn movie_not_found_text_is_pythons() {
        assert_eq!(
            Failure::movie_not_found().body(),
            "{\"detail\":\"Movie not found\"}"
        );
    }

    #[test]
    fn bare_400_is_bad_request() {
        assert_eq!(
            Failure::bad_request().body(),
            "{\"detail\":\"Bad Request\"}"
        );
    }

    #[test]
    fn internal_carries_no_diagnostic() {
        let text = Failure::internal().body();
        assert_eq!(text, "{\"detail\":\"Internal Server Error\"}");
    }

    #[tokio::test]
    async fn only_a_damaged_database_is_reported_to_the_gateway() {
        let world = crate::testkit::TestWorld::new("scan").await;
        let marked = |failure: Failure| {
            assert_eq!(failure.body(), r#"{"detail":"Internal Server Error"}"#);
            let response = failure.into_response();
            assert_eq!(response.status(), 500);
            response.headers().contains_key(DATABASE_DAMAGED_HEADER)
        };
        let platform = world.platform();
        for (code, expected) in [("database_damaged", true), ("sqlite", false)] {
            let command = "scan.register_libraries";
            world.storaged().reject(command, 500, code);
            let answer = platform.storage().command(command, json!({})).await;
            assert_eq!(marked(answer.unwrap_err().into()), expected, "{code}");
        }

        for (content, expected) in [(vec![0xa5; 8192], true), (Vec::new(), false)] {
            use mt_store::{queries::misc::has_any_library_setting, readonly};
            let path = world.dir().join("browser.db");
            std::fs::write(&path, content).unwrap();
            let grant = readonly::ReadGrant::new([("library_settings", ["id".to_owned()])]);
            let store = readonly::open_readonly(&path, grant).unwrap();
            let error = has_any_library_setting(store.connection()).unwrap_err();
            assert_eq!(marked(DatabaseError::Query(error).into()), expected);
        }
    }

    #[test]
    fn missing_body_entry() {
        assert_eq!(
            Failure::missing_body().body(),
            "{\"detail\":[{\"type\":\"missing\",\"loc\":[\"body\"],\"msg\":\"Field required\",\
             \"input\":null}]}"
        );
    }

    #[test]
    fn unavailable_and_invalid_json_bodies() {
        assert_eq!(
            Failure::storage_unavailable().body(),
            r#"{"detail":"存储服务暂不可用","code":"storage_unavailable"}"#
        );
        assert_eq!(
            Failure::invalid_json(1, "Expecting value").body(),
            r#"{"detail":[{"type":"json_invalid","loc":["body",1],"msg":"JSON decode error","input":{},"ctx":{"error":"Expecting value"}}]}"#
        );
    }
}
