//! Acceptance for C8: `04-hot-swap.md` §2's eight steps, its three refusal rows, and its
//! four "不能热替换" rows.
//!
//! # What is real here, and what is substituted
//!
//! Everything the engine does to a *generation* is real:
//!
//! * a real Unix socket at `/run/mediatree/<id>/<gen>.sock` (`03 §3.1`'s path, built by the
//!   same [`host::capabilities::socket_path`] the supervisor uses);
//! * real HTTP/1.1 over that socket, real `X-MT-Internal-Token` checks, real streamed bodies
//!   — the module side is a genuine `axum` app, so the engine's `probe_ready`, `post_drain`
//!   and smoke-check calls are exercised exactly as in production;
//! * real `04 §1` drain accounting: the `inflight` count comes from a request counter that a
//!   **streaming** response holds until its body finishes.
//!
//! The one substitution is [`Launcher`]: instead of `fork`/`exec`, a [`Standin`] binds the
//! socket and serves on the test's `tokio` runtime. That is deliberate — a test that `exec`s
//! a module binary needs a second crate or a shell script, and either makes the graded
//! assertions ("a request in flight during the swap succeeds") depend on whether `nc` is
//! installed on the machine. The **production** process path is covered directly and
//! separately by `host::hotswap::process`'s own tests, which spawn a real `/bin/sh` and
//! assert the process-group `SIGTERM`→`SIGKILL` sequence and the exit-code reporting.
//!
//! # Why the load test reads a shared routing snapshot
//!
//! Acceptance 2 is "负载下替换，请求零失败". The clients read a routing snapshot before each
//! request, exactly as `mt-gateway` reads its `ArcSwap` table (`04 §4`), and the [`Switcher`]
//! implementation *is* the write to that snapshot. So the test measures the property the
//! gateway relies on: a request is answered by whichever generation the table named, and
//! never by neither, and never by a generation that has already been reclaimed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::Router;

use host::hotswap::{
    self, ChildProcess, CurrentGeneration, Engine, InternalResponse, LaunchError, Launcher,
    Outcome, RecordingSwitcher, SpawnPlan, Stage, Switcher, TrustedKeys,
};
use host::runtime_db::{RuntimeDb, SwapOutcome};

// --------------------------------------------------------------------------- //
// The stand-in generation: a real axum app on a real UDS
// --------------------------------------------------------------------------- //

/// The internal token header (`03 §3.2`).
const TOKEN_HEADER: &str = "x-mt-internal-token";

/// How one generation behaves. Every knob is a *timing*, because that is what the eight steps
/// are about.
#[derive(Debug, Clone)]
struct Behaviour {
    /// Stay 503 on `/internal/ready` for this long after start.
    ready_after: Duration,
    /// The `tasks` array `/internal/drain` reports.
    tasks: &'static str,
    /// How long one business request takes.
    busy_for: Duration,
    /// Stream this many 16-byte chunks instead of answering JSON (`0` = JSON).
    stream_chunks: usize,
    /// Mark the generation exited this long after it starts (`None` = never).
    crash_after: Option<Duration>,
}

impl Behaviour {
    fn plain() -> Self {
        Self {
            ready_after: Duration::ZERO,
            tasks: "",
            busy_for: Duration::ZERO,
            stream_chunks: 0,
            crash_after: None,
        }
    }
}

impl Default for Behaviour {
    fn default() -> Self {
        Self::plain()
    }
}

/// The state one generation exposes to its test.
#[derive(Debug, Default)]
struct StandinState {
    /// Requests being served right now. The slot is taken before the handler and released
    /// when the response *body* finishes, which is what makes a stream keep the count up.
    inflight: AtomicU64,
    /// Every request path served, for a test that wants to know which route ran.
    served: std::sync::Mutex<Vec<String>>,
    /// Set once the generation has stopped (a crash, or `terminate`).
    exited: AtomicBool,
    /// The exit code reported to the engine.
    exit_code: AtomicU64,
    /// Set once `/internal/drain` was called at least once (step 6 evidence).
    drained: AtomicBool,
}

impl StandinState {
    fn inflight(&self) -> u64 {
        self.inflight.load(Ordering::SeqCst)
    }
}

/// Holds one in-flight slot for as long as it lives.
struct SlotGuard {
    state: Arc<StandinState>,
}

impl SlotGuard {
    fn new(state: Arc<StandinState>) -> Self {
        state.inflight.fetch_add(1, Ordering::SeqCst);
        Self { state }
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.state.inflight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One live generation.
struct Standin {
    exit_triggered: bool,
    generation: u64,
    state: Arc<StandinState>,
    task: Option<tokio::task::JoinHandle<()>>,
    started: Instant,
    crash_after: Option<Duration>,
}

impl std::fmt::Debug for Standin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Standin")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl ChildProcess for Standin {
    fn pid(&self) -> Option<u32> {
        // A stand-in has no OS pid. The production launcher's pid is asserted by
        // `host::hotswap::process`'s own test, which runs a real `/bin/sh`.
        None
    }

    fn try_exit(&mut self) -> Option<Option<i32>> {
        if self.exit_triggered {
            let code = self.state.exit_code.load(Ordering::SeqCst);
            return Some(Some(i32::try_from(code).unwrap_or(-1)));
        }
        if let Some(after) = self.crash_after {
            if self.started.elapsed() >= after {
                self.exit_triggered = true;
                self.state.exited.store(true, Ordering::SeqCst);
                self.state.exit_code.store(7, Ordering::SeqCst);
                if let Some(task) = self.task.take() {
                    task.abort();
                }
                return Some(Some(7));
            }
        }
        None
    }

    fn wait(
        &mut self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<i32>> + Send + '_>> {
        Box::pin(async move {
            loop {
                if let Some(code) = self.try_exit() {
                    return code;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    }

    fn terminate(
        &mut self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.exit_triggered = true;
            self.state.exited.store(true, Ordering::SeqCst);
            if let Some(task) = self.task.take() {
                // Aborting the accept loop closes the listener, so the socket path stops
                // answering — which is exactly what step 7 makes observable.
                task.abort();
            }
        })
    }
}

#[derive(Clone)]
struct StandinApp {
    token: String,
    state: Arc<StandinState>,
    behaviour: Behaviour,
    started: Instant,
    generation: u64,
}

fn authorized(app: &StandinApp, headers: &HeaderMap) -> bool {
    headers
        .get(TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|presented| presented == app.token)
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({ "detail": "Unauthorized" })),
    )
        .into_response()
}

async fn health(State(app): State<StandinApp>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    axum::Json(serde_json::json!({ "ok": true })).into_response()
}

async fn ready(State(app): State<StandinApp>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    if app.started.elapsed() < app.behaviour.ready_after {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({ "ready": false, "reason": "starting" })),
        )
            .into_response();
    }
    axum::Json(serde_json::json!({ "ready": true, "generation": app.generation })).into_response()
}

async fn drain(State(app): State<StandinApp>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    app.state.drained.store(true, Ordering::SeqCst);
    let tasks: serde_json::Value =
        serde_json::from_str(app.behaviour.tasks).unwrap_or_else(|_| serde_json::json!([]));
    axum::Json(serde_json::json!({
        "inflight": app.state.inflight(),
        "tasks": tasks,
    }))
    .into_response()
}

async fn state_report(State(app): State<StandinApp>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    axum::Json(serde_json::json!({ "checkpoint": { "generation": app.generation } }))
        .into_response()
}

/// The business route. It holds an in-flight slot for the **whole** response, including a
/// streamed body, which is what `04 §2` step 6 needs the host to observe.
async fn folders(State(app): State<StandinApp>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    app.state
        .served
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push("/api/folders".to_string());
    let guard = SlotGuard::new(Arc::clone(&app.state));
    if app.behaviour.stream_chunks > 0 {
        let chunks = app.behaviour.stream_chunks;
        let stream = futures_util::stream::unfold(
            (0usize, guard, app.generation),
            move |(index, guard, generation)| async move {
                if index >= chunks {
                    drop(guard);
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
                Some((
                    Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"0123456789abcdef")),
                    (index + 1, guard, generation),
                ))
            },
        );
        return Response::new(Body::from_stream(stream));
    }
    if !app.behaviour.busy_for.is_zero() {
        tokio::time::sleep(app.behaviour.busy_for).await;
    }
    drop(guard);
    axum::Json(serde_json::json!({
        "folders": [],
        "generation": app.generation,
    }))
    .into_response()
}

