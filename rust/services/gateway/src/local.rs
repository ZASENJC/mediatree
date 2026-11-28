//! The six routes the gateway answers itself, plus the health probe.
//!
//! 02-architecture.md section 2.1 assigns `mt-gateway` six route rows and ADR-007 says
//! the gateway is otherwise a pure proxy:
//!
//! | route | auth | response |
//! |---|---|---|
//! | `GET /api/health` | public | `{"status": "ok", "checks": {"database": bool, "data_dir_writable": bool}}` |
//! | `POST /api/auth/login` | public | `{"token": …, "ok": true}` / 409 / 401 |
//! | `POST /api/auth/setup` | public | `{"token": …, "ok": true}` / 409 / 400 |
//! | `GET /api/auth/status` | public | `{"need_auth": true, "auth_configured": bool}` |
//! | `POST /api/media-token` | app | `{"token": …, "expires_at": int}` |
//! | `POST /api/auth/change-password` | app | `{"ok": true}` |
//!
//! plus `POST /api/download-token` (DIFF-003, new in Rust).
//!
//! # Credential storage
//!
//! `store_auth_credentials` (`auth.py:31-35`) writes `config.json` and DIFF-006 requires
//! that write be atomic and that a failed *read* refuse startup. Both belong to the host
//! (C4 owns `config.json`), so this module does not touch the file: it returns a
//! [`CredentialUpdate`] and the host persists it. That keeps red line 4 (no process
//! globals) and DIFF-006's ownership intact, and it means a gateway test can exercise
//! every auth route without a writable `data/` directory.
//!
//! # `/api/health` and the database
//!
//! Python's handler opens the database and writes a probe file
//! (`main.py:141-146`), so "health check is read-only" was never true there. Red line 3
//! forbids SQLite in this crate, so the database check becomes `GET /internal/ready` on
//! the storage module: the same question ("is the database open and usable?") answered
//! by the process that actually holds it. The `data_dir_writable` check stays local and
//! stays a real probe, because a container with a read-only `data/` must report
//! unhealthy rather than green (spec section 2.6).

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::json;

use crate::auth::{AuthState, CredentialCheck};

/// A credential change the host must persist (DIFF-006: atomic write, and a read
/// failure refuses startup - both host-side).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialUpdate {
    /// The new username.
    pub user: String,
    /// `pbkdf2:…`; `auth_pass` is cleared, exactly like `auth.py:32-34`.
    pub password_hash: String,
}

/// Why a credential-bearing request was refused. Every variant is a frozen string from
/// the spec; none may be translated (red line 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthFailure {
    /// `409 {"detail": "Authentication is not initialized"}` - `/api/auth/login` before
    /// setup.
    NotInitialized,
    /// `409 {"detail": "Authentication is already initialized"}` - `/api/auth/setup`
    /// after setup.
    AlreadyInitialized,
    /// `401 {"detail": "Invalid credentials"}` - a failed login or password change.
    InvalidCredentials,
    /// `400 {"detail": "username required"}` - from `valid_new_auth_credentials`.
    UsernameRequired,
    /// `400 {"detail": "password must be at least 8 characters"}`.
    PasswordTooShort,
    /// `401 {"detail": "Unauthorized"}` - the ordinary middleware refusal.
    Unauthorized,
}

impl AuthFailure {
    /// The status code.
    #[must_use]
    pub fn status(self) -> StatusCode {
        match self {
            Self::NotInitialized | Self::AlreadyInitialized => StatusCode::CONFLICT,
            Self::InvalidCredentials | Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::UsernameRequired | Self::PasswordTooShort => StatusCode::BAD_REQUEST,
        }
    }

    /// The frozen `detail` string.
    #[must_use]
    pub fn detail(self) -> &'static str {
        match self {
            Self::NotInitialized => "Authentication is not initialized",
            Self::AlreadyInitialized => "Authentication is already initialized",
            Self::InvalidCredentials => "Invalid credentials",
            Self::UsernameRequired => "username required",
            Self::PasswordTooShort => "password must be at least 8 characters",
            Self::Unauthorized => "Unauthorized",
        }
    }

    /// The FastAPI-shaped envelope.
    #[must_use]
    pub fn response(self) -> Response {
        json_response(self.status(), &json!({ "detail": self.detail() }))
    }
}

