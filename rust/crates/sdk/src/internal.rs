//! The `/internal/*` endpoints every module must serve (03-contracts.md §3.3).
//!
//! | endpoint | answer |
//! |---|---|
//! | `GET /internal/health` | `200 ok` as long as the process can answer |
//! | `GET /internal/ready` | `200` once the database is open and the self-check passed, else `503` with a reason |
//! | `POST /internal/drain` | `200 {"inflight": n, "tasks": [...]}`; repeatable while draining |
//! | `GET /internal/state` | the checkpoint the next generation should resume from |
//! | `GET /internal/metrics` | Prometheus text exposition |
//!
//! # Why these are outside the route table
//!
//! They are **not** rows of `contracts/routes.yaml`: the gateway never forwards
//! them (02 §3: "路径统一以 `/internal/` 开头，网关绝不对外暴露"), so there is no
//! `X-MT-Auth` level to check. What they *do* require is the internal token — the
//! host calls them, and a module that answered `/internal/drain` to an
//! unauthenticated caller could be drained by anything inside the container.
//!
//! # Status codes, and where they come from
//!
//! `health` and `ready` follow 03 §3.3 literally: 200 or (for ready) 503. `drain`,
//! `state` and `metrics` cannot fail in a way the host must handle, so they always
//! answer 200 — a module that is draining still reports its count, which is the
//! whole point of "之后可以反复调用来查询进度".
//!
//! The 503 bodies here are **not** the public error envelope of 03 §1.1: they never
//! reach a client (the gateway does not route `/internal/*`), and the host's
//! supervisor reads them as a structured reason for its log line. Keeping them
//! distinct avoids pretending a `module_unavailable` code means something other
//! than what 02 §4 defines it as.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use axum::Router;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::drain::DrainSnapshot;
use crate::middleware::{self, GuardState};
use crate::module::{ModulePhase, Readiness};

/// The reserved prefix (02 §3).
pub const INTERNAL_PREFIX: &str = "/internal";

/// The object-safe projection of [`crate::Module`] the internal endpoints use.
///
/// [`crate::Module::routes`] takes `Arc<Self>`, which makes `Module` itself not
/// object safe; every method these endpoints need takes `&self`, so this narrower
/// trait can be stored as `Arc<dyn ModuleProbe>`. [`ProbeFor`] is what turns a
/// module into it.
pub trait ModuleProbe: Send + Sync + std::fmt::Debug {
    /// The module's readiness (03 §3.3).
    fn readiness(&self) -> Readiness;
    /// The checkpoint to hand over (03 §3.3).
    fn state_summary(&self) -> crate::StateSummary;
    /// The long-running tasks to report (03 §6).
    fn tasks(&self) -> Vec<crate::TaskSummary>;
    /// Called whenever a fresh config snapshot arrives (03 §3.4).
    fn on_config_changed(&self, config: &crate::ConfigSnapshot);
}

/// Adapts a concrete [`crate::Module`] to [`ModuleProbe`].
pub struct ProbeFor<M: crate::Module> {
    module: Arc<M>,
    module_id: String,
    live: crate::Tasks,
}

impl<M: crate::Module> ProbeFor<M> {
    /// Wraps a module. The id is captured here so `Debug` never has to touch the
    /// manifest.
    #[must_use]
    pub(crate) fn new(module: Arc<M>, live: crate::Tasks) -> Self {
        let module_id = module.manifest().id.clone();
        Self {
            module,
            module_id,
            live,
        }
    }
}

impl<M: crate::Module> std::fmt::Debug for ProbeFor<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProbeFor")
            .field("module_id", &self.module_id)
            .finish()
    }
}

impl<M: crate::Module> ModuleProbe for ProbeFor<M> {
    fn readiness(&self) -> Readiness {
        self.module.readiness()
    }

    fn state_summary(&self) -> crate::StateSummary {
        self.module.state_summary()
    }

    fn tasks(&self) -> Vec<crate::TaskSummary> {
        let mut tasks = self.live.live();
        tasks.extend(self.module.tasks());
        tasks
    }

    fn on_config_changed(&self, config: &crate::ConfigSnapshot) {
        self.module.on_config_changed(config);
    }
}

/// `GET /internal/health` — 03 §3.3: "进程能响应就返回 200".
///
/// Deliberately independent of readiness: the host's supervisor needs to tell "the
/// process is alive but cannot serve" (crashloop) from "the process is gone"
/// (restart).
pub async fn health() -> Response {
    middleware::text_response(StatusCode::OK, "ok")
}