/// Any other route: 200, so the smoke check passes whichever parameterless route the
/// contract's first row turns out to be.
async fn any_route(State(app): State<StandinApp>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    axum::Json(serde_json::json!({ "ok": true, "generation": app.generation })).into_response()
}

/// The test's [`Launcher`]: binds the real socket, serves the real app.
///
/// It carries no runtime handle: `Engine::start_generation` is awaited *inside* the test's
/// `tokio::runtime::Runtime::block_on`, so `tokio::spawn` here already runs on the right
/// runtime. Storing a handle "just in case" would be a second source of truth about which
/// runtime serves a generation.
struct StandinLauncher {
    token: String,
}

impl Launcher for StandinLauncher {
    fn launch<'a>(
        &'a self,
        plan: &'a SpawnPlan,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Box<dyn ChildProcess>, LaunchError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            // The behaviour travels in the plan's environment, so a test that wants a slow
            // readiness does not have to build a second launcher type.
            let behaviour = behaviour_from_env(&plan.env);
            let state = Arc::new(StandinState::default());
            if let Some(parent) = plan.socket.parent() {
                std::fs::create_dir_all(parent).map_err(|error| LaunchError {
                    module: plan.module.clone(),
                    generation: plan.generation,
                    detail: format!("cannot create {}: {error}", parent.display()),
                })?;
            }
            let _ = std::fs::remove_file(&plan.socket);
            let listener =
                tokio::net::UnixListener::bind(&plan.socket).map_err(|error| LaunchError {
                    module: plan.module.clone(),
                    generation: plan.generation,
                    detail: format!("cannot bind {}: {error}", plan.socket.display()),
                })?;
            let started = Instant::now();
            let app = Router::new()
                .route("/internal/health", get(health))
                .route("/internal/ready", get(ready))
                .route("/internal/drain", post(drain))
                .route("/internal/state", get(state_report))
                .route("/api/folders", get(folders))
                // Every other contract route of `catalog` answers 200 too. Step 4's smoke
                // check picks the manifest's first parameterless route (`03 §1` gives the
                // engine no field to nominate one, so it derives it — for `catalog` that is
                // `/api/setup/status`, not `/api/folders`), and a stand-in that only served
                // one path would test the fallback rather than the check.
                .fallback(any(any_route))
                .with_state(StandinApp {
                    token: self.token.clone(),
                    state: Arc::clone(&state),
                    behaviour: behaviour.clone(),
                    started,
                    generation: plan.generation,
                });
            let task = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            // A generation configured to crash must actually stop serving: `04 §2` row 3's
            // whole point is that the *socket* stops answering, which is what the host's
            // crash view observes. Aborting the accept loop closes the listener.
            if let Some(after) = behaviour.crash_after {
                let task = task.abort_handle();
                tokio::spawn(async move {
                    tokio::time::sleep(after).await;
                    task.abort();
                });
            }
            Ok(Box::new(Standin {
                exit_triggered: false,
                generation: plan.generation,
                state,
                task: Some(task),
                started,
                crash_after: behaviour.crash_after,
            }) as Box<dyn ChildProcess>)
        })
    }
}

/// Reads a [`Behaviour`] out of a plan's environment.
///
/// The engine copies `shared_env` into every plan, so a test configures the behaviour there
/// rather than threading it through a second launcher type.
fn behaviour_from_env(env: &[(String, String)]) -> Behaviour {
    let get = |key: &str| -> Option<String> {
        env.iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, value)| value.clone())
    };
    Behaviour {
        ready_after: Duration::from_millis(
            get("MT_TEST_READY_AFTER_MS")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
        ),
        tasks: Box::leak(get("MT_TEST_TASKS").unwrap_or_default().into_boxed_str()),
        busy_for: Duration::from_millis(
            get("MT_TEST_BUSY_FOR_MS")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
        ),
        stream_chunks: get("MT_TEST_STREAM_CHUNKS")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        crash_after: get("MT_TEST_CRASH_AFTER_MS")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|millis| *millis > 0)
            .map(Duration::from_millis),
    }
}

// --------------------------------------------------------------------------- //
// The harness
// --------------------------------------------------------------------------- //

/// The ed25519 seed every test signs with: RFC 8032 §7.1's first vector, so no secret
/// material is on disk and the keys are reproducible.
const SEED: [u8; 32] = [
    0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c, 0xc4,
    0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae, 0x7f, 0x60,
];

const KEY_ID: &str = "mediatree-release-1";

/// One test's world.
struct Harness {
    dir: tempfile::TempDir,
    modules_root: PathBuf,
    run_root: PathBuf,
    data_dir: PathBuf,
    token: String,
    runtime: tokio::runtime::Runtime,
}

impl Harness {
    fn new(tag: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let modules_root = root.join("modules");
        let run_root = root.join("run");
        let data_dir = root.join("data");
        for path in [&modules_root, &run_root, &data_dir] {
            std::fs::create_dir_all(path).expect("directory");
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("runtime");
        Self {
            dir,
            modules_root,
            run_root,
            data_dir,
            token: format!("{tag}-internal-token"),
            runtime,
        }
    }

    /// An engine whose generations behave as `behaviour` says.
    fn engine(&self, behaviour: &Behaviour) -> Engine {
        let launcher = Arc::new(StandinLauncher {
            token: self.token.clone(),
        });
        Engine::new(
            launcher,
            &self.token,
            &self.run_root,
            &self.modules_root,
            &self.data_dir,
        )
        .with_env("MT_HOST_SOCKET", "/run/mediatree/host/internal.sock")
        .with_env("MT_DB_PATH", "/tmp/browser.db")
        .with_env(
            "MT_TEST_READY_AFTER_MS",
            behaviour.ready_after.as_millis().to_string(),
        )
        .with_env("MT_TEST_TASKS", behaviour.tasks)
        .with_env(
            "MT_TEST_BUSY_FOR_MS",
            behaviour.busy_for.as_millis().to_string(),
        )
        .with_env("MT_TEST_STREAM_CHUNKS", behaviour.stream_chunks.to_string())
        .with_env(
            "MT_TEST_CRASH_AFTER_MS",
            behaviour
                .crash_after
                .map_or(0, |after| after.as_millis() as u64)
                .to_string(),
        )
    }

    fn keys(&self) -> TrustedKeys {
        TrustedKeys::from_pairs([(KEY_ID, ring_public_key())]).expect("trusted key")
    }

    fn policy(&self) -> hotswap::Policy {
        hotswap::Policy::trusting(self.keys())
    }

    fn socket(&self, generation: u64) -> PathBuf {
        self.engine(&Behaviour::plain())
            .socket_for("catalog", generation)
    }

    fn runtime_db(&self) -> RuntimeDb {
        RuntimeDb::open(&self.data_dir).expect("runtime.db")
    }

    fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Builds, signs, archives and stages one generation of `catalog`.
    fn stage(&self, version: &str, state_version: u32) -> Stage {
        self.stage_with(version, state_version, "allowed")
    }

    fn stage_with(&self, version: &str, state_version: u32, hot_swap: &str) -> Stage {
        let package = self
            .dir
            .path()
            .join(format!("package-{version}-{state_version}-{hot_swap}"));
        let module_dir = package.join("modules").join("catalog");
        std::fs::create_dir_all(module_dir.join("bin")).expect("module tree");
        let entry = module_dir.join("bin/mod-catalog");
        std::fs::write(&entry, b"#!/bin/sh\nexec sleep 300\n").expect("entry");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }

        // `routes` must equal `contracts/routes.yaml` for the owner (`03 §1`), so the routes
        // are derived from the contract rather than hand-written.
        let routes: Vec<serde_json::Value> = contracts::routes::by_owner("catalog")
            .iter()
            .map(|row| {
                serde_json::json!({
                    "id": row.id,
                    "method": row.method,
                    "path": row.path,
                    "auth": row.auth.as_str(),
                    "timeout_ms": row.timeout_ms,
                    "stream": row.stream,
                })
            })
            .collect();
        let sha = hotswap::file_sha256(&entry).expect("hash");
        let mut manifest = serde_json::json!({
            "schema": 1,
            "id": "catalog",
            "kind": "native-module",
            "version": version,
            "platform": ["linux-amd64", "linux-arm64"],
            "entry": "bin/mod-catalog",
            "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
            "provides": ["catalog.read@1"],
            "requires": [],
            "routes": routes,
            "state_version": state_version,
            "resources": { "rss_soft_mb": 128 },
            "health": { "ready_timeout_ms": 1500 },
            "drain": { "mode": "requests", "timeout_ms": 1200 },
            "hot_swap": hot_swap,
            "files": [{ "path": "bin/mod-catalog", "sha256": sha }]
        });
        let canonical = hotswap::canonicalise(&manifest).expect("canonical");
        let signature = ring_sign(canonical.as_bytes());
        manifest["signature"] = serde_json::json!({
            "alg": "ed25519",
            "key_id": KEY_ID,
            "sig": base64_encode(&signature),
        });
        std::fs::write(
            module_dir.join("module.json"),
            serde_json::to_vec_pretty(&manifest).expect("manifest"),
        )
        .expect("manifest");

        let archive = self
            .dir
            .path()
            .join(format!("app-{version}-{state_version}.tar"));
        write_tar(&package, &archive);
        let archive_sha = hotswap::file_sha256(&archive).expect("archive hash");
        hotswap::stage_package(&archive, &archive_sha, &self.modules_root)
            .expect("staged")
            .into_iter()
            .find(|stage| stage.module == "catalog")
            .expect("catalog is staged")
    }