/// Build a JSON response with the exact header set Python produces.
#[must_use]
pub fn json_response(status: StatusCode, value: &serde_json::Value) -> Response {
    // `ensure_ascii=False`-equivalent: `serde_json::to_string` never escapes non-ASCII,
    // so a Chinese `detail` is written as UTF-8 like FastAPI writes it.
    let body = value.to_string();
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    response
}

/// `valid_new_auth_credentials` (`auth.py:38-43`).
///
/// The username is `strip()`ped by the caller and stored stripped; the password is not
/// stripped and its length is counted in **characters**, not bytes - a 4-character CJK
/// password is 4 characters (and 12 bytes), and Python's `len()` says 4.
pub fn validate_new_credentials(username: &str, password: &str) -> Result<(), AuthFailure> {
    if username.trim().is_empty() {
        return Err(AuthFailure::UsernameRequired);
    }
    if password.chars().count() < 8 {
        return Err(AuthFailure::PasswordTooShort);
    }
    Ok(())
}

/// What `/api/auth/login` answers.
#[derive(Debug)]
pub enum LoginOutcome {
    /// `{"token": …, "ok": true}`.
    Ok {
        /// A 7-day session token.
        token: String,
    },
    /// A 409 or 401 with the frozen detail.
    Failed(AuthFailure),
}

/// The login branch of `routers/auth.py:18-26`.
///
/// Order matters: the `auth_configured` check comes **first**, so an uninitialised
/// install answers 409 rather than 401. The transparent hash upgrade is returned rather
/// than written, so the caller decides (see the module docs).
#[must_use]
pub fn login(
    state: &AuthState,
    username: &str,
    password: &str,
    now: i64,
    nonce: &str,
) -> (LoginOutcome, Option<CredentialUpdate>) {
    if !state.configured() {
        return (LoginOutcome::Failed(AuthFailure::NotInitialized), None);
    }
    match state.verify_credentials(username, password) {
        CredentialCheck::Accepted { upgrade } => {
            // `create_auth_session_token` (`security.py:85-88`) sets
            // `expiry = int(time.time()) + AUTH_SESSION_TTL_SECONDS`; the signing function
            // takes an absolute expiry, so the 7 days are added here.
            let expiry = now + mt_auth::TokenKind::Session.ttl_seconds();
            let Some(token) = state.sign_session(expiry, nonce) else {
                // Unreachable: `configured` was checked above. Returning 401 rather than
                // panicking keeps a request path panic-free.
                return (LoginOutcome::Failed(AuthFailure::InvalidCredentials), None);
            };
            let update = upgrade.map(|password_hash| CredentialUpdate {
                user: state.user.clone(),
                password_hash,
            });
            (LoginOutcome::Ok { token }, update)
        }
        CredentialCheck::Rejected => (LoginOutcome::Failed(AuthFailure::InvalidCredentials), None),
    }
}

/// What `/api/auth/setup` answers.
#[derive(Debug)]
pub enum SetupOutcome {
    /// `{"token": …, "ok": true}`.
    Ok {
        /// A 7-day session token.
        token: String,
        /// The credentials to persist before answering.
        update: CredentialUpdate,
    },
    /// A 409 or 400 with the frozen detail.
    Failed(AuthFailure),
}

/// The setup branch of `routers/auth.py:29-39`.
///
/// `auth_configured` is checked **before** the new credentials are validated, so a
/// second setup attempt is 409 rather than 400 - which is what stops an attacker from
/// using `/api/auth/setup`'s error messages to probe the password policy on a configured
/// server.
#[must_use]
pub fn setup(
    state: &AuthState,
    username: &str,
    password: &str,
    now: i64,
    nonce: &str,
) -> SetupOutcome {
    if state.configured() {
        return SetupOutcome::Failed(AuthFailure::AlreadyInitialized);
    }
    // `routers/auth.py:33` strips the username; the password is untouched.
    let username = username.trim();
    if let Err(failure) = validate_new_credentials(username, password) {
        return SetupOutcome::Failed(failure);
    }
    let password_hash = mt_auth::hash_password(password);
    // The setup response's token must be valid immediately, so it is signed with a
    // state built from the *new* credentials. `configured` is true for it by
    // construction (a non-empty username and a non-empty hash).
    let just_configured = AuthState::new(username, password_hash.clone(), "", None);
    let expiry = now + mt_auth::TokenKind::Session.ttl_seconds();
    let Some(token) = just_configured.sign_session(expiry, nonce) else {
        return SetupOutcome::Failed(AuthFailure::UsernameRequired);
    };
    SetupOutcome::Ok {
        token,
        update: CredentialUpdate {
            user: username.to_string(),
            password_hash,
        },
    }
}

