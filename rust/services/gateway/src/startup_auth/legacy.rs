//! CCR-008. Only a channel already authenticated to this instance and gateway generation
//! may implement `TrustedHost`. There is intentionally no implementation for InternalClient.
use std::future::{poll_fn, Future};
use std::sync::Arc;
use std::task::Poll;
use tokio::time::Instant;

use axum::body::{Body, HttpBody};
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use axum::Router;
use futures_util::future::BoxFuture;
use gateway::{routing::RoutingTable, AuthConfig, Gateway, GatewayConfig};
use http_body_util::{BodyExt, StreamBody};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

pub(crate) const RECOVERY: &str =
    "无法确认旧版环境管理员的可信来源或当前认证修订。请核实原实例的迁移记录或恢复配置。";
const VERIFY_PATH: &str = "/internal/auth/verify-legacy-env";

// No Debug/Display: the plaintext candidate comes only from the local environment.
#[derive(Serialize)]
pub(crate) struct Candidate<'a> {
    username: &'a str,
    password: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    verified: bool,
    auth_revision: Option<u64>,
}

pub(crate) trait TrustedHost {
    /// A finite grant on this same mutually authenticated channel. The receiver starts
    /// at the confirmed epoch. Revoke by sending `()` under its write lock before the host
    /// commits a change. Disconnect closes it. Any send permanently invalidates that grant;
    /// extending it requires a new verification. One epoch per instance/generation/revision.
    fn current_revision(&self) -> Option<HostRevision>;

    /// POST JSON over that channel. The adapter bounds the response and never logs either body.
    fn post<'a>(
        &'a self,
        path: &'static str,
        candidate: Candidate<'a>,
    ) -> BoxFuture<'a, Option<(u16, Vec<u8>)>>;
}

/// C14 obtains this context from the confirmed peer session, never from public HTTP headers.
pub(crate) struct HostRevision {
    pub(crate) gateway_generation: u64,
    pub(crate) auth_revision: u64,
    pub(crate) valid_until: Instant,
    pub(crate) revoked: watch::Receiver<()>,
}

#[derive(Clone)]
pub(crate) struct RevisionLease {
    revision: u64,
    valid_until: Instant,
    revoked: watch::Receiver<()>,
}

impl RevisionLease {
    fn current<T>(&self, action: impl FnOnce() -> T) -> Result<T, &'static str> {
        let pin = self.revoked.borrow();
        let valid = || {
            Instant::now() < self.valid_until
                && !pin.has_changed()
                && matches!(self.revoked.has_changed(), Ok(false))
        };
        if !valid() {
            return Err(RECOVERY);
        }
        let result = action();
        valid().then_some(result).ok_or(RECOVERY)
    }

    /// Check each synchronous poll, including the one that issues an auth decision after
    /// a body read. Revocation's write lock serializes with the poll; no lock spans an await.
    pub(crate) async fn during<F: Future>(&self, work: F) -> Result<F::Output, &'static str> {
        let mut work = std::pin::pin!(work);
        let guarded = poll_fn(|cx| match self.current(|| work.as_mut().poll(cx)) {
            Ok(poll) => poll.map(Ok),
            Err(error) => Poll::Ready(Err(error)),
        });
        tokio::select! {
            biased;
            () = self.invalidated() => Err(RECOVERY),
            result = guarded => result,
        }
    }

    pub(crate) async fn invalidated(&self) {
        let mut revoked = self.revoked.clone();
        tokio::select! {
            _ = revoked.changed() => (),
            () = tokio::time::sleep_until(self.valid_until) => (),
        }
    }

    fn protect_body(self, response: Response) -> Response {
        if response.body().is_end_stream() {
            return response;
        }
        let (parts, body) = response.into_parts();
        // HTTP polls the body separately after the handler has returned its headers. Keep
        // frame boundaries and trailers. A revoked response ends with an error, not clean EOF.
        let frames =
            futures_util::stream::try_unfold((self, body), |(lease, mut body)| async move {
                let frame = lease
                    .during(body.frame())
                    .await
                    .map_err(|_| {
                        axum::Error::new(std::io::Error::other("administrator revision expired"))
                    })?
                    .transpose()?;
                Ok::<_, axum::Error>(frame.map(|frame| (frame, (lease, body))))
            });
        Response::from_parts(parts, Body::new(StreamBody::new(frames)))
    }
}