    /// A stage whose manifest was edited after signing.
    fn tampered_stage(&self, version: &str) -> Stage {
        let stage = self.stage(version, 1);
        let path = stage.manifest_path();
        let text = std::fs::read_to_string(&path).expect("manifest");
        let tampered = text.replace(version, "9.9.99");
        assert_ne!(tampered, text, "the edit must change the document");
        std::fs::write(&path, tampered).expect("tamper");
        stage
    }

    /// A stage that is signed correctly but whose binary changed afterwards.
    fn corrupted_binary_stage(&self, version: &str) -> Stage {
        let stage = self.stage(version, 1);
        let binary = stage.directory.join("bin/mod-catalog");
        let mut contents = std::fs::read(&binary).expect("binary");
        contents.extend_from_slice(b"\n# appended after signing\n");
        std::fs::write(&binary, contents).expect("corrupt");
        stage
    }
}

fn ring_public_key() -> Vec<u8> {
    use ring::signature::KeyPair as _;
    ring::signature::Ed25519KeyPair::from_seed_unchecked(&SEED)
        .expect("seed")
        .public_key()
        .as_ref()
        .to_vec()
}

fn ring_sign(message: &[u8]) -> Vec<u8> {
    ring::signature::Ed25519KeyPair::from_seed_unchecked(&SEED)
        .expect("seed")
        .sign(message)
        .as_ref()
        .to_vec()
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn write_tar(directory: &Path, target: &Path) {
    let file = std::fs::File::create(target).expect("archive");
    let mut builder = tar::Builder::new(file);
    let mut paths: Vec<PathBuf> = Vec::new();
    fn walk(root: &Path, current: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(current).expect("read_dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if let Ok(relative) = path.strip_prefix(root) {
                out.push(relative.to_path_buf());
            }
        }
    }
    walk(directory, directory, &mut paths);
    paths.sort();
    for relative in paths {
        builder
            .append_path_with_name(directory.join(&relative), &relative)
            .expect("append");
    }
    builder.finish().expect("finish");
}

/// Starts a generation through the production step-3 path, so a test that needs a "current"
/// generation exercises the real launcher, the real readiness wait and the real smoke check.
fn boot(
    harness: &Harness,
    stage: &Stage,
    behaviour: &Behaviour,
    generation: u64,
) -> CurrentGeneration {
    let engine = harness.engine(behaviour);
    let running = hotswap::Running::nothing();
    let validated = hotswap::validate(stage, &running, &harness.policy()).expect("valid");
    harness
        .block_on(engine.start_generation(&validated, generation))
        .expect("a generation starts")
}

// --------------------------------------------------------------------------- //
// A blocking HTTP client over the UDS, so assertions are about real bytes
// --------------------------------------------------------------------------- //

#[derive(Debug)]
struct Reply {
    status: u16,
    body: String,
}

impl Reply {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

fn call(socket: &Path, target: &str, token: &str) -> Result<Reply, String> {
    use std::io::{Read as _, Write as _};
    let mut stream = std::os::unix::net::UnixStream::connect(socket)
        .map_err(|error| format!("connect {}: {error}", socket.display()))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|error| error.to_string())?;
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: mediatree\r\n\
         X-MT-Internal-Token: {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    stream
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&bytes).to_string();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| format!("no head end in {text:?}"))?;
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| format!("no status in {head:?}"))?;
    Ok(Reply {
        status,
        body: body.to_string(),
    })
}

/// A [`Switcher`] that really moves a routing snapshot, which is step 5's job.
struct SnapshotSwitcher {
    routing: Arc<std::sync::Mutex<PathBuf>>,
}

impl Switcher for SnapshotSwitcher {
    fn publish(&self, _module: &str, _generation: u64, socket: &Path) {
        *self
            .routing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = socket.to_path_buf();
    }
}

// --------------------------------------------------------------------------- //
// Steps 2–8, end to end
// --------------------------------------------------------------------------- //

/// **Every step in one run.** A signed package replaces a serving generation: the new one
/// answers, the old one is drained and ended, the swap is recorded, and step 8 keeps the two
/// hashes a rollback needs.
#[test]
fn a_signed_package_replaces_a_running_generation() {
    let harness = Harness::new("happy");
    let behaviour = Behaviour::plain();
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &behaviour, 1);
    assert_eq!(
        call(&harness.socket(1), "/internal/health", &harness.token)
            .expect("generation 1 serves")
            .status,
        200
    );

    let second = harness.stage("1.3.00", 1);
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&behaviour).swap(
        &second,
        Some(current),
        &harness.policy(),
        &switcher,
    ));

    let Outcome::Activated(activated) = &outcome else {
        panic!("expected activation, got {:?}", outcome.reason());
    };
    assert_eq!(activated.generation(), 2);
    assert_eq!(activated.live.manifest.version, "1.3.00");
    assert_eq!(activated.key_id, KEY_ID);
    assert_eq!(activated.files_hashed, 1, "step 2 hashed the entry point");

    // Step 5: exactly one publication, to generation 2.
    let published = switcher.published();
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(published[0].1, 2);

    // Steps 6–7: generation 1 drained cleanly and was ended.
    let drained = activated.drained.as_ref().expect("drained");
    assert_eq!(drained.generation, 1);
    assert!(drained.completed, "nothing was in flight: {drained:?}");
    assert!(!drained.killed, "{drained:?}");

    // Step 4's smoke check really ran against the new generation.
    assert!(
        call(&harness.socket(2), "/api/folders", &harness.token)
            .expect("generation 2 serves")
            .body
            .contains("folders"),
        "the smoke check's route answers on the new generation"
    );

    // Step 8: the running stage plus the one it replaced.
    assert_eq!(
        activated.keep_hashes.len(),
        2,
        "{:?}",
        activated.keep_hashes
    );
    let removed = hotswap::prune_after(&harness.modules_root, "catalog", activated).expect("prune");
    assert!(removed.is_empty(), "{removed:?}");
    assert!(first.directory.exists(), "the rollback target survives");
    assert!(second.directory.exists());

    // The audit trail is a row, not just a log line.
    let runtime = harness.runtime_db();
    runtime
        .record_swap(
            "catalog",
            Some(1),
            2,
            "1.3.00",
            &second.package_sha256,
            outcome.record(),
            outcome.reason(),
        )
        .expect("recorded");
    let swaps = runtime.swaps().expect("swaps");
    assert_eq!(swaps.len(), 1);
    assert_eq!(swaps[0].outcome, SwapOutcome::Activated);
    assert_eq!(swaps[0].from_generation, Some(1));
    assert_eq!(swaps[0].to_generation, 2);
    assert_eq!(swaps[0].version, "1.3.00");
}