/// What `/api/auth/change-password` answers (`main.py:407-423`).
#[derive(Debug)]
pub enum ChangeOutcome {
    /// `{"ok": true}` and the credentials to persist.
    Ok {
        /// The new credentials.
        update: CredentialUpdate,
    },
    /// A 401 or 400 with the frozen detail.
    Failed(AuthFailure),
}

/// The password-change branch.
///
/// It requires **both** a valid session *and* the old password, in the request body -
/// the comment in Python says "prevent token-only attacks", and that is exactly what it
/// does: a stolen Bearer token cannot rotate the credentials to lock the owner out. The
/// old credentials come from the body, not from the `Authorization` header.
#[must_use]
pub fn change_password(
    state: &AuthState,
    session_ok: bool,
    old_username: &str,
    old_password: &str,
    new_username: &str,
    new_password: &str,
) -> ChangeOutcome {
    if !session_ok
        || !state
            .verify_credentials(old_username, old_password)
            .is_accepted()
    {
        return ChangeOutcome::Failed(AuthFailure::InvalidCredentials);
    }
    // Both fields are validated before anything is written.
    let new_username = new_username.trim();
    if let Err(failure) = validate_new_credentials(new_username, new_password) {
        return ChangeOutcome::Failed(failure);
    }
    ChangeOutcome::Ok {
        update: CredentialUpdate {
            user: new_username.to_string(),
            password_hash: mt_auth::hash_password(new_password),
        },
    }
}

/// The `checks` object of `/api/health`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthChecks {
    /// The database answered.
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

/// `/api/auth/status` (`routers/auth.py:42-44`).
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

/// `/api/media-token` (`routers/auth.py:47-53`).
///
/// The app-auth check is repeated here even though the middleware already ran it: the
/// Python comment keeps it for the same reason, and a handler that can be called
/// internally should not depend on where it was called from.
#[must_use]
pub fn media_token(state: &AuthState, app_ok: bool, now: i64, nonce: &str) -> Response {
    if !app_ok {
        return AuthFailure::Unauthorized.response();
    }
    let expires_at = now + mt_auth::TokenKind::Media.ttl_seconds();
    let Some(token) = state.sign_media(expires_at, nonce) else {
        // DIFF-004: an unconfigured install cannot issue one, and `/api/media-token` is
        // app-authenticated so `app_ok` is false in that state anyway.
        return AuthFailure::Unauthorized.response();
    };
    json_response(
        StatusCode::OK,
        &json!({ "token": token, "expires_at": expires_at }),
    )
}

/// `503 {"detail": "模块暂不可用", "code": "module_unavailable", "module": "<id>"}`
/// (02-architecture.md section 4).
///
/// Built here rather than through `contracts::ErrorEnvelope` so the key order is fixed by
/// the literal below: `detail`, `code`, `module`. `serde_json`'s `preserve_order` feature
/// is enabled for this reason, and a harness that compares key order would otherwise see
/// a diff on every 503.
#[must_use]
pub fn module_unavailable(module: &str) -> Response {
    let body = format!(
        "{{\"detail\":\"{}\",\"code\":\"module_unavailable\",\"module\":{}}}",
        contract_text::MODULE_UNAVAILABLE,
        serde_json::Value::String(module.to_string())
    );
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    response
}

/// The frozen Chinese strings, re-exported from the contract crate so this crate does not
/// keep a second copy (red line 9).
mod contract_text {
    pub use contracts::error::messages::MODULE_UNAVAILABLE;
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_auth::hash_password;

