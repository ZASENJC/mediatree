//! Checking passwords and changing the administrator's credentials.
//!
//! Every change is stored by the host first. Only then does it take effect here and is
//! success reported, so a restart never brings an old password back.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::response::Response;
use serde_json::{json, Value};

use crate::auth::CredentialCheck;
use crate::basic::{self, Credentials};
use crate::gateway::{AuthConfig, AuthPhase, AuthSnapshot, Gateway};
use crate::local::{self, AuthFailure};
use crate::platform::{CredentialMode, HostError, Saved};
use crate::throttle::{Digest, Throttle};

/// How often a write is repeated when something else changed the configuration meanwhile.
const REVISION_ATTEMPTS: usize = 3;

/// The outcome of one username and password.
enum Attempt {
    Accepted { upgrade: Option<String> },
    Rejected,
    Throttled(Duration),
}

/// Why a request is not let through.
pub(crate) enum Refusal {
    Unauthorized,
    Throttled(Duration),
}

impl Refusal {
    pub(crate) fn response(self) -> Response {
        match self {
            Self::Unauthorized => AuthFailure::Unauthorized.response(),
            Self::Throttled(wait) => local::too_many_attempts(wait),
        }
    }
}

enum CommitError {
    /// The credentials are no longer the ones the request was checked against.
    Stale,
    /// The host could not write `config.json`.
    NotSaved,
    /// The host gave no usable answer.
    Unavailable,
}

impl CommitError {
    fn response(&self) -> Response {
        match self {
            Self::NotSaved => AuthFailure::NotSaved.response(),
            Self::Stale | Self::Unavailable => local::module_unavailable("host"),
        }
    }
}

impl Gateway {
    /// `has_app_auth`: a session token, or Basic credentials.
    pub(crate) async fn app_access(
        &self,
        auth: &Arc<AuthSnapshot>,
        authorization: Option<&str>,
        address: Option<IpAddr>,
    ) -> Result<(), Refusal> {
        if !auth.state.configured() {
            return Err(Refusal::Unauthorized);
        }
        let granted = match basic::parse_authorization(authorization) {
            Credentials::Bearer(token) => auth.state.verify_session(&token, mt_auth::now_unix()),
            Credentials::Basic { username, password } => {
                match self.attempt(auth, username, password, address, true).await {
                    Attempt::Accepted { upgrade } => {
                        if let Some(hash) = upgrade {
                            self.upgrade(auth, &hash).await;
                        }
                        true
                    }
                    Attempt::Rejected => false,
                    Attempt::Throttled(wait) => return Err(Refusal::Throttled(wait)),
                }
            }
            Credentials::Malformed | Credentials::Absent => false,
        };
        granted.then_some(()).ok_or(Refusal::Unauthorized)
    }

    /// `remember` answers repeated Basic credentials from memory. A login always counts.
    async fn attempt(
        &self,
        auth: &Arc<AuthSnapshot>,
        username: String,
        password: String,
        address: Option<IpAddr>,
        remember: bool,
    ) -> Attempt {
        let digest = self
            .throttle
            .digest(auth.state.stored(), &username, &password);
        let known = digest.filter(|_| remember);
        if let Some(answer) = settled(&self.throttle, address, known) {
            return answer;
        }
        let (auth, throttle) = (Arc::clone(auth), Arc::clone(&self.throttle));
        let attempt = self.hashing(move || {
            // Requests that waited for their turn together must not each get a free guess.
            if let Some(answer) = settled(&throttle, address, known) {
                return answer;
            }
            match auth.state.verify_credentials(&username, &password) {
                CredentialCheck::Accepted { upgrade } => {
                    throttle.succeeded(address, digest);
                    Attempt::Accepted { upgrade }
                }
                CredentialCheck::Rejected => {
                    throttle.failed(address, digest);
                    Attempt::Rejected
                }
            }
        });
        attempt.await.unwrap_or(Attempt::Rejected)
    }