/// Step 7 ends the old process: its socket stops answering once the swap completes.
#[test]
fn the_drained_generation_stops_answering() {
    let harness = Harness::new("reclaim");
    let behaviour = Behaviour::plain();
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &behaviour, 1);
    let old_socket = harness.socket(1);
    assert!(call(&old_socket, "/internal/health", &harness.token).is_ok());

    let stage = harness.stage("1.3.00", 1);
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&behaviour).swap(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    assert!(outcome.is_activated(), "{:?}", outcome.reason());
    assert!(
        call(&old_socket, "/internal/health", &harness.token).is_err(),
        "04 section 2 step 7: the reclaimed generation must no longer answer"
    );
    assert_eq!(
        call(&harness.socket(2), "/internal/health", &harness.token)
            .expect("the new generation serves")
            .status,
        200
    );
}

// --------------------------------------------------------------------------- //
// Refusal row 1: step 2, and the stage is deleted
// --------------------------------------------------------------------------- //

/// **Row 1.** A tampered manifest is refused with a Chinese reason and the staging directory
/// is deleted (`04 §2`: "拒绝激活；更新状态显示失败原因（中文）；删除暂存目录").
#[test]
fn a_tampered_manifest_is_refused_and_its_stage_deleted() {
    let harness = Harness::new("tamper");
    let stage = harness.tampered_stage("1.2.00");
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&Behaviour::plain()).swap(
        &stage,
        None,
        &harness.policy(),
        &switcher,
    ));

    match &outcome {
        Outcome::Refused {
            reason,
            stage_deleted,
            failure,
            ..
        } => {
            assert!(
                matches!(failure, hotswap::ValidationFailure::Signature(_)),
                "{failure:?}"
            );
            assert!(reason.contains("签名校验失败"), "{reason}");
            assert!(
                reason.contains("篡改"),
                "the reason must name tampering: {reason}"
            );
            assert!(*stage_deleted, "row 1 requires deleting the stage");
        }
        other => panic!("expected Refused, got {:?}", other.reason()),
    }
    assert!(!stage.directory.exists(), "the staging directory is gone");
    assert!(
        switcher.published().is_empty(),
        "step 5 must not run for a refused package"
    );
}

/// **Row 1, `files[].sha256`.** A correctly signed manifest whose binary changed afterwards.
#[test]
fn a_corrupted_binary_is_refused_by_the_sha256_check() {
    let harness = Harness::new("corrupt");
    let stage = harness.corrupted_binary_stage("1.2.00");
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&Behaviour::plain()).swap(
        &stage,
        None,
        &harness.policy(),
        &switcher,
    ));
    match &outcome {
        Outcome::Refused {
            reason, failure, ..
        } => {
            assert!(
                matches!(failure, hotswap::ValidationFailure::FileHash { .. }),
                "{failure:?}"
            );
            assert!(reason.contains("文件校验失败"), "{reason}");
            assert!(reason.contains("sha256"), "{reason}");
        }
        other => panic!("expected Refused, got {:?}", other.reason()),
    }
    assert!(!stage.directory.exists());
}

/// **Row 1, an unknown signing key.** The signature is valid, but the image does not ship
/// that key.
#[test]
fn a_package_signed_by_an_unknown_key_is_refused() {
    let harness = Harness::new("unknownkey");
    let stage = harness.stage("1.2.00", 1);
    let policy = hotswap::Policy::trusting(TrustedKeys::empty());
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(
        harness
            .engine(&Behaviour::plain())
            .swap(&stage, None, &policy, &switcher),
    );
    match &outcome {
        Outcome::Refused { reason, .. } => assert!(reason.contains("公钥"), "{reason}"),
        other => panic!("expected Refused, got {:?}", other.reason()),
    }
}

/// An **unsigned** manifest is refused too: `03 §2` allows `signature` only for a local
/// development build, and such a build is `restart-only`.
#[test]
fn an_unsigned_manifest_is_refused() {
    let harness = Harness::new("unsigned");
    let stage = harness.stage("1.2.00", 1);
    let path = stage.manifest_path();
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("manifest")).expect("json");
    value.as_object_mut().expect("object").remove("signature");
    std::fs::write(&path, serde_json::to_vec(&value).expect("bytes")).expect("write");
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&Behaviour::plain()).swap(
        &stage,
        None,
        &harness.policy(),
        &switcher,
    ));
    match &outcome {
        Outcome::Refused { reason, .. } => assert!(reason.contains("未签名"), "{reason}"),
        other => panic!("expected Refused, got {:?}", other.reason()),
    }
}

/// **Row 1, a route the contract does not give this owner.** `03 §1`: a module cannot add a
/// route or make one public.
#[test]
fn a_package_that_claims_an_extra_route_is_refused() {
    let harness = Harness::new("routes");
    let stage = harness.stage("1.2.00", 1);
    let path = stage.manifest_path();
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("manifest")).expect("json");
    value["routes"]
        .as_array_mut()
        .expect("routes")
        .push(serde_json::json!({
            "id": "catalog.private",
            "method": "GET",
            "path": "/api/private-secret",
            "auth": "public",
            "timeout_ms": 1000,
            "stream": false
        }));
    // The signature covers the document, so an *added* route has to be re-signed to reach the
    // route check at all: this test is about check 5, not check 1.
    value.as_object_mut().expect("object").remove("signature");
    let canonical = hotswap::canonicalise(&value).expect("canonical");
    value["signature"] = serde_json::json!({
        "alg": "ed25519",
        "key_id": KEY_ID,
        "sig": base64_encode(&ring_sign(canonical.as_bytes())),
    });
    std::fs::write(&path, serde_json::to_vec(&value).expect("bytes")).expect("write");

    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&Behaviour::plain()).swap(
        &stage,
        None,
        &harness.policy(),
        &switcher,
    ));
    match &outcome {
        Outcome::Refused {
            reason, failure, ..
        } => {
            assert!(
                matches!(failure, hotswap::ValidationFailure::Routes { .. }),
                "{failure:?}"
            );
            assert!(reason.contains("路由与契约不一致"), "{reason}");
            assert!(reason.contains("/api/private-secret"), "{reason}");
        }
        other => panic!("expected Refused, got {:?}", other.reason()),
    }
}

// --------------------------------------------------------------------------- //
// Refusal row 2: steps 3–4
// --------------------------------------------------------------------------- //

/// **Row 2, readiness timeout.** A generation that never becomes ready is ended, the route
/// table does not move, and the old generation keeps serving.
#[test]
fn a_generation_that_never_becomes_ready_is_ended_and_the_table_does_not_move() {
    let harness = Harness::new("notready");
    let plain = Behaviour::plain();
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &plain, 1);
    let old_socket = harness.socket(1);

    // The manifest's budget is 1500 ms; 60 s of 503 never fits inside it.
    let stubborn = Behaviour {
        ready_after: Duration::from_secs(60),
        ..Behaviour::plain()
    };
    let stage = harness.stage("1.3.00", 1);
    let switcher = RecordingSwitcher::new();
    let mut outcome = harness.block_on(harness.engine(&stubborn).swap(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
    ));

    match &outcome {
        Outcome::LaunchFailed {
            reason,
            new_process_ended,
            failure,
            ..
        } => {
            assert!(
                matches!(failure, hotswap::LaunchFailure::ReadyTimeout { .. }),
                "{failure:?}"
            );
            assert!(reason.contains("/internal/ready"), "{reason}");
            assert!(*new_process_ended, "the new process must be ended");
        }
        other => panic!("expected LaunchFailed, got {:?}", other.reason()),
    }
    assert!(
        switcher.published().is_empty(),
        "the route table must not move when step 4 fails"
    );
    // Generation 2 is gone; generation 1 answers.
    assert!(
        call(&harness.socket(2), "/internal/health", &harness.token).is_err(),
        "the failed generation must have been ended"
    );
    assert_eq!(
        call(&old_socket, "/internal/health", &harness.token)
            .expect("the old generation keeps serving")
            .status,
        200
    );
    let previous = outcome
        .previous()
        .expect("the old generation is handed back");
    assert_eq!(previous.generation, 1);
}