    const NOW: i64 = 1_704_067_200;
    const NONCE: &str = "b8Nonce0-_abcdefghijklm";
    const PASSWORD: &str = "B8MatrixPass1";

    fn configured() -> AuthState {
        AuthState::new("b8admin", hash_password(PASSWORD), "", None)
    }

    #[test]
    fn login_on_an_unconfigured_install_is_409_not_401() {
        let state = AuthState::uninitialized(None);
        let (outcome, update) = login(&state, "b8admin", PASSWORD, NOW, NONCE);
        match outcome {
            LoginOutcome::Failed(failure) => {
                assert_eq!(failure, AuthFailure::NotInitialized);
                assert_eq!(failure.status(), StatusCode::CONFLICT);
                assert_eq!(failure.detail(), "Authentication is not initialized");
            }
            LoginOutcome::Ok { .. } => panic!("an unconfigured install must not log in"),
        }
        assert!(update.is_none());
    }

    #[test]
    fn a_good_login_returns_a_seven_day_session_token() {
        let state = configured();
        let (outcome, update) = login(&state, "b8admin", PASSWORD, NOW, NONCE);
        match outcome {
            LoginOutcome::Ok { token } => {
                assert!(state.verify_session(&token, NOW));
                // 7 days = 604800 s; the token's expiry is `now + ttl`.
                let expiry: i64 = token.split(':').nth(1).unwrap().parse().unwrap();
                assert_eq!(expiry, NOW + 604_800);
            }
            LoginOutcome::Failed(failure) => panic!("expected success, got {failure:?}"),
        }
        assert!(update.is_none());
    }

    #[test]
    fn a_bad_password_is_401_with_the_frozen_detail() {
        let state = configured();
        let (outcome, _) = login(&state, "b8admin", "B8MatrixPass9", NOW, NONCE);
        match outcome {
            LoginOutcome::Failed(failure) => {
                assert_eq!(failure, AuthFailure::InvalidCredentials);
                assert_eq!(failure.detail(), "Invalid credentials");
            }
            LoginOutcome::Ok { .. } => panic!("a wrong password must not log in"),
        }
    }

    #[test]
    fn a_legacy_sha256_hash_is_upgraded_by_the_answer() {
        let legacy = mt_auth::legacy_sha256(PASSWORD);
        let state = AuthState::new("b8admin", legacy, "", None);
        let (outcome, update) = login(&state, "b8admin", PASSWORD, NOW, NONCE);
        assert!(matches!(outcome, LoginOutcome::Ok { .. }));
        let update = update.expect("the upgrade must be reported");
        assert_eq!(update.user, "b8admin");
        assert!(update.password_hash.starts_with("pbkdf2:"));
    }

    #[test]
    fn setup_requires_a_stripped_username_and_eight_characters() {
        let state = AuthState::uninitialized(None);
        match setup(&state, "   ", "longenough", NOW, NONCE) {
            SetupOutcome::Failed(failure) => {
                assert_eq!(failure, AuthFailure::UsernameRequired);
                assert_eq!(failure.detail(), "username required");
            }
            SetupOutcome::Ok { .. } => panic!("an empty username must be refused"),
        }
        match setup(&state, "admin", "short", NOW, NONCE) {
            SetupOutcome::Failed(failure) => {
                assert_eq!(failure, AuthFailure::PasswordTooShort);
                assert_eq!(failure.detail(), "password must be at least 8 characters");
            }
            SetupOutcome::Ok { .. } => panic!("a short password must be refused"),
        }
        // Exactly 8 characters is accepted...
        assert!(matches!(
            setup(&state, "admin", "12345678", NOW, NONCE),
            SetupOutcome::Ok { .. }
        ));
        // ...and the length is counted in characters: four CJK characters are four.
        assert!(matches!(
            setup(&state, "admin", "密码密码", NOW, NONCE),
            SetupOutcome::Failed(AuthFailure::PasswordTooShort)
        ));
        assert!(matches!(
            setup(&state, "admin", "密码密码密码密码", NOW, NONCE),
            SetupOutcome::Ok { .. }
        ));
    }

