//! Configuration over HTTP: the settings page, the modules' view and the two
//! narrow write interfaces of CCR-009 §3.2.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use contracts::events::{EventEnvelope, EventType};
use contracts::routes::Auth;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{lock, ApiError, AppState, Caller, Forwarded};
use crate::config::{patched, AuthState, Config, ConfigFile, PatchError};
use crate::ids::{now_iso, ulid};
use crate::runtime_db::ADMIN_CONFIGURED;

type Answer = Result<Json<Value>, ApiError>;

pub(super) async fn get_public(State(state): State<Arc<AppState>>, from: Forwarded) -> Answer {
    from.require(Auth::App)?;
    Ok(Json(lock(&state.config).public_settings()))
}

pub(super) async fn post_public(
    State(state): State<Arc<AppState>>,
    from: Forwarded,
    body: Bytes,
) -> Answer {
    from.require(Auth::App)?;
    let unprocessable =
        |detail| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_body", detail);
    let body: Value =
        serde_json::from_slice(&body).map_err(|_| unprocessable("请求体不是有效的 JSON"))?;
    change(&state, move |_, config| {
        patched(config.config(), &body).map_err(|error| match error {
            PatchError::NotAnObject => unprocessable("请求体必须是 JSON 对象"),
            // Python lets the conversion error escape, which the client sees as a 500.
            PatchError::BadNumber(_) => ApiError::internal(error),
        })
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

pub(super) async fn get_internal(State(state): State<Arc<AppState>>, caller: Caller) -> Answer {
    let Some(manifest) = state.supervisor.manifest(&caller.module).await else {
        return Err(ApiError::unauthorized());
    };
    let config = lock(&state.config);
    let auth_state = AuthState::of(&config, state.had_admin);
    let mut settings = config.internal_settings();
    settings.retain(|key, _| manifest.may_read_config(key));
    Ok(Json(json!({
        "version": config.revision(),
        "revision": config.revision(),
        "auth_state": auth_state.as_str(),
        "first_setup_pending": auth_state == AuthState::Setup,
        "config": settings,
    })))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum CredentialsMode {
    /// First-run setup.
    Setup,
    /// The administrator changes name or password.
    Change,
    /// The same password with a stronger hash.
    Upgrade,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialsBody {
    mode: CredentialsMode,
    expected_revision: u64,
    auth_user: String,
    auth_password_hash: String,
}

pub(super) async fn post_credentials(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    body: Bytes,
) -> Answer {
    caller.only(&["gateway"])?;
    let body: CredentialsBody = parse(&body)?;
    if body.auth_user.trim().is_empty() || !body.auth_password_hash.starts_with("pbkdf2:") {
        return Err(ApiError::bad_request("用户名为空，或密码哈希格式不对"));
    }
    let revision = change(&state, move |state, config| {
        let auth_state = AuthState::of(config, state.had_admin);
        let refusal = match (body.mode == CredentialsMode::Setup, auth_state) {
            (true, AuthState::Setup) | (false, AuthState::Configured | AuthState::Env) => None,
            (true, AuthState::Lost) => Some(("admin_lost", "管理员账号已丢失，不能重新初始化")),
            (true, _) => Some((
                "already_configured",
                "Authentication is already initialized",
            )),
            (false, _) => Some(("not_configured", "Authentication is not initialized")),
        };
        if let Some((code, detail)) = refusal {
            return Err(conflict(code, detail));
        }
        if body.expected_revision != config.revision() {
            return Err(conflict(
                "revision_conflict",
                "配置已被其他操作修改，请重试",
            ));
        }
        Ok(Config {
            auth_user: body.auth_user,
            auth_password_hash: body.auth_password_hash,
            ..config.config().clone()
        })
    })
    .await?;
    Ok(Json(json!({ "revision": revision })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenBody {
    tmdb_access_token: String,
}

pub(super) async fn post_tmdb_token(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    body: Bytes,
) -> Answer {
    caller.only(&["catalog", "metadata"])?;
    let body: TokenBody = parse(&body)?;
    let revision = change(&state, move |_, config| {
        Ok(Config {
            tmdb_access_token: body.tmdb_access_token,
            ..config.config().clone()
        })
    })
    .await?;
    Ok(Json(json!({ "revision": revision })))
}

/// Computes the next settings, writes them and then announces them, all under one lock.
/// Returns the new revision.
async fn change<F>(state: &Arc<AppState>, next: F) -> Result<u64, ApiError>
where
    F: FnOnce(&AppState, &ConfigFile) -> Result<Config, ApiError> + Send + 'static,
{
    let state = Arc::clone(state);
    let written = tokio::task::spawn_blocking(move || {
        let mut config = lock(&state.config);
        let next = next(&state, &config)?;
        config.update(next).map_err(ApiError::internal)?;
        let revision = config.revision();
        let runtime = lock(&state.runtime);
        if AuthState::of(&config, true) == AuthState::Configured {
            let _ = runtime.set_fact(ADMIN_CONFIGURED, "1");
        }
        let mut data = Map::new();
        data.insert("version".to_string(), revision.into());
        // The change is already durable; a lost announcement must not report it as failed.
        let _ = runtime.publish_event(&EventEnvelope::new(
            ulid(),
            EventType::ConfigChanged,
            "host@1",
            now_iso(),
            String::new(),
            data,
        ));
        Ok(revision)
    });
    written.await.map_err(ApiError::internal)?
}

/// Parses a body that may hold a secret: the error never quotes it.
fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|_| ApiError::bad_request("请求体字段缺失或类型不对"))
}

fn conflict(code: &'static str, detail: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, code, detail)
}