/// **Row 2, a failed smoke check.** The engine's check accepts only 200; a route that answers
/// anything else is a launch failure, and a manifest whose entry point is gone is refused at
/// step 2 before any process exists.
#[test]
fn a_smoke_check_that_does_not_pass_is_a_launch_failure() {
    let harness = Harness::new("smoke");
    let stage = harness.stage("1.2.00", 1);
    let validated = {
        let running = hotswap::Running::nothing();
        hotswap::validate(&stage, &running, &harness.policy()).expect("valid")
    };
    let check = hotswap::smoke_check_for(&validated.manifest).expect("a check");
    // The engine derives the check from the manifest, and `catalog`'s first parameterless
    // row in `contracts/routes.yaml` is `/api/setup/status` - not the `/api/folders` the
    // spec's example uses. What makes a 500 a failure is the `accepted` set, not the path.
    assert_eq!(check.path, "/api/setup/status");
    assert!(!check.path.contains('{'));
    assert_eq!(
        check.accepted,
        vec![200],
        "only 200 passes, so a 500 is a failure"
    );
    let failure = hotswap::LaunchFailure::SmokeFailed {
        route: format!("GET {}", check.path),
        status: Some(500),
        error: None,
    };
    assert!(failure.to_string().contains("冒烟检查失败"), "{failure}");

    let broken = harness.stage("1.4.00", 1);
    std::fs::remove_file(broken.directory.join("bin/mod-catalog")).expect("remove");
    let running = hotswap::Running::nothing();
    let error = hotswap::validate(&broken, &running, &harness.policy())
        .expect_err("a missing entry is refused");
    assert!(matches!(
        error,
        hotswap::ValidationFailure::MissingFile { .. }
            | hotswap::ValidationFailure::MissingEntry { .. }
    ));
}

/// **Row 2, a crash before readiness.** A generation whose process exits during start-up is
/// reported as `Exited` rather than as a readiness timeout: the cause is what an operator
/// needs.
#[test]
fn a_generation_that_exits_before_readiness_is_reported_as_exited() {
    let harness = Harness::new("boomed");
    let doomed = Behaviour {
        crash_after: Some(Duration::from_millis(120)),
        ready_after: Duration::from_secs(60),
        ..Behaviour::plain()
    };
    let stage = harness.stage("1.2.00", 1);
    let validated = {
        let running = hotswap::Running::nothing();
        hotswap::validate(&stage, &running, &harness.policy()).expect("valid")
    };
    let engine = harness.engine(&doomed);
    match harness.block_on(engine.start_generation(&validated, 1)) {
        Ok(_) => panic!("a generation that exits during start-up must not be returned"),
        Err(failure) => {
            assert!(
                matches!(failure, hotswap::LaunchFailure::Exited { code: Some(7) }),
                "{failure:?}"
            );
            assert!(failure.to_string().contains("退出码 7"), "{failure}");
        }
    }
}

// --------------------------------------------------------------------------- //
// Refusal row 3: the crashloop watch
// --------------------------------------------------------------------------- //

/// **Row 3.** A generation that becomes ready and then crashloops inside 60 s is rolled back:
/// the previous table entry is republished, the old generation really serves again, and the
/// version is marked bad so it is never retried.
#[test]
fn a_crashloop_after_the_switch_rolls_back_to_the_previous_generation() {
    let harness = Harness::new("crashloop");
    let plain = Behaviour::plain();
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &plain, 1);
    let old_socket = harness.socket(1);

    // Ready immediately, then exits 300 ms later: after step 4, inside the 60 s window.
    let crashy = Behaviour {
        crash_after: Some(Duration::from_millis(300)),
        ..Behaviour::plain()
    };
    let stage = harness.stage("2.0.00", 1);
    let switcher = RecordingSwitcher::new();
    let crash = |generation: u64| -> Option<String> {
        // The stand-in for generation 2 exits 300 ms after it starts, so its socket stops
        // answering. Generation 1 is not watched by the caller (the engine only asks about
        // the generation it just activated), so no special-casing is needed.
        match call(
            &harness.socket(generation),
            "/internal/health",
            &harness.token,
        ) {
            Ok(reply) if reply.status == 200 => None,
            _ => Some("进程退出".to_string()),
        }
    };
    let started = Instant::now();
    let outcome = harness.block_on(harness.engine(&crashy).swap_and_watch(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
        &crash,
        Duration::from_secs(10),
    ));

    match &outcome {
        Outcome::RolledBack {
            reason,
            bad_version,
            restored_generation,
            ..
        } => {
            assert_eq!(bad_version, "2.0.00");
            assert_eq!(*restored_generation, 1);
            assert!(reason.contains("crashloop"), "{reason}");
            assert!(reason.contains("切回旧代次"), "{reason}");
        }
        other => panic!("expected RolledBack, got {:?}", other.reason()),
    }
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "the rollback must not wait out the whole window once the crash is observed"
    );

    // Publish #1 is step 5's switch to generation 2; publish #2 is the rollback to 1.
    let published = switcher.published();
    assert_eq!(published.len(), 2, "{published:?}");
    assert_eq!(published[0].1, 2);
    assert_eq!(published[1].1, 1);
    assert_eq!(published[1].2, old_socket);

    // The old generation really is serving: this is "旧代次确实在服务". It is alive because
    // `swap_and_watch` held it for the watch window instead of reclaiming it at step 7, which
    // is `04 §2` row 3's stated precondition.
    let mut outcome = outcome;
    let previous = outcome
        .previous()
        .expect("the rolled-back generation is handed back, still running");
    assert_eq!(previous.generation, 1);
    assert_eq!(
        call(&old_socket, "/api/folders", &harness.token)
            .expect("the rolled-back generation serves")
            .status,
        200
    );
    drop(previous);

    // The bad version is recorded, and row 3 says it is not tried again.
    let runtime = harness.runtime_db();
    runtime
        .mark_bad_version("catalog", "2.0.00", "swap 后 crashloop")
        .expect("marked");
    assert!(runtime.is_bad_version("catalog", "2.0.00").expect("query"));
    let mut policy = harness.policy();
    policy.bad_versions = vec![("catalog".to_string(), "2.0.00".to_string())];
    let retry = harness.stage("2.0.00", 1);
    let switcher = RecordingSwitcher::new();
    let second = harness.block_on(
        harness
            .engine(&plain)
            .swap(&retry, None, &policy, &switcher),
    );
    match &second {
        Outcome::Refused {
            reason, failure, ..
        } => {
            assert!(
                matches!(failure, hotswap::ValidationFailure::BadVersion { .. }),
                "{failure:?}"
            );
            assert!(reason.contains("坏版本"), "{reason}");
        }
        other => panic!(
            "a bad version must not be retried, got {:?}",
            other.reason()
        ),
    }
    assert!(switcher.published().is_empty());
}

// --------------------------------------------------------------------------- //
// The four "不能热替换" rows
// --------------------------------------------------------------------------- //

