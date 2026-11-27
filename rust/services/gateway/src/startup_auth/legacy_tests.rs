#[path = "../../tests/support/mod.rs"]
mod support;

use super::legacy::*;
use axum::{
    body::{Body, Bytes},
    http::{Request, StatusCode},
    Router,
};
use gateway::{routing::RoutingTable, GatewayConfig};
use mt_auth::{TokenKind, TokenSigner};
use serde_json::{json, Value};
use std::{sync::Mutex, time::Duration};
use tokio::{sync::watch, time::Instant};
use tower::ServiceExt;

const USER: &str = "operator";
const PASSWORD: &str = "legacy-fixture";
const REVISION: u64 = 42;
const GENERATION: u64 = 3;

struct Host {
    epoch: Mutex<Option<watch::Sender<()>>>,
    valid_until: Instant,
    reply: (u16, Vec<u8>),
    calls: Mutex<usize>,
    revoke_before_reply: bool,
}

impl Host {
    fn new(status: u16, reply: Value) -> Self {
        let (epoch, _) = watch::channel(());
        Self {
            epoch: Mutex::new(Some(epoch)),
            valid_until: Instant::now() + Duration::from_secs(60),
            reply: (status, reply.to_string().into_bytes()),
            calls: Mutex::new(0),
            revoke_before_reply: false,
        }
    }
    fn approved() -> Self {
        Self::new(200, json!({"verified":true,"auth_revision":REVISION}))
    }
    fn revoke(&self) {
        if let Some(sender) = self.epoch.lock().unwrap().take() {
            sender.send_replace(());
        }
    }
    async fn prepare(&self) -> Result<VerifiedLegacy, &'static str> {
        verify_legacy(
            USER,
            USER.into(),
            PASSWORD.into(),
            "",
            GENERATION,
            Some(self),
        )
        .await
    }
}

impl TrustedHost for Host {
    fn current_revision(&self) -> Option<HostRevision> {
        self.epoch
            .lock()
            .unwrap()
            .as_ref()
            .map(|sender| HostRevision {
                gateway_generation: GENERATION,
                auth_revision: REVISION,
                valid_until: self.valid_until,
                revoked: sender.subscribe(),
            })
    }
    fn post<'a>(
        &'a self,
        path: &'static str,
        candidate: Candidate<'a>,
    ) -> futures_util::future::BoxFuture<'a, Option<(u16, Vec<u8>)>> {
        Box::pin(async move {
            assert_eq!(path, "/internal/auth/verify-legacy-env");
            assert!(
                serde_json::to_value(&candidate).unwrap()
                    == json!({"username":USER,"password":PASSWORD})
            );
            *self.calls.lock().unwrap() += 1;
            if self.revoke_before_reply {
                self.revoke();
            }
            Some(self.reply.clone())
        })
    }
}

fn router(proof: VerifiedLegacy) -> Result<Router, &'static str> {
    proof.router(
        GatewayConfig::api_only(".", "fixture-internal"),
        RoutingTable::empty(),
    )
}

fn form(path: &str) -> Request<Body> {
    Request::post(path)
        .body(Body::from(
            json!({"username":USER,"password":PASSWORD}).to_string(),
        ))
        .unwrap()
}