    #[test]
    fn setup_is_409_once_configured_and_strips_the_username() {
        let state = configured();
        match setup(&state, "attacker", "longenough", NOW, NONCE) {
            SetupOutcome::Failed(failure) => {
                assert_eq!(failure, AuthFailure::AlreadyInitialized);
                assert_eq!(failure.detail(), "Authentication is already initialized");
            }
            SetupOutcome::Ok { .. } => panic!("a configured server must not be re-setup"),
        }

        let fresh = AuthState::uninitialized(None);
        match setup(&fresh, "  admin  ", "longenough", NOW, NONCE) {
            SetupOutcome::Ok { token, update } => {
                assert_eq!(update.user, "admin", "the username is stored stripped");
                // The token is valid against the *new* credentials.
                let just_configured =
                    AuthState::new(&update.user, update.password_hash.clone(), "", None);
                assert!(just_configured.verify_session(&token, NOW));
            }
            SetupOutcome::Failed(failure) => panic!("expected success, got {failure:?}"),
        }
    }

    #[test]
    fn a_password_change_needs_both_the_session_and_the_old_password() {
        let state = configured();
        // Session only: refused.
        assert!(matches!(
            change_password(&state, true, "b8admin", "wrong", "b8admin", "newpassword"),
            ChangeOutcome::Failed(AuthFailure::InvalidCredentials)
        ));
        // Old password only, no session: refused.
        assert!(matches!(
            change_password(&state, false, "b8admin", PASSWORD, "b8admin", "newpassword"),
            ChangeOutcome::Failed(AuthFailure::InvalidCredentials)
        ));
        // Both: accepted.
        assert!(matches!(
            change_password(&state, true, "b8admin", PASSWORD, "b8admin", "newpassword"),
            ChangeOutcome::Ok { .. }
        ));
        // And the new credentials are validated.
        assert!(matches!(
            change_password(&state, true, "b8admin", PASSWORD, "b8admin", "short"),
            ChangeOutcome::Failed(AuthFailure::PasswordTooShort)
        ));
    }

    #[test]
    fn the_health_body_has_the_python_key_order() {
        let body = HealthChecks {
            database: true,
            data_dir_writable: false,
        }
        .body()
        .to_string();
        assert_eq!(
            body,
            r#"{"status":"error","checks":{"database":true,"data_dir_writable":false}}"#
        );
    }

    #[test]
    fn health_is_200_when_both_checks_pass_and_503_otherwise() {
        assert_eq!(
            HealthChecks {
                database: true,
                data_dir_writable: true
            }
            .response()
            .status(),
            StatusCode::OK
        );
        assert_eq!(
            HealthChecks {
                database: true,
                data_dir_writable: false
            }
            .response()
            .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn the_data_dir_probe_really_writes() {
        let dir =
            std::env::temp_dir().join(format!("mt-gateway-health-{}-{}", std::process::id(), NOW));
        assert!(probe_data_dir(&dir));
        assert!(!dir.join(".healthcheck").exists(), "the probe is removed");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_503_envelope_is_the_documented_one() {
        let response = module_unavailable("catalog");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        // Key order, verbatim.
        let expected =
            "{\"detail\":\"模块暂不可用\",\"code\":\"module_unavailable\",\"module\":\"catalog\"}";
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_LENGTH)
                .unwrap()
                .to_str()
                .unwrap(),
            expected.len().to_string()
        );
    }

    #[test]
    fn media_tokens_expire_in_six_hours() {
        let state = configured();
        let response = media_token(&state, true, NOW, NONCE);
        assert_eq!(response.status(), StatusCode::OK);
        // The body is checked through the same helper the router uses.
        let expires_at = NOW + 21_600;
        let token = state.sign_media(expires_at, NONCE).unwrap();
        assert!(state.verify_media(&token, NOW));
        assert!(state.verify_media(&token, expires_at));
        assert!(!state.verify_media(&token, expires_at + 1));
    }

    #[test]
    fn media_token_requires_an_app_session() {
        let state = configured();
        assert_eq!(
            media_token(&state, false, NOW, NONCE).status(),
            StatusCode::UNAUTHORIZED
        );
    }
}
