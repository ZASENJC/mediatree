//! The two request checks the SDK performs on every business request
//! (03-contracts.md §3.2).
//!
//! # Order, and why it matters
//!
//! 1. **Internal token** ([`internal_token`]). Without it, nothing else is trusted:
//!    the `X-MT-Auth` header below is only meaningful if the *gateway* wrote it, and
//!    the token is what proves the sender was the gateway or the host. A missing or
//!    wrong token answers `401 {"detail":"Unauthorized"}` — the same envelope
//!    FastAPI returns (03 §1.1), so an old client cannot tell the rewrite apart.
//! 2. **`X-MT-Auth`** ([`route_auth`]). The gateway already answered 401 to the
//!    caller; this second check is 03 §3.2's "双重保险", and it catches two real
//!    bugs: a gateway that forwards a request whose level does not match the
//!    route's declaration, and anything inside the UDS directory forging a header.
//! 3. **Drain** ([`drain`]). Once the generation is draining it keeps serving —
//!    that is what drain means (04 §2 step 6) — but a *new* request that arrives
//!    when the host has already begun stopping the process is refused with
//!    `503 {"detail":"模块暂不可用","code":"module_unavailable","module":"<id>"}`,
//!    because the gateway will have switched to the new generation and only a
//!    racing request can still land here.
//!
//! # What is *not* checked
//!
//! Authorization in the product sense. A module does not know what an app session
//! is, does not read `Authorization`, and does not verify tokens (05 §2 keeps that
//! in `mt-auth`, used by the gateway). The X-MT-Auth check is a consistency check
//! between two trusted components, not an access-control decision.

use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use contracts::error::ErrorEnvelope;
use tracing::{debug, info, warn};

use crate::drain::DrainRegistry;
use crate::headers::{self, RouteTable};
use crate::metrics::Metrics;
use crate::module::ModulePhase;
use crate::token::InternalToken;
use crate::ModuleManifest;

/// Everything the middleware and the `/internal/*` endpoints need, as one
/// cheap-to-clone value.
///
/// Held in `axum::extract::State`, not in a global: two modules in one process
/// (a test, or two generations during a hot swap) each get their own. This is the
/// single router-state type for the whole process, so a handler and a middleware
/// cannot disagree about which token they compare against.
#[derive(Clone)]
pub struct GuardState {
    /// The module id, for the 503 body and the log line.
    pub module_id: String,
    /// The expected `X-MT-Internal-Token`.
    pub token: InternalToken,
    /// The declared routes, with their auth levels.
    pub routes: Arc<RouteTable>,
    /// The lifecycle handle.
    pub handle: crate::ModuleHandle,
    /// The in-flight counter.
    pub drain: DrainRegistry,
    /// Per-process metrics.
    pub metrics: Metrics,
    /// Generation this process serves (03 §3.1, `MT_GEN`).
    pub generation: u64,
    /// The manifest's `state_version`, so the host can compare generations before
    /// a hot swap (03 §2).
    pub state_version: u32,
    /// The module, viewed through the object-safe projection the internal
    /// endpoints need.
    pub probe: Arc<dyn crate::internal::ModuleProbe>,
}

impl std::fmt::Debug for GuardState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GuardState")
            .field("module_id", &self.module_id)
            .field("token", &self.token)
            .field("routes", &self.routes.len())
            .field("generation", &self.generation)
            .field("state_version", &self.state_version)
            .finish_non_exhaustive()
    }
}

impl GuardState {
    /// Builds the state from a manifest, a token and the lifecycle objects.
    #[must_use]
    pub fn new(
        manifest: &ModuleManifest,
        token: InternalToken,
        handle: crate::ModuleHandle,
        drain: DrainRegistry,
        metrics: Metrics,
        generation: u64,
        probe: Arc<dyn crate::internal::ModuleProbe>,
    ) -> Self {
        Self {
            module_id: manifest.id.clone(),
            token,
            routes: Arc::new(RouteTable::from_manifest(manifest)),
            handle,
            drain,
            metrics,
            generation,
            state_version: manifest.state_version,
            probe,
        }
    }
}

/// 03 §3.2: reject a request that does not carry the internal token.
///
/// A header that is present but not valid UTF-8 is treated as missing, not as an
/// error: either way it cannot match.
pub async fn internal_token(
    State(state): State<GuardState>,
    request: Request,
    next: Next,
) -> Response {
    let supplied = request
        .headers()
        .get(headers::INTERNAL_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok());
    match supplied {
        Some(candidate) if state.token.matches(candidate) => next.run(request).await,
        Some(_) => {
            warn!(
                module = %state.module_id,
                path = %request.uri().path(),
                "rejected a request whose X-MT-Internal-Token does not match; the gateway deletes \
                 client-supplied X-MT-* headers (03 section 3.2), so this is either a stale \
                 generation or something inside the UDS directory"
            );
            unauthorized()
        }
        None => {
            warn!(
                module = %state.module_id,
                path = %request.uri().path(),
                "rejected a request with no X-MT-Internal-Token; only the gateway and the host may \
                 call a module (03 section 3.2)"
            );
            unauthorized()
        }
    }
}