#[tokio::test]
async fn trusted_migration_preserves_login_and_existing_token_families() {
    let host = Host::approved();
    let dir = support::TempDir::new("trusted-legacy");
    let saved = json!({"javdb_base_url":"", "tmdb_access_token":"", "scrape_concurrency_per_library":1,
        "scrape_global_concurrency":1, "scraper_api_concurrency":1, "scraper_http_timeout":10.0,
        "update_check_enabled":true, "update_check_interval_hours":24, "auth_user":USER,"auth_password_hash":""});
    dir.write("config.json", &serde_json::to_vec(&saved).unwrap());
    let before = std::fs::read(dir.path().join("config.json")).unwrap();
    let startup = super::credentials(
        dir.path(),
        None,
        "unused-shared-token",
        GENERATION,
        Some(&host),
        |key| {
            Ok(match key {
                "AUTH_USER" => USER,
                "AUTH_PASS" => PASSWORD,
                "AUTH_PASSWORD_HASH" => "",
                _ => panic!("unexpected identity field"),
            }
            .to_string())
        },
    )
    .await
    .unwrap();
    let (router, lease) = startup
        .router(
            GatewayConfig::api_only(dir.path(), "fixture-internal"),
            RoutingTable::empty(),
        )
        .unwrap();
    assert!(lease.is_some());
    assert_eq!(
        before,
        std::fs::read(dir.path().join("config.json")).unwrap()
    );
    assert_eq!(
        router
            .clone()
            .oneshot(form("/api/auth/login"))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        router
            .clone()
            .oneshot(form("/api/auth/setup"))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let old = TokenSigner::new(format!("{USER}:{PASSWORD}").into_bytes(), true);
    let expires = mt_auth::now_unix() + 300;
    let session = old
        .sign(TokenKind::Session, expires, "previous-session")
        .unwrap();
    let media = old
        .sign(TokenKind::Media, expires, "previous-media")
        .unwrap();
    let mint = Request::post("/api/media-token")
        .header("authorization", format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(mint).await.unwrap().status(),
        StatusCode::OK
    );
    let stream = Request::get(format!("/api/stream/5?token={media}"))
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(stream).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 2048)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["module"],
        "playback"
    );
    let change = Request::post("/api/auth/change-password").header("authorization",format!("Bearer {session}")).body(Body::from(json!({"old_username":USER,"old_password":PASSWORD,"new_username":USER,"new_password":"updated-fixture"}).to_string())).unwrap();
    assert_eq!(
        router.oneshot(change).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(*host.calls.lock().unwrap(), 1);
}

#[tokio::test]
async fn only_current_typed_positive_reply_can_activate() {
    for (status, reply) in [
        (200, json!({"verified":false})),
        (200, json!({"verified":true})),
        (200, json!({"verified":"true","auth_revision":42})),
        (200, json!({"verified":true,"auth_revision":-1})),
        (200, json!({"verified":true,"auth_revision":"42"})),
        (200, json!({"verified":true,"auth_revision":42.0})),
        (200, json!({"verified":true,"auth_revision":41})),
        (403, json!({"verified":true,"auth_revision":42})),
    ] {
        assert!(Host::new(status, reply).prepare().await.is_err());
    }
    let mut host = Host::approved();
    host.revoke_before_reply = true;
    assert!(host.prepare().await.is_err());
    let host = Host::approved();
    let proof = host.prepare().await.unwrap();
    host.revoke();
    assert!(router(proof).is_err());
    assert!(host.prepare().await.is_err());
}

#[tokio::test]
async fn mismatched_or_partial_environment_is_never_posted() {
    let host = Host::approved();
    for (user, password, hash) in [
        ("other", PASSWORD, ""),
        (USER, "", ""),
        (USER, PASSWORD, "ambiguous"),
    ] {
        assert!(verify_legacy(
            USER,
            user.into(),
            password.into(),
            hash,
            GENERATION,
            Some(&host)
        )
        .await
        .is_err());
    }
    assert!(
        verify_legacy(USER, USER.into(), PASSWORD.into(), "", GENERATION, None)
            .await
            .is_err()
    );
    assert!(verify_legacy(
        USER,
        USER.into(),
        PASSWORD.into(),
        "",
        GENERATION + 1,
        Some(&host)
    )
    .await
    .is_err());
    assert_eq!(*host.calls.lock().unwrap(), 0);
}

