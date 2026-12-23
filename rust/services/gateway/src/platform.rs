//! The gateway's side of the platform contract: it follows the host's route table and
//! account state, and asks the host to store credentials.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{from_fn_with_state, Next};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use futures_util::{Stream, StreamExt};
use mt_auth::RootKey;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::{sleep, timeout, Instant};

use crate::auth::constant_time_eq;
use crate::gateway::{AuthConfig, AuthPhase, AuthSnapshot, Gateway, GatewayConfig};
use crate::proxy::{self, UpstreamRequest};
use crate::routing::{ModuleEndpoint, ModuleState, RoutingTable};
use crate::{headers, local};

const RETRY: Duration = Duration::from_millis(500);
const CALL_LIMIT: Duration = Duration::from_secs(10);
/// How long the host may hold a route request before answering without a change.
const LONG_POLL: Duration = Duration::from_secs(25);
/// The event stream carries a heartbeat every 15 seconds.
const EVENT_SILENCE: Duration = Duration::from_secs(45);
const MAX_ANSWER: usize = 4 * 1024 * 1024;

/// Why the host gave no usable answer.
#[derive(Debug)]
pub(crate) enum HostError {
    /// No complete answer: the request may or may not have been carried out.
    NoAnswer,
    /// An answer with an unexpected status.
    Status(u16),
    /// A successful status with a body that is not what the contract says.
    Malformed,
}

impl std::fmt::Display for HostError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoAnswer => formatter.write_str("no answer from the host"),
            Self::Status(status) => write!(formatter, "the host answered {status}"),
            Self::Malformed => formatter.write_str("the host's answer has an unexpected shape"),
        }
    }
}

/// Why credentials are being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CredentialMode {
    Setup,
    Change,
    Upgrade,
}

impl CredentialMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Change => "change",
            Self::Upgrade => "upgrade",
        }
    }
}

/// The host's answer to a credential write.
pub(crate) enum Saved {
    /// On disk, with the new configuration revision.
    Yes(u64),
    /// The configuration changed since `expected_revision`.
    Conflict,
    /// The host could not write the file.
    WriteFailed,
}

/// Calls the host with the gateway's own identity.
#[derive(Clone)]
pub(crate) struct HostClient {
    socket: String,
    identity: Vec<(String, String)>,
}

impl std::fmt::Debug for HostClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HostClient")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

impl HostClient {
    pub(crate) fn new(config: &GatewayConfig) -> Option<Self> {
        Some(Self {
            socket: config.host_socket.clone()?,
            identity: headers::identity(&config.process, &config.internal_token),
        })
    }