/// The body of a `503` from `/internal/ready`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotReady {
    /// Always `false`; explicit so a reader does not have to infer from the status.
    pub ready: bool,
    /// Why not.
    pub reason: String,
    /// The lifecycle phase, from 04 §1.
    pub phase: String,
}

/// The body of a `200` from `/internal/ready`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
    /// Always `true`.
    pub ready: bool,
    /// Which generation answered, so a hot swap is unambiguous in the host's log.
    pub generation: u64,
}

/// `GET /internal/ready` — 03 §3.3, 04 §1.
///
/// Two conditions must both hold: the lifecycle phase is [`ModulePhase::Ready`]
/// (the host's view) and the module's own [`Readiness`] is `Ready` (the
/// database/self-check view). 04 §1 defines `degraded` as "`/internal/ready`
/// 连续失败 3 次", so a `Degraded` module must answer 503 here or the host would
/// never notice.
pub async fn ready(State(state): State<GuardState>) -> Response {
    let readiness = state.probe.readiness();
    let phase = state.handle.phase();
    if phase == ModulePhase::Ready && readiness.is_ready() {
        state.metrics.set_ready(true);
        return Json(Ready {
            ready: true,
            generation: state.generation,
        })
        .into_response();
    }
    state.metrics.set_ready(false);
    let reason = if readiness.is_ready() {
        format!("module phase is `{phase}`")
    } else {
        readiness.reason().to_string()
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(NotReady {
            ready: false,
            reason,
            phase: phase.as_str().to_string(),
        }),
    )
        .into_response()
}

/// `POST /internal/drain` — 03 §3.3, 04 §2 step 6.
///
/// Flips the registry to draining, adopts the module's current task list and
/// returns the snapshot. Repeated calls keep answering with a fresh count, which is
/// how the host watches progress; [`crate::DrainRegistry::begin_drain`] returning
/// `false` on the second call is what keeps the log line to one per drain.
pub async fn drain(State(state): State<GuardState>) -> Response {
    let first = state.drain.begin_drain();
    state.handle.mark_draining();
    let tasks = state.probe.tasks();
    let snapshot = DrainSnapshot {
        inflight: state.drain.inflight(),
        tasks,
    };
    if first {
        info!(
            module = %state.module_id,
            inflight = snapshot.inflight,
            tasks = snapshot.tasks.len(),
            "drain started; finishing in-flight work and reporting the checkpoint on /internal/state"
        );
    }
    Json(snapshot).into_response()
}

/// What `GET /internal/state` returns (03 §3.3).
///
/// `checkpoint` is opaque to the SDK: it is the module's own JSON, constrained only
/// by the manifest's `state_version` (03 §2), and the next generation decides what
/// to do with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateReport {
    /// Module id.
    pub module_id: String,
    /// Generation this process serves.
    pub generation: u64,
    /// `starting` / `ready` / `degraded` / `draining` / `stopped` (04 §1).
    pub phase: String,
    /// `states` version from the manifest, so the host can refuse an
    /// `state_version`-incompatible hot swap (03 §2).
    pub state_version: u32,
    /// `serving` / `draining` / `drained` / `stopped`.
    pub drain: String,
    /// Requests currently being served.
    pub inflight: u64,
    /// The module's checkpoint, `null` when it has nothing to hand over.
    pub checkpoint: Option<serde_json::Value>,
}

/// `GET /internal/state` — 03 §3.3: "返回需要交接给新代次的状态摘要（检查点 id 等）".
pub async fn state_report(State(state): State<GuardState>) -> Response {
    let summary = state.probe.state_summary();
    let report = StateReport {
        module_id: state.module_id.clone(),
        generation: state.generation,
        phase: state.handle.phase().as_str().to_string(),
        state_version: state.state_version,
        drain: crate::drain::DrainReport::read(&state.drain, &state.handle).status,
        inflight: state.drain.inflight(),
        checkpoint: summary.checkpoint,
    };
    Json(report).into_response()
}

/// `GET /internal/metrics` — 03 §3.3, Prometheus text format.
///
/// The content type is the one Prometheus's default scraper accepts
/// (`text/plain; version=0.0.4`), not `text/plain` alone: a scraper that gets the
/// bare type falls back to an older parser and drops the `# HELP` lines.
pub async fn metrics(State(state): State<GuardState>) -> Response {
    state.metrics.set_inflight(state.drain.inflight());
    let body = state.metrics.render();
    let mut response = Response::new(axum::body::Body::from(body));
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    response
}