pub(crate) struct VerifiedLegacy {
    identity: AuthConfig,
    pub(crate) lease: RevisionLease,
}

impl VerifiedLegacy {
    /// Expose only the fenced router. No caller receives a reusable plaintext auth snapshot.
    pub(crate) fn router(
        self,
        config: GatewayConfig,
        routes: RoutingTable,
    ) -> Result<Router, &'static str> {
        let lease = self.lease;
        lease.current(|| {
            let router =
                gateway::build_router(Arc::new(Gateway::new(config, self.identity, routes)));
            let guard = lease.clone();
            router.layer(axum::middleware::from_fn(
                move |mut req: Request, next: Next| {
                    req.extensions_mut()
                        .insert(gateway::service::HostManagedIdentity);
                    let guard = guard.clone();
                    async move {
                        if public_without_identity(&req) {
                            return next.run(req).await;
                        }
                        match guard.during(next.run(req)).await {
                            Ok(response) => guard.protect_body(response),
                            Err(_) => gateway::local::module_unavailable("host"),
                        }
                    }
                },
            ))
        })
    }
}

fn public_without_identity(request: &Request) -> bool {
    use gateway::{
        allowlist::Verdict,
        cors::{self, CorsMode},
        service::LocalRoute,
    };
    if matches!(
        cors::classify(request.method(), request.headers()),
        CorsMode::Preflight
    ) {
        return true;
    }
    let path = gateway::paths::routing_path(request.uri());
    matches!(
        gateway::classify(&path, request.method().as_str()),
        Verdict::Public { .. }
    ) && !matches!(
        LocalRoute::classify(request.method(), &path),
        Some(LocalRoute::AuthStatus | LocalRoute::Setup | LocalRoute::Login)
    )
}

pub(crate) async fn verify_legacy(
    saved_user: &str,
    username: String,
    password: String,
    env_hash: &str,
    generation: u64,
    trusted: Option<&dyn TrustedHost>,
) -> Result<VerifiedLegacy, &'static str> {
    if saved_user.is_empty()
        || username != saved_user
        || password.is_empty()
        || !env_hash.is_empty()
    {
        return Err(RECOVERY);
    }
    let host = trusted.ok_or(RECOVERY)?;
    // Subscribe before sending. A late reply cannot acquire a different epoch on the way back.
    let context = host.current_revision().ok_or(RECOVERY)?;
    if context.gateway_generation != generation {
        return Err(RECOVERY);
    }
    let lease = RevisionLease {
        revision: context.auth_revision,
        valid_until: context.valid_until,
        revoked: context.revoked,
    };
    lease.current(|| ())?;
    let candidate = Candidate {
        username: &username,
        password: &password,
    };
    let (status, bytes) = tokio::select! {
        biased;
        () = lease.invalidated() => return Err(RECOVERY),
        reply = host.post(VERIFY_PATH, candidate) => reply.ok_or(RECOVERY)?,
    };
    if status != 200 {
        return Err(RECOVERY);
    }
    let reply: Reply = serde_json::from_slice(&bytes).map_err(|_| RECOVERY)?;
    if !reply.verified || reply.auth_revision != Some(lease.revision) {
        return Err(RECOVERY);
    }
    lease.current(|| ())?;
    Ok(VerifiedLegacy {
        identity: AuthConfig {
            user: username,
            password,
            ..Default::default()
        },
        lease,
    })
}