    async fn send(
        &self,
        method: &str,
        target: String,
        body: Option<&Value>,
        limit: Option<Duration>,
    ) -> Result<(u16, Body), HostError> {
        let mut headers = self.identity.clone();
        headers.push(("host".to_owned(), "mediatree".to_owned()));
        headers.push(("connection".to_owned(), "close".to_owned()));
        let body = match body {
            Some(value) => {
                headers.push(("content-type".to_owned(), "application/json".to_owned()));
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let request = UpstreamRequest {
            method: method.to_owned(),
            target,
            headers,
        };
        let (head, stream) = proxy::forward(&self.socket, &request, body, limit)
            .await
            .map_err(|_| HostError::NoAnswer)?;
        Ok((head.status, stream.into_body()))
    }

    async fn json(
        &self,
        method: &str,
        target: String,
        body: Option<&Value>,
        limit: Duration,
    ) -> Result<Value, HostError> {
        let (status, body) = self.send(method, target, body, Some(limit)).await?;
        if status != 200 {
            return Err(HostError::Status(status));
        }
        let bytes = axum::body::to_bytes(body, MAX_ANSWER)
            .await
            .map_err(|_| HostError::NoAnswer)?;
        serde_json::from_slice(&bytes).map_err(|_| HostError::Malformed)
    }

    pub(crate) async fn save_credentials(
        &self,
        mode: CredentialMode,
        expected_revision: u64,
        user: &str,
        password_hash: &str,
    ) -> Result<Saved, HostError> {
        let request = json!({
            "mode": mode.as_str(),
            "expected_revision": expected_revision,
            "auth_user": user,
            "auth_password_hash": password_hash,
        });
        let target = "/internal/config/credentials".to_owned();
        match self.json("POST", target, Some(&request), CALL_LIMIT).await {
            Ok(answer) => answer
                .get("revision")
                .and_then(Value::as_u64)
                .map(Saved::Yes)
                .ok_or(HostError::Malformed),
            Err(HostError::Status(409)) => Ok(Saved::Conflict),
            Err(HostError::Status(500)) => Ok(Saved::WriteFailed),
            Err(error) => Err(error),
        }
    }

    /// The table, as soon as its revision differs from `known`; at once without one.
    async fn routes(&self, known: Option<u64>) -> Result<RouteTable, HostError> {
        let target = match known {
            Some(revision) => {
                let wait = LONG_POLL.as_millis();
                format!("/internal/routes?after={revision}&wait_ms={wait}")
            }
            None => "/internal/routes".to_owned(),
        };
        let answer = self
            .json("GET", target, None, LONG_POLL + CALL_LIMIT)
            .await?;
        serde_json::from_value(answer).map_err(|_| HostError::Malformed)
    }

    /// `config.changed` events, one line each. Heartbeats are empty lines.
    async fn config_events(
        &self,
        consumer: &str,
    ) -> Result<impl Stream<Item = String> + Unpin, HostError> {
        let target = format!(
            "/internal/events/subscribe?consumer={consumer}&types={}",
            EVENTS.join(",")
        );
        let (status, body) = timeout(CALL_LIMIT, self.send("GET", target, None, None))
            .await
            .map_err(|_| HostError::NoAnswer)??;
        if status != 200 {
            return Err(HostError::Status(status));
        }
        Ok(lines(body))
    }

    async fn commit_events(&self, consumer: &str, seq: u64) -> Result<(), HostError> {
        let request = json!({"consumer": consumer, "types": EVENTS, "seq": seq});
        let target = "/internal/events/commit".to_owned();
        let (status, _) = self
            .send("POST", target, Some(&request), Some(CALL_LIMIT))
            .await?;
        match status {
            200..=299 => Ok(()),
            status => Err(HostError::Status(status)),
        }
    }
}

const DATABASE_RESTORED: &str = "database.restored";
const EVENTS: [&str; 2] = ["config.changed", DATABASE_RESTORED];

#[derive(Deserialize)]
struct RouteTable {
    revision: u64,
    modules: Vec<ReportedModule>,
}

#[derive(Deserialize)]
struct ReportedModule {
    id: String,
    generation: u64,
    state: String,
    #[serde(default)]
    socket: Option<String>,
}

impl RouteTable {
    fn into_routes(self, root: &RootKey) -> RoutingTable {
        RoutingTable::with_modules(self.modules.into_iter().map(|module| {
            // Storaged checks who is calling, so it gets the gateway's own token.
            let token =
                (module.id != "storaged").then(|| root.token(&module.id, module.generation));
            let socket = module.socket.unwrap_or_default();
            ModuleEndpoint {
                state: if socket.is_empty() {
                    ModuleState::Unavailable
                } else {
                    ModuleState::parse(&module.state)
                },
                id: module.id,
                gen: module.generation,
                socket,
                token,
            }
        }))
    }
}

/// The probes the host sends over the gateway's own Unix socket.
pub fn internal_router(gateway: Arc<Gateway>) -> Router {
    Router::new()
        .route("/internal/health", get(|| async { answer(true) }))
        .route(
            "/internal/ready",
            get(|State(gateway): State<Arc<Gateway>>| async move { answer(gateway.ready()) }),
        )
        .layer(from_fn_with_state(Arc::clone(&gateway), own_token_only))
        .with_state(gateway)
}

fn answer(ok: bool) -> Response {
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    local::json_response(status, &json!({ "ok": ok }))
}

async fn own_token_only(
    State(gateway): State<Arc<Gateway>>,
    request: Request,
    next: Next,
) -> Response {
    let presented = request.headers().get(headers::INTERNAL_TOKEN);
    let own = gateway.config.internal_token.as_bytes();
    if presented.is_some_and(|token| constant_time_eq(token.as_bytes(), own)) {
        next.run(request).await
    } else {
        local::AuthFailure::Unauthorized.response()
    }
}

/// Follow the host until the process ends.
pub async fn follow_host(gateway: Arc<Gateway>, root: RootKey) {
    let Some(host) = gateway.host.clone() else {
        return;
    };
    tokio::join!(
        follow_routes(&gateway, &host, &root),
        follow_config(&gateway, &host)
    );
}

async fn follow_routes(gateway: &Gateway, host: &HostClient, root: &RootKey) {
    // `None` until the host has answered, and again after it went away: a restarted host
    // counts its revisions from zero.
    let mut known = None;
    let mut failing = false;
    loop {
        let asked = Instant::now();
        match host.routes(known).await {
            Ok(table) => {
                if std::mem::take(&mut failing) {
                    tracing::info!("route updates from the host resumed");
                }
                if known.replace(table.revision) != Some(table.revision) {
                    gateway.set_routes(table.into_routes(root));
                } else if asked.elapsed() < RETRY {
                    // A host that answers at once without news must not make this spin.
                    sleep(RETRY).await;
                }
            }
            Err(error) => {
                known = None;
                if !std::mem::replace(&mut failing, true) {
                    tracing::warn!(%error, "no route updates from the host; keeping the last table");
                }
                sleep(RETRY).await;
            }
        }
    }
}

async fn follow_config(gateway: &Gateway, host: &HostClient) {
    // Without the generation: the next gateway continues from the same position.
    let consumer = gateway
        .config
        .process
        .split('@')
        .next()
        .unwrap_or("gateway");
    let mut failing = false;
    loop {
        // Subscribe first, so that a change between the two calls is not missed.
        let events = host.config_events(consumer).await;
        let refreshed = gateway.refresh_auth().await;
        if let Some(error) = events.as_ref().err().or(refreshed.as_ref().err()) {
            if !std::mem::replace(&mut failing, true) {
                tracing::warn!(%error, "cannot follow the account state on the host");
            }
        } else if std::mem::take(&mut failing) {
            tracing::info!("account state updates from the host resumed");
        }
        if let Ok(events) = events {
            follow_events(gateway, host, consumer, events).await;
        }
        sleep(RETRY).await;
    }
}

async fn follow_events(
    gateway: &Gateway,
    host: &HostClient,
    consumer: &str,
    mut events: impl Stream<Item = String> + Unpin,
) {
    while let Ok(Some(line)) = timeout(EVENT_SILENCE, events.next()).await {
        if line.trim().is_empty() {
            continue;
        }
        if gateway.refresh_auth().await.is_err() {
            // Not committed: the reconnect delivers it again.
            return;
        }
        let event: Value = serde_json::from_str(&line).unwrap_or_default();
        if event["type"] == DATABASE_RESTORED {
            gateway.damage.restored();
        }
        if let Some(seq) = event["seq"].as_u64() {
            if let Err(error) = host.commit_events(consumer, seq).await {
                tracing::debug!(%error, seq, "cannot commit the event position");
            }
        }
    }
}

fn lines(body: Body) -> impl Stream<Item = String> + Unpin {
    let state = (body.into_data_stream(), Vec::<u8>::new());
    Box::pin(futures_util::stream::unfold(
        state,
        |(mut chunks, mut buffer)| async move {
            loop {
                if let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<u8> = buffer.drain(..=end).collect();
                    let line = String::from_utf8_lossy(&line).into_owned();
                    return Some((line, (chunks, buffer)));
                }
                if buffer.len() > MAX_ANSWER {
                    return None;
                }
                buffer.extend_from_slice(&chunks.next().await?.ok()?);
            }
        },
    ))
}

impl Gateway {
    /// Read the account state from the host and put it in force.
    pub(crate) async fn refresh_auth(&self) -> Result<(), HostError> {
        let _turn = self.auth_turn.lock().await;
        self.refresh_auth_in_turn().await.map(|_| ())
    }