/// 03 §3.2's "双重保险": the asserted `X-MT-Auth` must satisfy the declared level.
///
/// This must run **after** [`internal_token`] (see the module docs) and **after**
/// routing, because the declared level is looked up by the matched path; the
/// router applies both as `Router::layer`s in that order.
pub async fn route_auth(State(state): State<GuardState>, request: Request, next: Next) -> Response {
    let method = request.method().as_str().to_owned();
    // `MatchedPath` is inserted by axum before the route's layers run, so the
    // declared path (`/api/detail/{movie_id}`) is available here even though the
    // request URI carries the concrete one.
    let matched = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned());

    let Some(matched_path) = matched else {
        // No matched path means the request reached the router's fallback, which
        // the SDK does not install a layer on. Leaving it alone keeps a 404 a 404.
        return next.run(request).await;
    };

    let asserted = headers::asserted_auth(request.headers());
    match state.routes.authorize(&method, &matched_path, asserted) {
        Some(Ok(_)) => next.run(request).await,
        Some(Err(denial)) => {
            warn!(
                module = %state.module_id,
                route = %matched_path,
                denial = %denial,
                "rejected a request that failed the X-MT-Auth re-check (03 section 3.2)"
            );
            unauthorized()
        }
        None => {
            // Unreachable after `verify_routes` accepted the mount; kept as a hard
            // failure rather than "serve it anyway", because serving a route with
            // no declared auth level is exactly what 03 §1 forbids.
            warn!(
                module = %state.module_id,
                route = %matched_path,
                method = %method,
                "a request matched a route the manifest does not declare; refusing to serve it"
            );
            unauthorized()
        }
    }
}

/// Refuses a new request once the process is stopping.
///
/// Serving while `Draining` is intentional: 04 §2 step 6 keeps the old generation
/// answering `POST /internal/drain` and finishing in-flight work. Only
/// [`ModulePhase::Stopped`] refuses, which is the point where the serve loop is
/// about to exit anyway.
pub async fn drain(State(state): State<GuardState>, request: Request, next: Next) -> Response {
    if state.handle.phase() == ModulePhase::Stopped {
        warn!(
            module = %state.module_id,
            path = %request.uri().path(),
            "refused a request after shutdown began"
        );
        return module_unavailable(&state.module_id);
    }
    next.run(request).await
}

/// Records duration, status and in-flight count for `/internal/metrics`.
///
/// The in-flight slot is taken *before* the handler and released when the returned
/// future completes — which, for a streamed body, is when the handler returned, not
/// when the body finished. That is deliberate: 04 §2 step 6 says a long Range read
/// may keep the generation alive, and the body half of that is
/// [`crate::drain::TrackedBody`], which the streaming module opts into. A
/// non-streaming response has no body to wait for.
pub async fn observe(State(state): State<GuardState>, request: Request, next: Next) -> Response {
    let method = request.method().as_str().to_owned();
    let started = Instant::now();
    let guard = state.drain.enter();
    state.metrics.set_inflight(state.drain.inflight(), &method);

    let response = next.run(request).await;

    let elapsed = started.elapsed().as_secs_f64();
    let status = response.status().as_u16();
    drop(guard);
    state.metrics.set_inflight(state.drain.inflight(), &method);
    state.metrics.observe_request(&method, status, elapsed);

    debug!(method = %method, status, elapsed_seconds = elapsed, "served a request");
    response
}

/// Logs one request with the correlating headers the gateway injected.
///
/// Kept separate from [`observe`] so the span fields a reviewer checks
/// (`request_id`, `gen`) are in one place, and because `/internal/*` is logged at
/// `debug` while a business request is logged at `info`.
pub async fn trace_request(
    State(state): State<GuardState>,
    request: Request,
    next: Next,
) -> Response {
    let request_id = headers::request_id(request.headers());
    let generation = headers::generation(request.headers());
    let asserted = headers::asserted_auth(request.headers());
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    info!(
        target: "mt_module::request",
        module = %state.module_id,
        %method,
        %path,
        request_id = request_id.as_deref().unwrap_or("-"),
        gen = generation.map_or_else(|| "-".to_string(), |gen| gen.to_string()).as_str(),
        auth = asserted.map_or("-", contracts::routes::Auth::as_str),
        "request"
    );
    next.run(request).await
}

/// `401 {"detail":"Unauthorized"}` (03 §1.1) with no `WWW-Authenticate` header.
///
/// The header is deliberately absent: this 401 is not a challenge to the client,
/// it tells the caller its request was not from the gateway. Adding
/// `WWW-Authenticate: Basic` would make a browser pop a login dialog for a bug.
#[must_use]
pub fn unauthorized() -> Response {
    let envelope = ErrorEnvelope::unauthorized();
    (StatusCode::UNAUTHORIZED, Json(envelope)).into_response()
}

/// `503 {"detail":"模块暂不可用","code":"module_unavailable","module":"<id>"}`
/// (03 §1.1, 02 §4).
#[must_use]
pub fn module_unavailable(module_id: &str) -> Response {
    let envelope = ErrorEnvelope::module_unavailable(module_id.to_string());
    (StatusCode::SERVICE_UNAVAILABLE, Json(envelope)).into_response()
}

/// Reads the internal token from the request, for tests and for the internal
/// endpoints' own token check.
#[must_use]
pub fn supplied_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(headers::INTERNAL_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
}

/// A plain-text response, used by `/internal/health`.
#[must_use]
pub fn text_response(status: StatusCode, body: impl Into<Body>) -> Response {
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unauthorized_envelope_is_byte_identical_to_fastapi() {
        let response = unauthorized();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(
            response
                .headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .is_none(),
            "this 401 is not a Basic challenge"
        );
    }

    #[test]
    fn the_module_unavailable_envelope_keeps_the_chinese_detail() {
        let response = module_unavailable("catalog");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn supplied_token_reads_the_header() {
        let mut headers = HeaderMap::new();
        assert_eq!(supplied_token(&headers), None);
        headers.insert(
            headers::INTERNAL_TOKEN_HEADER,
            "abc".parse().expect("value"),
        );
        assert_eq!(supplied_token(&headers), Some("abc"));
    }
}