    /// Run `work`, which computes a password hash, when a slot is free. The slot and the
    /// failure count belong to the blocking task: a client that hangs up can neither free
    /// the slot while the hash is still being computed nor avoid being counted. If it hangs
    /// up before there is a slot, `work` never runs.
    async fn hashing<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let slots = Arc::clone(&self.password_checks);
        let slot = slots.acquire_owned().await.ok()?;
        let task = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            work()
        });
        task.await.ok()
    }

    /// Replace a legacy hash and return the credentials to sign with. A failed write does not
    /// fail the login, like in Python. `None` means somebody changed the credentials.
    async fn upgrade(&self, checked: &Arc<AuthSnapshot>, hash: &str) -> Option<Arc<AuthSnapshot>> {
        let user = checked.state.user();
        let saved = self.commit(CredentialMode::Upgrade, checked, user, hash);
        match saved.await {
            Ok(snapshot) => Some(snapshot),
            Err(CommitError::Stale) => None,
            Err(CommitError::NotSaved | CommitError::Unavailable) => {
                tracing::warn!("the legacy password hash was not upgraded");
                Some(Arc::clone(checked))
            }
        }
    }

    /// Store new credentials through the host, then put them in force.
    async fn commit(
        &self,
        mode: CredentialMode,
        checked: &AuthSnapshot,
        user: &str,
        hash: &str,
    ) -> Result<Arc<AuthSnapshot>, CommitError> {
        let _turn = self.auth_turn.lock().await;
        let host = self.host.as_ref().ok_or(CommitError::Unavailable)?;
        let mut current = self.auth.load_full();
        for _ in 0..REVISION_ATTEMPTS {
            if !current.same_account(checked) {
                return Err(CommitError::Stale);
            }
            match host
                .save_credentials(mode, current.revision, user, hash)
                .await
            {
                Ok(Saved::Yes(revision)) => {
                    let account = AuthConfig::with_hash(user, hash);
                    let next = Arc::new(AuthSnapshot::new(&account, revision));
                    self.put_in_force(Arc::clone(&next));
                    return Ok(next);
                }
                Ok(Saved::WriteFailed) => return Err(CommitError::NotSaved),
                Ok(Saved::Conflict) => {
                    let refreshed = self.refresh_auth_in_turn().await;
                    current = refreshed.map_err(unavailable_host)?;
                }
                Err(error) => {
                    // The answer may have been lost after the write. Ask what is stored.
                    if let Ok(stored) = self.refresh_auth_in_turn().await {
                        if stored.state.user() == user && stored.state.stored() == hash {
                            return Ok(stored);
                        }
                    }
                    return Err(unavailable_host(error));
                }
            }
        }
        Err(unavailable_host(HostError::Status(409)))
    }

    /// `POST /api/auth/login`.
    pub(crate) async fn login(&self, body: &Value, address: Option<IpAddr>) -> Response {
        // Two logins can race to upgrade the same legacy hash; the second checks again.
        for _ in 0..2 {
            let auth = self.auth.load_full();
            match auth.phase {
                AuthPhase::Configured => {}
                AuthPhase::Setup => return AuthFailure::NotInitialized.response(),
                phase => return unavailable(phase),
            }
            let (username, password) = (text(body, "username"), text(body, "password"));
            match self
                .attempt(&auth, username, password, address, false)
                .await
            {
                Attempt::Accepted { upgrade: None } => return session(&auth),
                Attempt::Accepted {
                    upgrade: Some(hash),
                } => {
                    if let Some(auth) = self.upgrade(&auth, &hash).await {
                        return session(&auth);
                    }
                }
                Attempt::Rejected => return AuthFailure::InvalidCredentials.response(),
                Attempt::Throttled(wait) => return local::too_many_attempts(wait),
            }
        }
        local::module_unavailable("host")
    }

    /// `POST /api/auth/setup`.
    pub(crate) async fn setup(&self, body: &Value, address: Option<IpAddr>) -> Response {
        if let Some(wait) = self.throttle.blocked(address) {
            return local::too_many_attempts(wait);
        }
        let auth = self.auth.load_full();
        let refused = match auth.phase {
            AuthPhase::Setup => None,
            AuthPhase::Configured => Some(AuthFailure::AlreadyInitialized),
            phase => return unavailable(phase),
        };
        let username = text(body, "username");
        let (username, password) = (username.trim(), text(body, "password"));
        let checked =
            refused.map_or_else(|| local::validate_new_credentials(username, &password), Err);
        if let Err(failure) = checked {
            self.throttle.failed(address, None);
            return failure.response();
        }
        let hash = self.hashing(move || mt_auth::hash_password(&password));
        let Some(hash) = hash.await else {
            return local::module_unavailable("gateway");
        };
        let saved = self.commit(CredentialMode::Setup, &auth, username, &hash);
        match saved.await {
            Ok(snapshot) => session(&snapshot),
            Err(CommitError::Stale) => match self.auth().phase {
                AuthPhase::Configured => AuthFailure::AlreadyInitialized.response(),
                phase => unavailable(phase),
            },
            Err(error) => error.response(),
        }
    }

    /// `POST /api/auth/change-password`, after the caller's session was checked. The old
    /// password is asked for as well, so a stolen session cannot lock the owner out. Not
    /// throttled: failed logins from the same address must not affect a signed-in user.
    pub(crate) async fn change_password(&self, body: &Value) -> Response {
        let auth = self.auth.load_full();
        let (username, password) = (text(body, "old_username"), text(body, "old_password"));
        let checked = Arc::clone(&auth);
        let accepted = self.hashing(move || {
            let check = checked.state.verify_credentials(&username, &password);
            check.is_accepted()
        });
        if accepted.await != Some(true) {
            return AuthFailure::InvalidCredentials.response();
        }
        let username = text(body, "new_username");
        let (username, password) = (username.trim(), text(body, "new_password"));
        if let Err(failure) = local::validate_new_credentials(username, &password) {
            return failure.response();
        }
        let hash = self.hashing(move || mt_auth::hash_password(&password));
        let Some(hash) = hash.await else {
            return local::module_unavailable("gateway");
        };
        let saved = self.commit(CredentialMode::Change, &auth, username, &hash);
        match saved.await {
            Ok(_) => local::json_response(axum::http::StatusCode::OK, &json!({ "ok": true })),
            Err(CommitError::Stale) => AuthFailure::InvalidCredentials.response(),
            Err(error) => error.response(),
        }
    }
}