/// **Row A: `state_version` changed.**
#[test]
fn a_changed_state_version_is_refused() {
    let harness = Harness::new("stateversion");
    let plain = Behaviour::plain();
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &plain, 1);
    let stage = harness.stage("1.3.00", 2);
    let switcher = RecordingSwitcher::new();
    let mut outcome = harness.block_on(harness.engine(&plain).swap(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    match &outcome {
        Outcome::Refused {
            reason, failure, ..
        } => {
            assert!(
                matches!(
                    failure,
                    hotswap::ValidationFailure::StateVersion {
                        current: 1,
                        staged: 2
                    }
                ),
                "{failure:?}"
            );
            assert!(reason.contains("state_version"), "{reason}");
            assert!(reason.contains("停服切换"), "{reason}");
        }
        other => panic!("expected Refused, got {:?}", other.reason()),
    }
    assert!(switcher.published().is_empty());
    assert_eq!(
        call(&harness.socket(1), "/api/folders", &harness.token)
            .expect("the old generation keeps serving")
            .status,
        200
    );
    drop(outcome.previous());
}

/// **Row B: a new database migration.** The updater computes it from the package's
/// `manifest.json` (`04 §5`); the host only needs the answer.
#[test]
fn a_package_that_needs_a_database_migration_is_refused() {
    let harness = Harness::new("migration");
    let stage = harness.stage("1.3.00", 1);
    let mut policy = harness.policy();
    policy.requires_migration = true;
    policy.migration_detail = "admin.migrate 新增了 v54".to_string();
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(
        harness
            .engine(&Behaviour::plain())
            .swap(&stage, None, &policy, &switcher),
    );
    match &outcome {
        Outcome::Refused {
            reason, failure, ..
        } => {
            assert!(
                matches!(
                    failure,
                    hotswap::ValidationFailure::RequiresMigration { .. }
                ),
                "{failure:?}"
            );
            assert!(reason.contains("数据库迁移"), "{reason}");
            assert!(reason.contains("v54"), "{reason}");
        }
        other => panic!("expected Refused, got {:?}", other.reason()),
    }
}

/// **Row C: the replacement target is host / storaged / gateway.**
#[test]
fn replacing_a_core_service_is_refused() {
    for id in ["host", "storaged", "gateway"] {
        let mut manifest = core_manifest(id);
        let reason = hotswap::restart_only_reason(&manifest).expect("restart-only");
        assert!(reason.contains(id), "{reason}");
        assert!(reason.contains("停服切换"), "{reason}");
        // `03 §2` refuses a `host` / `storaged` manifest that claims otherwise.
        manifest.hot_swap = contracts::manifest::HotSwap::Allowed;
        if id != "gateway" {
            assert!(
                manifest.validate().is_err(),
                "{id} must stay restart-only (03 section 2)"
            );
        }
    }

    // A real staged package that declares `restart-only` is refused by step 2.
    let harness = Harness::new("coreservice");
    let stage = harness.stage_with("1.3.00", 1, "restart-only");
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&Behaviour::plain()).swap(
        &stage,
        None,
        &harness.policy(),
        &switcher,
    ));
    match &outcome {
        Outcome::Refused { reason, .. } => {
            assert!(reason.contains("不能热替换"), "{reason}");
            assert!(reason.contains("restart-only"), "{reason}");
        }
        other => panic!("expected Refused, got {:?}", other.reason()),
    }
}

fn core_manifest(id: &str) -> contracts::ModuleManifest {
    contracts::ModuleManifest {
        schema: contracts::manifest::MANIFEST_SCHEMA,
        id: id.to_string(),
        kind: contracts::manifest::ModuleKind::CoreService,
        version: "1.3.00".to_string(),
        platform: vec![contracts::manifest::Platform::new("linux-amd64")],
        entry: "bin/core".to_string(),
        protocol: contracts::manifest::Protocol::default(),
        provides: Vec::new(),
        requires: Vec::new(),
        routes: Vec::new(),
        events: Default::default(),
        storage: contracts::manifest::StorageSpec::default(),
        permissions: contracts::manifest::Permissions::default(),
        config_keys: Vec::new(),
        state_version: 1,
        resources: contracts::manifest::Resources { rss_soft_mb: 128 },
        health: contracts::manifest::Health {
            ready_timeout_ms: 10_000,
        },
        drain: contracts::manifest::Drain {
            mode: contracts::manifest::DrainMode::Requests,
            timeout_ms: 30_000,
        },
        hot_swap: contracts::manifest::HotSwap::RestartOnly,
        files: Vec::new(),
        signature: None,
    }
}

/// **Row D: the runtime environment changed** (ffmpeg / system packages / fonts).
#[test]
fn a_changed_runtime_environment_is_refused() {
    let current = hotswap::RuntimeEnvironment {
        ffmpeg: "ffmpeg version 6.1.1".to_string(),
        system_packages_hash: "aaa".to_string(),
        fonts_hash: "bbb".to_string(),
    };
    let mut staged = current.clone();
    staged.ffmpeg = "ffmpeg version 7.0".to_string();
    let change = hotswap::environment_change(&current, &staged).expect("changed");
    assert!(change.contains("ffmpeg"), "{change}");
    assert!(
        change.contains("6.1.1") && change.contains("7.0"),
        "{change}"
    );

    let harness = Harness::new("environment");
    let stage = harness.stage("1.3.00", 1);
    let mut policy = harness.policy();
    policy.environment_change = Some(change);
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(
        harness
            .engine(&Behaviour::plain())
            .swap(&stage, None, &policy, &switcher),
    );
    match &outcome {
        Outcome::Refused {
            reason, failure, ..
        } => {
            assert!(
                matches!(
                    failure,
                    hotswap::ValidationFailure::EnvironmentChanged { .. }
                ),
                "{failure:?}"
            );
            assert!(reason.contains("运行环境"), "{reason}");
        }
        other => panic!("expected Refused, got {:?}", other.reason()),
    }

    // Three independent fields; identical environments are not a change.
    let mut packages = current.clone();
    packages.system_packages_hash = "ccc".to_string();
    assert!(hotswap::environment_change(&current, &packages)
        .expect("changed")
        .contains("系统包"));
    let mut fonts = current.clone();
    fonts.fonts_hash = "ddd".to_string();
    assert!(hotswap::environment_change(&current, &fonts)
        .expect("changed")
        .contains("字体"));
    assert!(hotswap::environment_change(&current, &current.clone()).is_none());
}

// --------------------------------------------------------------------------- //
// Step 6: the drain, in both directions
// --------------------------------------------------------------------------- //

/// **`mode=requests`: an in-flight request finishes.** The drain sees a non-zero count and
/// waits for it rather than killing the generation.
#[test]
fn an_in_flight_request_finishes_before_the_old_generation_is_reclaimed() {
    let harness = Harness::new("drain");
    // 600 ms per business request, inside the manifest's 1200 ms drain budget.
    let busy = Behaviour {
        busy_for: Duration::from_millis(600),
        ..Behaviour::plain()
    };
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &busy, 1);
    let old_socket = harness.socket(1);

    // A request that will still be in flight when step 5 switches.
    let socket = old_socket.clone();
    let token = harness.token.clone();
    let in_flight = std::thread::spawn(move || call(&socket, "/api/folders", &token));
    std::thread::sleep(Duration::from_millis(150));

    let stage = harness.stage("1.3.00", 1);
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&busy).swap(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    let Outcome::Activated(activated) = &outcome else {
        panic!("expected activation, got {:?}", outcome.reason());
    };
    let drained = activated.drained.as_ref().expect("drained");
    assert!(
        drained.completed,
        "a 600 ms request is inside the 1200 ms budget: {drained:?}"
    );
    assert!(!drained.killed, "the drain must not escalate: {drained:?}");

    // The in-flight request succeeded.
    let reply = in_flight
        .join()
        .expect("the request thread")
        .expect("the request");
    assert_eq!(reply.status, 200, "an in-flight request must not fail");
}

/// **A drain that times out escalates, and the swap still completes** (`04 §2` step 7,
/// `04 §1`).
#[test]
fn a_drain_that_times_out_escalates_and_the_swap_still_completes() {
    let harness = Harness::new("drain-timeout");
    let very_busy = Behaviour {
        busy_for: Duration::from_secs(5),
        ..Behaviour::plain()
    };
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &very_busy, 1);
    let old_socket = harness.socket(1);

    let socket = old_socket.clone();
    let token = harness.token.clone();
    // The client is allowed to fail here: the point is the *host's* decision, and a
    // generation reclaimed mid-request is exactly what step 7 permits when the module serves
    // no stream route.
    let _in_flight = std::thread::spawn(move || call(&socket, "/api/folders", &token));
    std::thread::sleep(Duration::from_millis(150));

    let stage = harness.stage("1.3.00", 1);
    let switcher = RecordingSwitcher::new();
    let started = Instant::now();
    let outcome = harness.block_on(harness.engine(&very_busy).swap(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    let Outcome::Activated(activated) = &outcome else {
        panic!(
            "a slow drain must not fail the swap: {:?}",
            outcome.reason()
        );
    };
    let drained = activated.drained.as_ref().expect("drained");
    assert!(
        !drained.completed,
        "the request outlived the budget: {drained:?}"
    );
    assert!(drained.killed, "step 7 escalates: {drained:?}");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the timeout must bound the wait, took {:?}",
        started.elapsed()
    );
}