    /// The caller holds `auth_turn`.
    pub(crate) async fn refresh_auth_in_turn(&self) -> Result<Arc<AuthSnapshot>, HostError> {
        let host = self.host.as_ref().ok_or(HostError::NoAnswer)?;
        let target = "/internal/config".to_owned();
        let answer = host.json("GET", target, None, CALL_LIMIT).await?;
        let next = snapshot(&answer, &self.config.environment_admin).ok_or(HostError::Malformed)?;
        let current = self.auth.load_full();
        if current.same_account(&next) && current.revision == next.revision {
            return Ok(current);
        }
        if current.phase != next.phase {
            tracing::info!(state = ?next.phase, "account state");
        }
        let next = Arc::new(next);
        self.put_in_force(Arc::clone(&next));
        Ok(next)
    }
}

fn snapshot(answer: &Value, environment: &AuthConfig) -> Option<AuthSnapshot> {
    let revision = answer.get("revision")?.as_u64()?;
    let stored = |key: &str| {
        let value = answer.get("config").and_then(|config| config.get(key));
        value.and_then(Value::as_str).unwrap_or_default().to_owned()
    };
    let account = match answer.get("auth_state")?.as_str()? {
        "configured" => AuthConfig::with_hash(stored("auth_user"), stored("auth_password_hash")),
        "env" => {
            // Python lets a stored username override AUTH_USER.
            let user = Some(stored("auth_user")).filter(|user| !user.is_empty());
            AuthConfig {
                user: user.unwrap_or_else(|| environment.user.clone()),
                ..environment.clone()
            }
        }
        "setup" => {
            return Some(AuthSnapshot::without_administrator(
                AuthPhase::Setup,
                revision,
            ))
        }
        "lost" => {
            return Some(AuthSnapshot::without_administrator(
                AuthPhase::Lost,
                revision,
            ))
        }
        "locked" => {
            return Some(AuthSnapshot::without_administrator(
                AuthPhase::Locked,
                revision,
            ))
        }
        _ => return None,
    };
    // An administrator the gateway cannot check must not look like a new instance.
    let snapshot = AuthSnapshot::new(&account, revision);
    snapshot.state.configured().then_some(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(answer: Value) -> Option<AuthSnapshot> {
        let environment = AuthConfig {
            user: "env-admin".to_owned(),
            password: "env-password".to_owned(),
            ..AuthConfig::default()
        };
        snapshot(&answer, &environment)
    }

    #[test]
    fn the_five_account_states() {
        let configured = read(json!({
            "revision": 4, "auth_state": "configured",
            "config": {"auth_user": "admin", "auth_password_hash": "pbkdf2:aa:bb"},
        }))
        .unwrap();
        assert_eq!(configured.phase, AuthPhase::Configured);
        assert_eq!((configured.revision, configured.state.user()), (4, "admin"));
        for (state, phase) in [
            ("setup", AuthPhase::Setup),
            ("lost", AuthPhase::Lost),
            ("locked", AuthPhase::Locked),
        ] {
            // Even with leftovers in the file, only the host's verdict counts.
            let snapshot = read(json!({
                "revision": 1, "auth_state": state,
                "config": {"auth_user": "admin", "auth_password_hash": "x"},
            }))
            .unwrap();
            assert_eq!(snapshot.phase, phase);
            assert!(!snapshot.state.configured());
        }
    }

    #[test]
    fn a_preconfigured_administrator_uses_the_environment_password() {
        let plain = read(json!({"revision": 0, "auth_state": "env", "config": {}})).unwrap();
        assert!(plain
            .state
            .verify_credentials("env-admin", "env-password")
            .is_accepted());
        let renamed = read(json!({
            "revision": 0, "auth_state": "env", "config": {"auth_user": "stored"},
        }))
        .unwrap();
        assert!(renamed
            .state
            .verify_credentials("stored", "env-password")
            .is_accepted());
    }

    #[test]
    fn an_answer_that_cannot_be_checked_never_becomes_a_new_instance() {
        for answer in [
            json!({}),
            json!({"revision": 1}),
            json!({"revision": 1, "auth_state": "surprise"}),
            json!({"auth_state": "setup"}),
            json!({"revision": 1, "auth_state": "configured", "config": {"auth_user": "a"}}),
        ] {
            assert!(read(answer.clone()).is_none(), "{answer}");
        }
    }

    #[test]
    fn modules_get_the_token_of_their_generation() {
        let root = RootKey::new([7; 32]);
        let table: RouteTable = serde_json::from_value(json!({"revision": 2, "modules": [
            {"id": "catalog", "generation": 3, "state": "ready", "socket": "/c", "routes": []},
            {"id": "storaged", "generation": 1, "state": "ready", "socket": "/s"},
            {"id": "scan", "generation": 1, "state": "ready", "socket": null},
        ]}))
        .unwrap();
        let routes = table.into_routes(&root);
        let catalog = routes.module("catalog").unwrap();
        assert_eq!(catalog.token, Some(root.token("catalog", 3)));
        assert_eq!(routes.module("storaged").unwrap().token, None);
        assert_eq!(
            routes.module("scan").unwrap().state,
            ModuleState::Unavailable
        );
    }

    #[tokio::test]
    async fn event_lines_are_split_across_frames() {
        let frames = ["{\"seq\"", ":1}\n\n{\"se", "q\":2}\n", "cut off"];
        let body = Body::from_stream(futures_util::stream::iter(
            frames.map(Ok::<_, std::convert::Infallible>),
        ));
        let lines: Vec<String> = lines(body).collect().await;
        assert_eq!(lines, ["{\"seq\":1}\n", "\n", "{\"seq\":2}\n"]);
    }
}