/// The answer that needs no password hash, if there is one.
fn settled(
    throttle: &Throttle,
    address: Option<IpAddr>,
    digest: Option<Digest>,
) -> Option<Attempt> {
    match digest.and_then(|digest| throttle.recall(address, &digest)) {
        Some(true) => Some(Attempt::Accepted { upgrade: None }),
        Some(false) => Some(Attempt::Rejected),
        None => throttle.blocked(address).map(Attempt::Throttled),
    }
}

fn unavailable_host(error: HostError) -> CommitError {
    tracing::warn!(%error, "the credentials were not stored");
    CommitError::Unavailable
}

/// `{"token": …, "ok": true}` with a new 7-day session.
fn session(auth: &AuthSnapshot) -> Response {
    let expiry = mt_auth::now_unix() + mt_auth::TokenKind::Session.ttl_seconds();
    let token = local::nonce().and_then(|nonce| auth.state.sign_session(expiry, &nonce));
    match token {
        Some(token) => local::json_response(
            axum::http::StatusCode::OK,
            &json!({ "token": token, "ok": true }),
        ),
        None => local::module_unavailable("gateway"),
    }
}

/// The answer to login and setup while there is nothing to log in to.
fn unavailable(phase: AuthPhase) -> Response {
    match phase {
        AuthPhase::Lost => AuthFailure::AdminLost.response(),
        AuthPhase::Locked => AuthFailure::ConfigUnreadable.response(),
        AuthPhase::Unknown | AuthPhase::Setup | AuthPhase::Configured => {
            local::module_unavailable("host")
        }
    }
}

fn text(body: &Value, key: &str) -> String {
    let value = body.get(key).and_then(Value::as_str);
    value.unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests;