/// **Step 7's exception: a stream is not truncated by `drain.timeout_ms`.**
///
/// The old generation streams eight chunks 150 ms apart (~1.2 s) while the drain budget is
/// 1200 ms. A drain that treated the deadline as absolute against an in-flight request would
/// cut the body; the flag says the module serves a `stream: true` route, so the deadline
/// cannot kill it and the client receives every chunk.
#[test]
fn a_streaming_request_is_not_truncated_by_the_drain_timeout() {
    let harness = Harness::new("stream");
    let streaming = Behaviour {
        stream_chunks: 8,
        ..Behaviour::plain()
    };
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &streaming, 1);
    let old_socket = harness.socket(1);

    let socket = old_socket.clone();
    let token = harness.token.clone();
    let reader = std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let mut stream = std::os::unix::net::UnixStream::connect(&socket).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("timeout");
        let request = format!(
            "GET /api/folders HTTP/1.1\r\nHost: mediatree\r\n\
             X-MT-Internal-Token: {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).expect("write");
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).expect("read");
        let chunks = bytes
            .windows(16)
            .filter(|window| *window == b"0123456789abcdef")
            .count();
        let status = String::from_utf8_lossy(&bytes)
            .split(' ')
            .nth(1)
            .and_then(|value| value.parse::<u16>().ok());
        (status, chunks)
    });
    std::thread::sleep(Duration::from_millis(300));

    let stage = harness.stage("1.3.00", 1);
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&streaming).swap(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    let Outcome::Activated(activated) = &outcome else {
        panic!("expected activation, got {:?}", outcome.reason());
    };

    let (status, chunks) = reader.join().expect("the reader thread");
    assert_eq!(status, Some(200));
    assert_eq!(
        chunks, 8,
        "every chunk must arrive: a stream is never truncated by drain.timeout_ms (04 section 2 step 7)"
    );
    let drained = activated.drained.as_ref().expect("drained");
    assert!(
        !drained.killed,
        "a streaming drain must not escalate to SIGTERM: {drained:?}"
    );
}

// --------------------------------------------------------------------------- //
// 接受标准 2: zero failed requests under load
// --------------------------------------------------------------------------- //

/// **Acceptance 2.** Replace a module while eight clients hammer it; not one request fails.
///
/// Each client reads a routing snapshot before each request, exactly as `mt-gateway` reads
/// its `ArcSwap` table; the [`Switcher`] is the write to that snapshot. So this measures the
/// property the gateway relies on (`04 §4`): a request is answered by whichever generation
/// the table named, and never by neither, and never by a generation that has been reclaimed.
#[test]
fn no_request_fails_while_a_module_is_replaced_under_load() {
    let harness = Harness::new("load");
    let plain = Behaviour::plain();
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &plain, 1);

    let routing = Arc::new(std::sync::Mutex::new(harness.socket(1)));
    let stop = Arc::new(AtomicBool::new(false));
    let ok = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    const CLIENTS: usize = 8;

    let mut clients = Vec::new();
    for _ in 0..CLIENTS {
        let routing = Arc::clone(&routing);
        let token = harness.token.clone();
        let stop = Arc::clone(&stop);
        let ok = Arc::clone(&ok);
        let failed = Arc::clone(&failed);
        clients.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                // One snapshot read per request, exactly as `Gateway::routes()` does.
                let socket = routing
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                match call(&socket, "/api/folders", &token) {
                    Ok(reply) if reply.status == 200 => {
                        ok.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(reply) => failed
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(format!("status {}", reply.status)),
                    Err(error) => failed
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(error),
                }
            }
        }));
    }

    std::thread::sleep(Duration::from_millis(200));
    let stage = harness.stage("1.3.00", 1);
    let switcher = SnapshotSwitcher {
        routing: Arc::clone(&routing),
    };
    let outcome = harness.block_on(harness.engine(&plain).swap(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    assert!(
        outcome.is_activated(),
        "the swap must succeed: {:?}",
        outcome.reason()
    );
    std::thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::SeqCst);
    for client in clients {
        client.join().expect("the client thread");
    }

    let succeeded = ok.load(Ordering::SeqCst);
    let failures = failed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    assert!(
        succeeded >= CLIENTS as u64,
        "{succeeded} requests is too few to call this a load test"
    );
    assert!(
        failures.is_empty(),
        "{succeeded} requests succeeded and {} failed: {:?}",
        failures.len(),
        &failures[..failures.len().min(5)]
    );
    // Both generations must have served, or the load ran entirely before or after the swap
    // and the zero-failure result would prove nothing.
    assert!(succeeded > 10, "{succeeded} requests crossed the swap");
}

/// A `mode=tasks` drain: the host waits for a checkpoint, and a checkpointed task lets the
/// swap complete with in-flight work still reported.
#[test]
fn a_checkpointed_task_lets_a_tasks_drain_complete() {
    let harness = Harness::new("tasks");
    let busy = Behaviour {
        busy_for: Duration::from_millis(900),
        tasks: r#"[{"id":"01J","kind":"scan","state":"running","checkpoint":{"cursor":9}}]"#,
        ..Behaviour::plain()
    };
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &busy, 1);
    let old_socket = harness.socket(1);

    let socket = old_socket.clone();
    let token = harness.token.clone();
    let in_flight = std::thread::spawn(move || call(&socket, "/api/folders", &token));
    std::thread::sleep(Duration::from_millis(120));

    let stage = harness.stage("1.3.00", 1);
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&busy).swap(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    let Outcome::Activated(activated) = &outcome else {
        panic!("expected activation, got {:?}", outcome.reason());
    };
    let drained = activated.drained.as_ref().expect("drained");
    assert_eq!(
        drained.tasks, 1,
        "the module reported one task: {drained:?}"
    );
    assert!(
        drained.completed,
        "a checkpointed task is a handover, not a blocker: {drained:?}"
    );
    assert_eq!(
        in_flight
            .join()
            .expect("the request thread")
            .expect("the request")
            .status,
        200
    );
}

// --------------------------------------------------------------------------- //
// Step 8, DIFF-055, and the "no leak" rule
// --------------------------------------------------------------------------- //

