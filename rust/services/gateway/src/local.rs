//! Answers the gateway writes itself. Texts that Python already had are kept verbatim.

use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::json;

use crate::auth::AuthState;

/// Why a login, setup or password change was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthFailure {
    /// Login before setup.
    NotInitialized,
    /// Setup after setup.
    AlreadyInitialized,
    /// A failed login or password change.
    InvalidCredentials,
    /// Setup without a username.
    UsernameRequired,
    /// Fewer than eight characters.
    PasswordTooShort,
    /// No valid credential on a protected route.
    Unauthorized,
    /// `config.json` could not be written.
    NotSaved,
    /// `config.json` could not be read.
    ConfigUnreadable,
    /// The instance had an administrator whose credentials are gone.
    AdminLost,
}

impl AuthFailure {
    /// The status code.
    #[must_use]
    pub fn status(self) -> StatusCode {
        match self {
            Self::NotInitialized | Self::AlreadyInitialized => StatusCode::CONFLICT,
            Self::InvalidCredentials | Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::UsernameRequired | Self::PasswordTooShort => StatusCode::BAD_REQUEST,
            Self::NotSaved => StatusCode::INTERNAL_SERVER_ERROR,
            Self::ConfigUnreadable | Self::AdminLost => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    /// The `detail` text.
    #[must_use]
    pub fn detail(self) -> &'static str {
        match self {
            Self::NotInitialized => "Authentication is not initialized",
            Self::AlreadyInitialized => "Authentication is already initialized",
            Self::InvalidCredentials => "Invalid credentials",
            Self::UsernameRequired => "username required",
            Self::PasswordTooShort => "password must be at least 8 characters",
            Self::Unauthorized => "Unauthorized",
            Self::NotSaved => {
                "无法写入配置文件，账号未保存。请检查数据目录的权限和剩余空间。"
            }
            Self::ConfigUnreadable => {
                "配置文件 config.json 无法读取，已锁定登录与初始化。请在服务器上从备份恢复该文件后重启。"
            }
            Self::AdminLost => {
                "这个实例曾经有管理员，但账号信息已丢失，因此不允许重新建号。请从备份恢复数据目录中的 config.json 后重启，或在宿主机执行 docker exec <容器> mt-host reset-admin 重设管理员。"
            }
        }
    }

    /// The JSON answer.
    #[must_use]
    pub fn response(self) -> Response {
        let mut body = json!({ "detail": self.detail() });
        if self == Self::AdminLost {
            body["code"] = "admin_lost".into();
        }
        json_response(self.status(), &body)
    }
}

/// `429` for an address that failed too often.
pub(crate) fn too_many_attempts(wait: Duration) -> Response {
    let seconds = (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).max(1);
    let detail = format!("登录失败次数过多，请在 {seconds} 秒后重试。");
    let mut response = json_response(
        StatusCode::TOO_MANY_REQUESTS,
        &json!({ "detail": detail, "code": "too_many_attempts" }),
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    response
}

/// A token nonce, or `None` when the system has no entropy and nothing may be signed.
pub(crate) fn nonce() -> Option<String> {
    mt_auth::token_nonce()
        .inspect_err(|error| tracing::error!(%error, "no entropy; refusing to sign a token"))
        .ok()
}

/// A JSON response with a length, like FastAPI's.
#[must_use]
pub fn json_response(status: StatusCode, value: &serde_json::Value) -> Response {
    let body = value.to_string();
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    response
}

/// `valid_new_auth_credentials`. The length counts characters, like Python's `len()`.
pub fn validate_new_credentials(username: &str, password: &str) -> Result<(), AuthFailure> {
    if username.trim().is_empty() {
        return Err(AuthFailure::UsernameRequired);
    }
    if password.chars().count() < 8 {
        return Err(AuthFailure::PasswordTooShort);
    }
    Ok(())
}

const DAMAGED: &str = "数据库已损坏，请在设置的备份里用备份恢复";
const DAMAGED_CODE: &str = "database_damaged";

/// `503` instead of an answer that failed because the database is damaged.
pub(crate) fn database_damaged() -> Response {
    let body = json!({ "detail": DAMAGED, "code": DAMAGED_CODE });
    json_response(StatusCode::SERVICE_UNAVAILABLE, &body)
}

/// The `checks` object of `/api/health`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthChecks {
    /// The database works.
    pub database: bool,
    /// The data directory accepted a write.
    pub data_dir_writable: bool,
}

impl HealthChecks {
    /// Both checks passed.
    #[must_use]
    pub fn ok(self) -> bool {
        self.database && self.data_dir_writable
    }

    /// The `{"status": …, "checks": …}` body, **key order preserved**.
    #[must_use]
    pub fn body(self) -> serde_json::Value {
        json!({
            "status": if self.ok() { "ok" } else { "error" },
            "checks": {
                "database": self.database,
                "data_dir_writable": self.data_dir_writable,
            },
        })
    }