/// Builds the `/internal/*` router.
///
/// The internal token layer is applied here as well as on the business routes: the
/// host sends it (03 §3.1) and nothing else can reach these endpoints in
/// production, but the container is multi-process and the socket directory is
/// shared, so "only the host would do this" is not an access-control argument.
///
/// # Panics
///
/// Panics if a path is registered twice, which can only happen through a
/// programming error in this function (all five paths are literals).
pub fn router(state: GuardState) -> Router {
    // The handlers read `GuardState` through `State<GuardState>`, so the router is
    // built with that as its state and erased to `Router<()>` at the end: the
    // process has exactly one state object, and `merge` in `Sdk::router` needs both
    // halves to agree on `()`.
    let router: Router<GuardState> = Router::new()
        .route("/internal/health", get(health))
        // `public` is the one endpoint the ledger calls with no module knowledge;
        // readiness additionally consults the module (see `ready`).
        .route("/internal/ready", get(ready))
        .route("/internal/drain", post(drain))
        .route("/internal/state", get(state_report))
        .route("/internal/metrics", get(metrics))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            middleware::internal_token,
        ));
    router.with_state::<()>(state)
}

/// SDK 自己提供的内部端点。
const BUILT_IN: [&str; 5] = ["health", "ready", "drain", "state", "metrics"];

/// 模块能否把 `path` 注册为内部接口（见 [`crate::ModuleRoutes::internal`]）。
pub(crate) fn is_module_internal(path: &str) -> bool {
    path.strip_prefix("/internal/").is_some_and(|rest| {
        let first = rest.split('/').next().unwrap_or("");
        !first.is_empty() && !BUILT_IN.contains(&first)
    })
}

/// Whether `path` is inside the reserved namespace.
///
/// Used by the mount to refuse a business route at `/internal/...`: the SDK owns
/// that prefix (03 §3.3) and a module shadowing it would break the host's ability
/// to drain it.
#[must_use]
pub fn is_reserved(path: &str) -> bool {
    path == INTERNAL_PREFIX || path.starts_with("/internal/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reserved_prefix_matches_whole_segments_only() {
        assert!(is_reserved("/internal"));
        assert!(is_reserved("/internal/health"));
        assert!(is_reserved("/internal/drain"));
        assert!(
            !is_reserved("/internal-facing"),
            "a route that merely starts with the same characters is not reserved"
        );
        assert!(!is_reserved("/api/internal/health"));
        assert!(!is_reserved("/api/movies"));
    }

    #[test]
    fn the_not_ready_phase_field_uses_the_lifecycle_spelling() {
        // `NotReady::phase` must be the same string `/internal/state` and
        // `GET /api/modules[].state` use (04 §1), or the host's supervisor would have to
        // learn two vocabularies.
        for phase in [
            crate::module::ModulePhase::Starting,
            crate::module::ModulePhase::Draining,
            crate::module::ModulePhase::Stopped,
        ] {
            let body = NotReady {
                ready: false,
                reason: "not yet".to_string(),
                phase: phase.as_str().to_string(),
            };
            let json = serde_json::to_value(&body).expect("serialisable");
            assert_eq!(json["phase"], phase.as_str());
        }
    }

    #[test]
    fn not_ready_and_ready_serialise_the_documented_fields() {
        let body = NotReady {
            ready: false,
            reason: "opening the database".to_string(),
            phase: "starting".to_string(),
        };
        let json = serde_json::to_string(&body).expect("serialisable");
        assert_eq!(
            json,
            r#"{"ready":false,"reason":"opening the database","phase":"starting"}"#
        );

        let body = Ready {
            ready: true,
            generation: 7,
        };
        assert_eq!(
            serde_json::to_string(&body).expect("serialisable"),
            r#"{"ready":true,"generation":7}"#
        );
    }

    #[test]
    fn the_state_report_has_a_stable_shape() {
        let report = StateReport {
            module_id: "scan".to_string(),
            generation: 7,
            phase: "draining".to_string(),
            state_version: 1,
            drain: "draining".to_string(),
            inflight: 2,
            checkpoint: Some(serde_json::json!({"cursor": "a/b"})),
        };
        let json = serde_json::to_string(&report).expect("serialisable");
        assert!(
            json.starts_with(r#"{"module_id":"scan","generation":7,"phase":"draining""#),
            "{json}"
        );
        assert!(json.contains(r#""checkpoint":{"cursor":"a/b"}"#), "{json}");

        // A module with nothing to hand over reports an explicit `null` rather
        // than dropping the key: the host reads `.checkpoint` unguarded.
        let report = StateReport {
            checkpoint: None,
            ..report
        };
        let json = serde_json::to_string(&report).expect("serialisable");
        assert!(json.ends_with(r#""checkpoint":null}"#), "{json}");
    }
}
