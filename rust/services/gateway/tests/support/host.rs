//! A host that speaks CCR-009 to the gateway: identity, routes, configuration, events.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use mt_auth::RootKey;
use serde_json::{json, Value};
use tokio::sync::watch;

pub const ROOT: [u8; 32] = [0x5a; 32];

pub fn root_key() -> RootKey {
    RootKey::new(ROOT)
}

pub fn root_hex() -> String {
    ROOT.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// How the stub treats a credential write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disk {
    Works,
    Full,
    /// Stored, but the connection breaks before the answer.
    AnswerLost,
}

#[derive(Debug, Clone)]
pub struct Stored {
    pub revision: u64,
    pub auth_state: &'static str,
    pub user: String,
    pub hash: String,
    pub disk: Disk,
    /// Modules as published in `/internal/routes`.
    pub modules: Vec<Value>,
    /// `mode` of every credential write that reached the disk.
    pub writes: Vec<String>,
    /// `type` of the latest event.
    pub event: &'static str,
    /// Highest committed event position.
    pub committed: u64,
    /// Requests under `/internal` with a wrong identity.
    pub rejected: usize,
}

#[derive(Debug)]
pub struct StubHost {
    pub socket: PathBuf,
    shared: Arc<Shared>,
    server: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[derive(Debug)]
struct Shared {
    stored: Mutex<Stored>,
    routes: watch::Sender<u64>,
    events: watch::Sender<u64>,
}

impl StubHost {
    /// Listen on `<directory>/host.sock` with this account state.
    pub fn start(directory: &Path, auth_state: &'static str) -> Self {
        let host = Self {
            socket: directory.join("host.sock"),
            shared: Arc::new(Shared {
                stored: Mutex::new(Stored {
                    revision: 1,
                    auth_state,
                    user: String::new(),
                    hash: String::new(),
                    disk: Disk::Works,
                    modules: Vec::new(),
                    writes: Vec::new(),
                    event: "config.changed",
                    committed: 0,
                    rejected: 0,
                }),
                routes: watch::Sender::new(0),
                events: watch::Sender::new(0),
            }),
            server: Mutex::new(None),
        };
        host.listen();
        host
    }

    pub fn listen(&self) {
        let _ = std::fs::remove_file(&self.socket);
        let listener = tokio::net::UnixListener::bind(&self.socket).expect("bind the host");
        let router = router(Arc::clone(&self.shared));
        let server = tokio::spawn(async move {
            // Aborting the task drops the listener. Open connections end with their request.
            let _ = axum::serve(listener, router).await;
        });
        *self.server.lock().unwrap() = Some(server);
    }

    /// Stop answering, like a crashed host.
    pub fn stop(&self) {
        if let Some(server) = self.server.lock().unwrap().take() {
            server.abort();
        }
        let _ = std::fs::remove_file(&self.socket);
        // Waiting long polls return and find nobody to ask again.
        self.shared.routes.send_modify(|revision| *revision += 1);
    }

    pub fn stored(&self) -> MutexGuard<'_, Stored> {
        self.shared.lock()
    }

    /// Change the configuration like a restored backup would.
    pub fn configure(&self, change: impl FnOnce(&mut Stored)) {
        {
            let mut stored = self.stored();
            change(&mut stored);
            stored.revision += 1;
            stored.event = "config.changed";
        }
        self.shared.events.send_modify(|seq| *seq += 1);
    }

    /// Say that a backup has replaced the database.
    pub fn database_restored(&self) {
        self.stored().event = "database.restored";
        self.shared.events.send_modify(|seq| *seq += 1);
    }