    /// `200` when both are true, `503` otherwise (`main.py:148-151`).
    #[must_use]
    pub fn response(self) -> Response {
        json_response(
            if self.ok() {
                StatusCode::OK
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            },
            &self.body(),
        )
    }

    /// `503` whatever the checks say: the host has not told the gateway yet who may sign in,
    /// so every other route would refuse.
    #[must_use]
    pub fn not_ready(self) -> Response {
        let mut body = self.body();
        body["status"] = "error".into();
        body["detail"] = "服务尚未就绪".into();
        json_response(StatusCode::SERVICE_UNAVAILABLE, &body)
    }

    /// `503` for a database that has to be restored. The route is public: no paths, no causes.
    #[must_use]
    pub fn damaged(self) -> Response {
        let mut body = self.body();
        body["detail"] = DAMAGED.into();
        body["code"] = DAMAGED_CODE.into();
        json_response(StatusCode::SERVICE_UNAVAILABLE, &body)
    }
}

/// Probe whether `data_dir` is writable, the way `main.py:141-146` does.
///
/// Writes `.healthcheck`, then removes it. A read-only mount must fail this, which is the
/// entire reason it writes at all.
#[must_use]
pub fn probe_data_dir(data_dir: &std::path::Path) -> bool {
    let probe = data_dir.join(".healthcheck");
    if std::fs::create_dir_all(data_dir).is_err() {
        return false;
    }
    if std::fs::write(&probe, "ok").is_err() {
        return false;
    }
    std::fs::remove_file(&probe).is_ok()
}

/// `/api/auth/status`.
#[must_use]
pub fn auth_status(state: &AuthState) -> Response {
    json_response(
        StatusCode::OK,
        &json!({
            "need_auth": true,
            "auth_configured": state.configured(),
        }),
    )
}

/// `/api/media-token`.
pub(crate) fn media_token(state: &AuthState) -> Response {
    let expires_at = mt_auth::now_unix() + mt_auth::TokenKind::Media.ttl_seconds();
    match nonce().and_then(|nonce| state.sign_media(expires_at, &nonce)) {
        Some(token) => json_response(
            StatusCode::OK,
            &json!({ "token": token, "expires_at": expires_at }),
        ),
        None => module_unavailable("gateway"),
    }
}

/// `408` for a client that stopped before the end of its request body.
#[must_use]
pub fn request_timeout() -> Response {
    let body = json!({ "detail": "没有收到完整的请求内容，请检查网络后重试。" });
    json_response(StatusCode::REQUEST_TIMEOUT, &body)
}

/// `503` for a module that takes no requests right now.
#[must_use]
pub fn module_unavailable(module: &str) -> Response {
    json_response(
        StatusCode::SERVICE_UNAVAILABLE,
        &json!({
            "detail": contracts::error::messages::MODULE_UNAVAILABLE,
            "code": "module_unavailable",
            "module": module,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_length_counts_characters_and_the_username_is_trimmed() {
        for (username, password, expected) in [
            ("   ", "longenough", Err(AuthFailure::UsernameRequired)),
            ("admin", "short", Err(AuthFailure::PasswordTooShort)),
            ("admin", "密码密码", Err(AuthFailure::PasswordTooShort)),
            ("admin", "密码密码密码密码", Ok(())),
            ("admin", "12345678", Ok(())),
        ] {
            assert_eq!(validate_new_credentials(username, password), expected);
        }
    }

    #[test]
    fn the_health_body_has_the_python_key_order_and_status() {
        for (database, data_dir_writable, status, text) in [
            (true, true, 200, "ok"),
            (true, false, 503, "error"),
            (false, true, 503, "error"),
        ] {
            let checks = HealthChecks {
                database,
                data_dir_writable,
            };
            assert_eq!(checks.response().status(), status);
            assert_eq!(
                checks.body().to_string(),
                format!(
                    r#"{{"status":"{text}","checks":{{"database":{database},"data_dir_writable":{data_dir_writable}}}}}"#
                )
            );
        }
    }

    #[test]
    fn the_data_dir_probe_really_writes() {
        let dir = std::env::temp_dir().join(format!("mt-gateway-health-{}", std::process::id()));
        assert!(probe_data_dir(&dir));
        assert!(!dir.join(".healthcheck").exists(), "the probe is removed");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn the_503_envelope_keeps_its_key_order() {
        let response = module_unavailable("catalog");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(
            body,
            r#"{"detail":"模块暂不可用","code":"module_unavailable","module":"catalog"}"#
        );
    }

    #[test]
    fn the_wait_is_rounded_up() {
        let response = too_many_attempts(Duration::from_millis(1200));
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[header::RETRY_AFTER], "2");
    }
}