#[tokio::test]
async fn revocation_during_body_read_and_expiry_block_new_auth_decisions() {
    use std::convert::Infallible;
    let host = Host::approved();
    let router = router(host.prepare().await.unwrap()).unwrap();
    let (started, waiting) = tokio::sync::oneshot::channel();
    let (release, body) = tokio::sync::oneshot::channel::<Bytes>();
    let chunks = futures_util::stream::once(async move {
        started.send(()).unwrap();
        Ok::<_, Infallible>(body.await.unwrap())
    });
    let login = Request::post("/api/auth/login")
        .body(Body::from_stream(chunks))
        .unwrap();
    let running = tokio::spawn(router.clone().oneshot(login));
    waiting.await.unwrap();
    host.revoke();
    let stopped = tokio::time::timeout(Duration::from_secs(1), running)
        .await
        .expect("revocation wakes a pending read");
    assert!(release.send(Bytes::from_static(b"{}")).is_err());
    assert_eq!(
        stopped.unwrap().unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        router
            .oneshot(form("/api/auth/setup"))
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let host = Host::approved();
    let proof = host.prepare().await.unwrap();
    host.epoch
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .send_replace(());
    assert!(self::router(proof).is_err());
}

#[tokio::test]
async fn revoking_a_legacy_revision_stops_protected_response_frames() {
    use gateway::routing::ModuleEndpoint;
    use http_body_util::BodyExt;
    let dir = support::TempDir::new("legacy-stream");
    let playback = support::MockModule::start(
        dir.path(),
        "playback",
        support::Reply::bytes(200, "video/mp4", b"sample"),
    )
    .await;
    let host = Host::approved();
    let routes = RoutingTable::with_modules([ModuleEndpoint::new(
        "playback",
        1,
        playback.socket.to_string_lossy(),
    )]);
    let router = host
        .prepare()
        .await
        .unwrap()
        .router(
            GatewayConfig::api_only(dir.path(), "fixture-internal"),
            routes,
        )
        .unwrap();
    let signer = TokenSigner::new(format!("{USER}:{PASSWORD}").into_bytes(), true);
    let token = signer
        .sign(TokenKind::Media, mt_auth::now_unix() + 60, "sample")
        .unwrap();
    let request = Request::get(format!("/api/stream/5?token={token}"))
        .body(Body::empty())
        .unwrap();
    let mut response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    host.revoke();
    assert!(response.body_mut().frame().await.unwrap().is_err());
    let health = router
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = axum::body::to_bytes(health.into_body(), 2048)
        .await
        .unwrap();
    assert!(serde_json::from_slice::<Value>(&body).unwrap()["checks"]["database"].is_boolean());
}

#[tokio::test(start_paused = true)]
async fn expired_proof_wakes_idle_work_and_needs_fresh_verification() {
    let mut host = Host::approved();
    let proof = host.prepare().await.unwrap();
    let lease = proof.lease.clone();
    let old = router(proof).unwrap();
    let (start, started) = tokio::sync::oneshot::channel();
    let idle = tokio::spawn(async move {
        lease
            .during(async move {
                start.send(()).unwrap();
                std::future::pending::<()>().await
            })
            .await
    });
    started.await.unwrap();
    tokio::time::advance(Duration::from_secs(60)).await;
    assert!(idle.await.unwrap().is_err());
    host.valid_until = Instant::now() + Duration::from_secs(60);
    assert_eq!(
        old.oneshot(form("/api/auth/login")).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let fresh = router(host.prepare().await.unwrap()).unwrap();
    assert_eq!(
        fresh
            .oneshot(form("/api/auth/login"))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(*host.calls.lock().unwrap(), 2);
}

#[tokio::test(start_paused = true)]
async fn lost_trusted_channel_cancels_a_pending_verification_before_activation() {
    struct Unavailable<'a> {
        host: &'a Host,
        started: tokio::sync::Notify,
    }
    impl TrustedHost for Unavailable<'_> {
        fn current_revision(&self) -> Option<HostRevision> {
            self.host.current_revision()
        }
        fn post<'a>(
            &'a self,
            _: &'static str,
            _: Candidate<'a>,
        ) -> futures_util::future::BoxFuture<'a, Option<(u16, Vec<u8>)>> {
            Box::pin(async {
                self.started.notify_one();
                std::future::pending().await
            })
        }
    }
    let host = Host::approved();
    let unresponsive = Unavailable {
        host: &host,
        started: tokio::sync::Notify::new(),
    };
    let lost_connection = async {
        unresponsive.started.notified().await;
        host.epoch.lock().unwrap().take();
    };
    let (result, ()) = tokio::join!(
        verify_legacy(
            USER,
            USER.into(),
            PASSWORD.into(),
            "",
            GENERATION,
            Some(&unresponsive)
        ),
        lost_connection
    );
    assert!(result.is_err());
    assert!(
        Instant::now() < host.valid_until,
        "disconnect must wake the call before expiry"
    );
}