    /// Publish a module, replacing its previous entry.
    pub fn publish(&self, id: &str, generation: u64, state: &str, socket: &Path) {
        let modules = &mut self.stored().modules;
        modules.retain(|module| module["id"] != id);
        modules.push(json!({
            "id": id, "generation": generation, "state": state, "socket": socket, "routes": [],
        }));
        self.shared.routes.send_modify(|revision| *revision += 1);
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Stored> {
        self.stored.lock().unwrap()
    }

    fn is_gateway(&self, headers: &HeaderMap) -> bool {
        let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
        let known = text("x-mt-module").and_then(|caller| {
            let generation = caller.strip_prefix("gateway@")?.parse().ok()?;
            Some(root_key().token("gateway", generation))
        });
        let valid = known.is_some() && known.as_deref() == text("x-mt-internal-token");
        if !valid {
            self.lock().rejected += 1;
        }
        valid
    }
}

type Host = State<Arc<Shared>>;

fn router(shared: Arc<Shared>) -> Router {
    let identity = axum::middleware::from_fn_with_state(
        Arc::clone(&shared),
        |State(shared): Host, request: Request, next: axum::middleware::Next| async move {
            if shared.is_gateway(request.headers()) {
                next.run(request).await
            } else {
                StatusCode::UNAUTHORIZED.into_response()
            }
        },
    );
    Router::new()
        .route("/internal/routes", get(routes))
        .route("/internal/config", get(config))
        .route("/internal/config/credentials", post(credentials))
        .route("/internal/events/subscribe", get(subscribe))
        .route("/internal/events/commit", post(commit))
        .route("/api/events", get(ui_events))
        .fallback(echo)
        .layer(identity)
        .with_state(shared)
}

#[derive(serde::Deserialize)]
struct Poll {
    #[serde(default)]
    after: u64,
    #[serde(default)]
    wait_ms: u64,
}

async fn routes(State(host): Host, Query(poll): Query<Poll>) -> Json<Value> {
    let mut revision = host.routes.subscribe();
    let changed = revision.wait_for(|revision| *revision != poll.after);
    let _ = tokio::time::timeout(Duration::from_millis(poll.wait_ms), changed).await;
    // Read first: a change in between is then reported again instead of being missed.
    let revision = *host.routes.borrow();
    let modules = host.lock().modules.clone();
    Json(json!({ "revision": revision, "modules": modules }))
}

async fn config(State(host): Host) -> Json<Value> {
    let stored = host.lock();
    Json(json!({
        "version": stored.revision,
        "revision": stored.revision,
        "auth_state": stored.auth_state,
        "first_setup_pending": stored.auth_state == "setup",
        "config": { "auth_user": stored.user, "auth_password_hash": stored.hash },
    }))
}

async fn credentials(State(host): Host, Json(request): Json<Value>) -> Response {
    let text = |key: &str| request[key].as_str().unwrap_or_default().to_owned();
    let conflict = |code: &str| {
        let body = json!({ "detail": "conflict", "code": code });
        (StatusCode::CONFLICT, Json(body)).into_response()
    };
    let (revision, disk) = {
        let mut stored = host.lock();
        let mode = text("mode");
        if (mode == "setup") != (stored.auth_state == "setup") {
            return conflict("already_configured");
        }
        if request["expected_revision"] != stored.revision {
            return conflict("revision_conflict");
        }
        if stored.disk == Disk::Full {
            let body = json!({ "detail": "disk full", "code": "internal" });
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response();
        }
        stored.user = text("auth_user");
        stored.hash = text("auth_password_hash");
        stored.auth_state = "configured";
        stored.revision += 1;
        stored.writes.push(mode);
        (stored.revision, stored.disk)
    };
    host.events.send_modify(|seq| *seq += 1);
    if disk == Disk::AnswerLost {
        let cut = futures_util::stream::iter([Err::<Bytes, _>(std::io::Error::other("cut"))]);
        return Body::from_stream(cut).into_response();
    }
    Json(json!({ "revision": revision })).into_response()
}

async fn subscribe(State(host): Host) -> Response {
    let after = host.lock().committed;
    let position = host.events.subscribe();
    let lines = futures_util::stream::unfold(
        (after, position, host),
        |(after, mut position, host)| async move {
            let latest = *position.wait_for(|latest| *latest > after).await.ok()?;
            let kind = host.lock().event;
            let line = format!("\n{}\n", json!({ "seq": latest, "type": kind }));
            Some((Ok::<_, std::io::Error>(line), (latest, position, host)))
        },
    );
    Body::from_stream(lines).into_response()
}

async fn commit(State(host): Host, Json(request): Json<Value>) -> Json<Value> {
    let mut stored = host.lock();
    stored.committed = stored.committed.max(request["seq"].as_u64().unwrap_or(0));
    Json(json!({}))
}

/// An endless stream, like the real one.
async fn ui_events() -> Response {
    let first = futures_util::stream::iter([Ok::<_, std::io::Error>("{\"type\":\"hello\"}\n")]);
    let rest = futures_util::stream::pending();
    let body = Body::from_stream(futures_util::StreamExt::chain(first, rest));
    ([("content-type", "application/x-ndjson")], body).into_response()
}

/// Every public route answers with what it was asked.
async fn echo(request: Request) -> Json<Value> {
    let level = request.headers().get("x-mt-auth");
    Json(json!({
        "target": request.uri().to_string(),
        "auth": level.and_then(|level| level.to_str().ok()),
    }))
}