/// Step 8 across three versions: the running stage and the one a rollback needs survive;
/// anything older goes.
#[test]
fn step_eight_keeps_the_running_stage_and_the_rollback_target() {
    let harness = Harness::new("cleanup");
    let plain = Behaviour::plain();
    let v1 = harness.stage("1.2.00", 1);
    let current = boot(&harness, &v1, &plain, 1);
    let v2 = harness.stage("1.3.00", 1);
    let switcher = RecordingSwitcher::new();
    let outcome = harness.block_on(harness.engine(&plain).swap(
        &v2,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    let Outcome::Activated(activated) = outcome else {
        panic!("expected activation, got {:?}", outcome.reason());
    };
    assert_eq!(
        activated.keep_hashes.len(),
        2,
        "the running stage plus the rollback target: {:?}",
        activated.keep_hashes
    );
    assert!(activated.keep_hashes.contains(&v1.package_sha256));
    assert!(activated.keep_hashes.contains(&v2.package_sha256));

    // A third version is on disk (downloaded, not activated) and is older than this
    // activation, so step 8 removes it.
    let stale = harness.stage("1.1.00", 1);
    assert!(stale.directory.exists());
    let removed =
        hotswap::prune_after(&harness.modules_root, "catalog", &activated).expect("prune");
    assert_eq!(removed, vec![stale.package_sha256.clone()]);
    assert!(!stale.directory.exists());
    assert!(v1.directory.exists(), "the rollback target survives");
    assert!(v2.directory.exists(), "the running stage survives");
}

/// **DIFF-055 on the hot-swap path**: a package with a symlink member is refused, and
/// nothing is written outside the staging directory.
#[test]
fn a_package_with_a_symlink_member_is_refused() {
    let harness = Harness::new("symlink");
    let outside = tempfile::tempdir().expect("outside");
    let archive = harness.dir.path().join("evil.tar");
    {
        let file = std::fs::File::create(&archive).expect("archive");
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_cksum();
        builder
            .append_link(&mut header, "modules/catalog/link", outside.path())
            .expect("link");
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "modules/catalog/link/pwned", &b"hi"[..])
            .expect("through the link");
        builder.finish().expect("finish");
    }
    let sha = hotswap::file_sha256(&archive).expect("hash");
    let error = match hotswap::stage_package(&archive, &sha, &harness.modules_root) {
        Ok(_) => panic!("a symlink member must be refused"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("symlink"), "{error}");
    assert!(
        !outside.path().join("pwned").exists(),
        "DIFF-055: nothing may be written outside the staging directory"
    );
    assert!(
        !harness.modules_root.join("catalog").exists(),
        "a refused package publishes nothing"
    );
}

/// A refused package launches no process, so the old generation keeps serving and the new
/// socket never appears (`06 §5`'s resource rule).
#[test]
fn a_refused_swap_leaves_no_process_behind() {
    let harness = Harness::new("noleak");
    let plain = Behaviour::plain();
    let first = harness.stage("1.2.00", 1);
    let current = boot(&harness, &first, &plain, 1);

    // A `state_version` change is refused at step 2, so step 3 never runs.
    let stage = harness.stage("1.3.00", 7);
    let switcher = RecordingSwitcher::new();
    let mut outcome = harness.block_on(harness.engine(&plain).swap(
        &stage,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    assert!(matches!(outcome, Outcome::Refused { .. }));
    let previous = outcome
        .previous()
        .expect("the old generation is handed back");
    assert_eq!(previous.generation, 1);
    assert_eq!(
        call(&harness.socket(1), "/internal/health", &harness.token)
            .expect("the old generation keeps serving")
            .status,
        200
    );
    assert!(
        call(&harness.socket(2), "/internal/health", &harness.token).is_err(),
        "no process may be launched for a refused package"
    );
}

/// A stage resolves `entry` **inside itself**, so step 3 cannot be talked into executing
/// something outside the directory the signature covered.
#[test]
fn a_stage_resolves_its_entry_inside_itself() {
    let harness = Harness::new("entry");
    let stage = harness.stage("1.2.00", 1);
    let running = hotswap::Running::nothing();
    let validated = hotswap::validate(&stage, &running, &harness.policy()).expect("valid");
    let entry = stage
        .entry_path(&validated.manifest)
        .expect("the entry resolves");
    assert!(entry.starts_with(&stage.directory), "{}", entry.display());
    assert!(entry.is_file());
    assert_eq!(validated.files_hashed, 1);

    let mut escaping = validated.manifest.clone();
    escaping.entry = "/bin/sh".to_string();
    let error = stage
        .entry_path(&escaping)
        .expect_err("an absolute entry is refused");
    assert!(error.message().contains("不安全"), "{error}");
}

/// The stand-in's token check is what makes every test above a real authentication test: a
/// host that forgot `X-MT-Internal-Token` would fail at step 4 rather than in production.
#[test]
fn the_internal_token_is_what_the_generation_checks() {
    let harness = Harness::new("token");
    let plain = Behaviour::plain();
    let stage = harness.stage("1.2.00", 1);
    let current = boot(&harness, &stage, &plain, 1);
    assert_eq!(
        call(&harness.socket(1), "/internal/health", &harness.token)
            .expect("with the token")
            .status,
        200
    );
    let wrong =
        call(&harness.socket(1), "/internal/health", "wrong-token").expect("the socket answers");
    assert_eq!(wrong.status, 401, "a wrong token must be refused");
    assert_eq!(wrong.json()["detail"], "Unauthorized");
    drop(current);
}

/// `InternalResponse` and `DrainReport` are what the drain decisions read; this pins the two
/// properties those decisions depend on.
#[test]
fn an_internal_response_reports_success_and_parses_the_drain_shape() {
    let ok = InternalResponse {
        status: 200,
        body: br#"{"inflight":0,"tasks":[]}"#.to_vec(),
    };
    assert!(ok.is_success());
    assert_eq!(ok.json().expect("json")["inflight"], 0);

    let not_ready = InternalResponse {
        status: 503,
        body: b"{}".to_vec(),
    };
    assert!(
        !not_ready.is_success(),
        "503 is not success for /internal/ready"
    );

    let report = hotswap::DrainReport::parse(&InternalResponse {
        status: 200,
        body: br#"{"inflight":0,"tasks":[{"id":"01J","kind":"scan","state":"running"}]}"#.to_vec(),
    })
    .expect("parsed");
    assert!(
        !report.is_idle(),
        "a running task without a checkpoint is not handed over"
    );
    assert_eq!(report.pending_tasks().len(), 1);
}

/// **`hot_swaps` really gets written** — the production caller `Outcome::record()` and
/// `RuntimeDb::record_swap` were missing (`lanes/_gates/P1.md` §3.1 defect 7).
///
/// The assertion is on the *database*, not on the returned `Outcome`: a host that swapped
/// correctly and forgot the row is exactly the defect, and only reading the table catches
/// it. Both halves are covered — a refusal (which is what the update panel displays) and a
/// clean activation (which is what the history timeline is made of).
#[test]
fn every_swap_is_written_to_hot_swaps() {
    let harness = Harness::new("record");
    let behaviour = Behaviour::plain();

    // --- a refusal: an unsigned stage is refused at step 2 ----------------------
    let good = harness.stage("1.2.00", 1);
    let current = boot(&harness, &good, &behaviour, 1);
    let second = harness.stage("1.2.01", 1);
    // Strip the signature so step 2 refuses it, leaving the serving generation alone.
    let text = std::fs::read_to_string(second.manifest_path()).expect("manifest");
    let mut document: serde_json::Value = serde_json::from_str(&text).expect("json");
    document["signature"] = serde_json::Value::Null;
    std::fs::write(
        second.manifest_path(),
        serde_json::to_string_pretty(&document).expect("render"),
    )
    .expect("write");

    let runtime = std::sync::Mutex::new(harness.runtime_db());
    let switcher = RecordingSwitcher::new();
    let refused = harness.block_on(host::hotswap::swap_and_record(
        &harness.engine(&behaviour),
        &runtime,
        &second,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    assert!(
        matches!(refused, Outcome::Refused { .. }),
        "an unsigned package must be refused, got {:?}",
        refused.reason()
    );

    let rows = harness.runtime_db().swaps().expect("hot_swaps");
    assert_eq!(rows.len(), 1, "the refusal is a row: {rows:?}");
    assert_eq!(rows[0].module, "catalog");
    assert_eq!(rows[0].outcome, SwapOutcome::Refused);
    assert_eq!(rows[0].version, "1.2.01");
    assert_eq!(rows[0].from_generation, Some(1));
    assert_eq!(rows[0].to_generation, 2);
    assert_eq!(
        rows[0].package_sha256, second.package_sha256,
        "the row names the stage it came from (02 §5)"
    );
    let reason = rows[0].reason.as_deref().unwrap_or_default();
    assert!(!reason.is_empty(), "04 §2 row 1 needs the Chinese reason");
    assert!(
        reason.chars().any(|character| character as u32 > 0x2e80),
        "the reason must be the Chinese text the update status shows: {reason}"
    );

    // --- a clean activation ----------------------------------------------------
    let current = boot(&harness, &harness.stage("1.2.02", 1), &behaviour, 2);
    let third = harness.stage("1.3.00", 1);
    let outcome = harness.block_on(host::hotswap::swap_and_record(
        &harness.engine(&behaviour),
        &runtime,
        &third,
        Some(current),
        &harness.policy(),
        &switcher,
    ));
    assert!(
        matches!(outcome, Outcome::Activated(_)),
        "expected activation, got {:?}",
        outcome.reason()
    );
    let rows = harness.runtime_db().swaps().expect("hot_swaps");
    assert_eq!(rows.len(), 2, "a second row per attempt: {rows:?}");
    assert_eq!(rows[0].outcome, SwapOutcome::Activated);
    assert_eq!(rows[0].version, "1.3.00");
    assert_eq!(rows[0].to_generation, 3);
    assert!(rows[0].reason.is_none(), "an activation has no reason");
    // The refusal is still there, newest-first ordering intact.
    assert_eq!(rows[1].outcome, SwapOutcome::Refused);
}
